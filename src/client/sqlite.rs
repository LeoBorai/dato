//! SQLite client built on `rusqlite` (bundled SQLite).

use std::sync::Arc;

use rusqlite::{Connection, ErrorCode, InterruptHandle, types::ValueRef};

use crate::sql::split_statements;

use super::{
    Check, Client, ClientError, ColumnInfo, ColumnMeta, Constraints, Export, ExportPlan,
    ExportTable, ForeignKey, Interrupt, ResultSet, StatementResult, Value,
};

pub struct SqliteClient {
    conn: Connection,
    name: String,
    /// `query_only` was off before [`Client::begin_read_only`] turned it on.
    restore_writes: bool,
}

const OPEN_TRANSACTION: &str = "a transaction is open: commit or roll it back first";

struct SqliteInterrupt(InterruptHandle);

impl Interrupt for SqliteInterrupt {
    fn interrupt(&self) {
        self.0.interrupt();
    }
}

fn convert(err: rusqlite::Error, partial: Vec<StatementResult>) -> ClientError {
    if err.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) {
        ClientError::Interrupted { partial }
    } else {
        ClientError::Sql {
            message: err.to_string(),
            partial,
        }
    }
}

fn value_of(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Integer(i),
        ValueRef::Real(r) => Value::Real(r),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Blob(b.to_vec()),
    }
}

/// Escapes `%`, `_` and `\` for use with `LIKE ... ESCAPE '\'`.
fn like_prefix(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + 1);
    for c in prefix.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

impl SqliteClient {
    /// `None` opens an in-memory database.
    pub fn open(path: Option<&str>) -> Result<Self, ClientError> {
        let (conn, name) = match path {
            None => (Connection::open_in_memory(), ":memory:".to_string()),
            Some(p) => (Connection::open(p), p.to_string()),
        };
        let conn = conn.map_err(|e| ClientError::Open(format!("cannot open {name}: {e}")))?;
        Ok(Self {
            conn,
            name,
            restore_writes: false,
        })
    }

    pub fn open_memory() -> Self {
        Self::open(None).expect("in-memory database")
    }

    fn run_one(&self, sql: &str) -> Result<StatementResult, rusqlite::Error> {
        let mut stmt = self.conn.prepare(sql)?;
        let ncols = stmt.column_count();
        if ncols == 0 {
            let n = stmt.execute([])?;
            return Ok(StatementResult::Affected(n as u64));
        }
        let columns: Vec<String> = stmt.column_names().map(|c| c.to_string()).collect();
        let meta = self.column_meta(&stmt);
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let mut vals = Vec::with_capacity(ncols);
            for i in 0..ncols {
                vals.push(value_of(row.get_ref(i)?));
            }
            out.push(vals);
        }
        Ok(StatementResult::Rows(ResultSet {
            columns,
            rows: out,
            meta,
        }))
    }

    /// Declared type and primary-key membership of each result column.
    fn column_meta(&self, stmt: &rusqlite::Statement<'_>) -> Vec<ColumnMeta> {
        let mut keys: std::collections::HashMap<String, Vec<String>> = Default::default();
        let mut refs: std::collections::HashMap<String, Vec<ForeignKey>> = Default::default();
        let origins: Vec<_> = stmt
            .columns_with_metadata()
            .map(|m| {
                (
                    m.table_name().map(String::from),
                    m.origin_name().map(String::from),
                )
            })
            .collect();
        stmt.columns()
            .zip(origins)
            .map(|(c, (table, origin))| {
                let primary_key = match (table.as_deref(), origin.as_deref()) {
                    (Some(t), Some(o)) => keys
                        .entry(t.to_string())
                        .or_insert_with(|| self.primary_key_columns(t))
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(o)),
                    _ => false,
                };
                let foreign_key = match (table.as_deref(), origin.as_deref()) {
                    (Some(t), Some(o)) => refs
                        .entry(t.to_string())
                        .or_insert_with(|| self.foreign_key_columns(t))
                        .iter()
                        .find(|k| k.column.eq_ignore_ascii_case(o))
                        .cloned(),
                    _ => None,
                };
                let type_name = c
                    .decl_type()
                    .filter(|t| !t.is_empty())
                    .map(|t| t.to_ascii_lowercase());
                let boolean = type_name
                    .as_deref()
                    .is_some_and(|t| t == "boolean" || t == "bool");
                let json = type_name
                    .as_deref()
                    .is_some_and(|t| t == "json" || t == "jsonb");
                ColumnMeta {
                    type_name,
                    primary_key,
                    boolean,
                    json,
                    foreign_key,
                }
            })
            .collect()
    }

    fn foreign_key_columns(&self, table: &str) -> Vec<ForeignKey> {
        let text = |v: &Value| match v {
            Value::Text(t) => t.clone(),
            _ => String::new(),
        };
        self.query_set(
            "SELECT \"from\", \"table\", \"to\" FROM pragma_foreign_key_list(?1)",
            &[&table],
        )
        .map(|rs| {
            rs.rows
                .iter()
                .map(|r| ForeignKey {
                    column: text(&r[0]),
                    ref_table: text(&r[1]),
                    ref_column: text(&r[2]),
                })
                .collect()
        })
        .unwrap_or_default()
    }

    fn primary_key_columns(&self, table: &str) -> Vec<String> {
        self.query_set(
            "SELECT name FROM pragma_table_info(?1) WHERE pk > 0",
            &[&table],
        )
        .map(|rs| {
            rs.rows
                .into_iter()
                .filter_map(|mut r| match r.pop() {
                    Some(Value::Text(t)) => Some(t),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
    }

    fn query_set(
        &self,
        sql: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<ResultSet, ClientError> {
        let run = || -> Result<ResultSet, rusqlite::Error> {
            let mut stmt = self.conn.prepare(sql)?;
            let columns: Vec<String> = stmt.column_names().map(|c| c.to_string()).collect();
            let n = columns.len();
            let mut rows = stmt.query(args)?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(
                    (0..n)
                        .map(|i| row.get_ref(i).map(value_of))
                        .collect::<Result<_, _>>()?,
                );
            }
            Ok(ResultSet {
                columns,
                rows: out,
                ..Default::default()
            })
        };
        run().map_err(|e| convert(e, Vec::new()))
    }

    fn names(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<String>, ClientError> {
        Ok(self
            .query_set(sql, args)?
            .rows
            .into_iter()
            .filter_map(|mut r| match r.pop() {
                Some(Value::Text(t)) => Some(t),
                _ => None,
            })
            .collect())
    }
}

impl Client for SqliteClient {
    fn server(&self) -> crate::server::Server {
        crate::server::Server::Sqlite
    }

    fn execute(&mut self, sql: &str) -> Result<Vec<StatementResult>, ClientError> {
        let mut results = Vec::new();
        for stmt in split_statements(sql) {
            match self.run_one(stmt) {
                Ok(r) => results.push(r),
                Err(e) => return Err(convert(e, results)),
            }
        }
        Ok(results)
    }

    fn tables(&mut self, prefix: Option<&str>) -> Result<Vec<String>, ClientError> {
        self.names(
            "SELECT name FROM sqlite_master \
             WHERE type IN ('table','view') AND name LIKE ?1 ESCAPE '\\' \
             AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND name NOT LIKE 'sqlean\\_%' ESCAPE '\\' \
             ORDER BY 1",
            &[&like_prefix(prefix.unwrap_or(""))],
        )
    }

    fn views(&mut self, prefix: Option<&str>) -> Result<Vec<String>, ClientError> {
        self.names(
            "SELECT name FROM sqlite_master \
             WHERE type = 'view' AND name LIKE ?1 ESCAPE '\\' \
             AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
             ORDER BY 1",
            &[&like_prefix(prefix.unwrap_or(""))],
        )
    }

    fn indexes(&mut self, table: Option<&str>) -> Result<ResultSet, ClientError> {
        self.query_set(
            "SELECT name, sql FROM sqlite_master \
             WHERE type = 'index' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
             AND (?1 IS NULL OR tbl_name = ?1) ORDER BY 1",
            &[&table],
        )
    }

    fn schema(&mut self, table: Option<&str>) -> Result<Vec<String>, ClientError> {
        self.names(
            "SELECT sql FROM sqlite_master \
             WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
             AND (?1 IS NULL OR tbl_name = ?1) \
             ORDER BY tbl_name, type DESC, name",
            &[&table],
        )
    }

    fn databases(&mut self) -> Result<ResultSet, ClientError> {
        self.query_set("PRAGMA database_list", &[])
    }

    fn columns(&mut self, table: &str) -> Result<Vec<ColumnInfo>, ClientError> {
        let rs = self.query_set(
            "SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1)",
            &[&table],
        )?;
        Ok(rs
            .rows
            .into_iter()
            .map(|r| {
                let text = |v: &Value| match v {
                    Value::Text(t) => t.clone(),
                    _ => String::new(),
                };
                let int = |v: &Value| matches!(v, Value::Integer(i) if *i != 0);
                ColumnInfo {
                    name: text(&r[0]),
                    type_name: text(&r[1]),
                    not_null: int(&r[2]),
                    default: match &r[3] {
                        Value::Text(t) => Some(t.clone()),
                        _ => None,
                    },
                    primary_key: int(&r[4]),
                }
            })
            .collect())
    }

    fn constraints(&mut self, table: &str) -> Result<Constraints, ClientError> {
        let fks = self.query_set(
            "SELECT \"from\", \"table\", \"to\" FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
            &[&table],
        )?;
        let sql = self.names(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
            &[&table],
        )?;
        let text = |v: &Value| match v {
            Value::Text(t) => t.clone(),
            _ => String::new(),
        };
        Ok(Constraints {
            checks: sql.first().map(|s| parse_checks(s)).unwrap_or_default(),
            foreign_keys: fks
                .rows
                .iter()
                .map(|r| ForeignKey {
                    column: text(&r[0]),
                    ref_table: text(&r[1]),
                    ref_column: text(&r[2]),
                })
                .collect(),
        })
    }

    fn exporter(&mut self) -> &mut dyn Export {
        self
    }

    fn interrupt_handle(&self) -> Arc<dyn Interrupt> {
        Arc::new(SqliteInterrupt(self.conn.get_interrupt_handle()))
    }

    fn prompt_label(&self) -> String {
        self.name.clone()
    }
}

impl Export for SqliteClient {
    fn begin_read_only(&mut self) -> Result<(), ClientError> {
        if !self.conn.is_autocommit() {
            return Err(ClientError::Unsupported(OPEN_TRANSACTION.into()));
        }
        let query_only = self
            .conn
            .query_row("PRAGMA query_only", [], |r| r.get::<_, bool>(0))
            .map_err(|e| convert(e, Vec::new()))?;
        self.conn
            .execute_batch("BEGIN")
            .map_err(|e| convert(e, Vec::new()))?;
        // `BEGIN` takes its snapshot at the first read; `query_only` refuses writes.
        if let Err(e) = self.conn.execute_batch("PRAGMA query_only=ON") {
            let _ = self.conn.execute_batch("ROLLBACK");
            return Err(convert(e, Vec::new()));
        }
        self.restore_writes = !query_only;
        Ok(())
    }

    fn end_read_only(&mut self) {
        let _ = self.conn.execute_batch("ROLLBACK");
        if std::mem::take(&mut self.restore_writes) {
            let _ = self.conn.execute_batch("PRAGMA query_only=OFF");
        }
    }

    fn export_plan(&mut self, table: Option<&str>) -> Result<ExportPlan, ClientError> {
        let mut plan = ExportPlan::default();
        // Creation order, so a view comes after what it reads.
        let objects = self.query_set(
            "SELECT m.type, m.name, m.sql, \
               (SELECT l.type FROM pragma_table_list l \
                 WHERE l.schema = 'main' AND l.name = m.name) \
             FROM sqlite_master m \
             WHERE m.sql IS NOT NULL AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
               AND (?1 IS NULL OR m.tbl_name = ?1 COLLATE NOCASE) \
             ORDER BY m.rowid",
            &[&table],
        )?;
        for row in objects.rows {
            let text = |i: usize| match &row[i] {
                Value::Text(t) => t.clone(),
                _ => String::new(),
            };
            let (kind, name, sql) = (text(0), text(1), text(2));
            match (kind.as_str(), text(3).as_str()) {
                ("table", "virtual") => plan.skipped.push(format!("virtual table {name}")),
                // Storage of a virtual table, which creates it itself.
                ("table", "shadow") => {}
                ("table", _) => {
                    let columns = self.names(
                        "SELECT name FROM pragma_table_xinfo(?1) WHERE hidden = 0 ORDER BY cid",
                        &[&name],
                    )?;
                    plan.tables.push(ExportTable {
                        name,
                        create: sql,
                        columns,
                        overriding: false,
                    });
                }
                _ => plan.after.push(sql),
            }
        }
        if let Some(t) = table
            && plan.tables.is_empty()
        {
            return Err(ClientError::Unsupported(format!("no such table: {t}")));
        }
        // Rows go in table by table, whatever references what. Foreign keys are
        // checked at `COMMIT`, and the session's own setting is left alone.
        plan.before.push("BEGIN".into());
        plan.before.push("PRAGMA defer_foreign_keys=ON".into());
        plan.after.push("COMMIT".into());
        Ok(plan)
    }

    fn non_finite(&self, value: f64) -> Value {
        // An overflowing literal reads back as infinity.
        Value::Numeric(if value > 0.0 { "9e999" } else { "-9e999" }.into())
    }
}

/// Splits `s` at top-level commas, ignoring commas inside parentheses and quotes.
fn split_top_level(s: &str) -> Vec<&str> {
    let (mut parts, mut depth, mut start) = (Vec::new(), 0usize, 0);
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) => {
                if c == q || (q == '[' && c == ']') {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' | '`' | '[' => quote = Some(c),
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    parts.push(&s[start..i]);
                    start = i + 1;
                }
                _ => {}
            },
        }
    }
    parts.push(&s[start..]);
    parts
}

/// The balanced `( ... )` group at the start of `s`, without the parentheses.
fn paren_group(s: &str) -> Option<&str> {
    let s = s.trim_start();
    if !s.starts_with('(') {
        return None;
    }
    let (mut depth, mut quote) = (0usize, None::<char>);
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' | '`' => quote = Some(c),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(s[1..i].trim());
                    }
                }
                _ => {}
            },
        }
    }
    None
}

/// Finds `CHECK (...)` clauses in a `CREATE TABLE` statement. A check inside a
/// column definition is tied to that column; a table-level one is not.
fn parse_checks(create_sql: &str) -> Vec<Check> {
    let (Some(open), Some(close)) = (create_sql.find('('), create_sql.rfind(')')) else {
        return Vec::new();
    };
    if close <= open {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in split_top_level(&create_sql[open + 1..close]) {
        let item = item.trim();
        let upper = item.to_ascii_uppercase();
        let table_level = ["CHECK", "CONSTRAINT", "PRIMARY", "UNIQUE", "FOREIGN"]
            .iter()
            .any(|k| {
                upper.starts_with(k)
                    && !upper[k.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
            });
        let column = if table_level {
            None
        } else {
            let name = item.split_whitespace().next().unwrap_or("");
            Some(
                name.trim_matches(|c| matches!(c, '"' | '`' | '[' | ']' | '\''))
                    .to_string(),
            )
        };
        let mut from = 0;
        // Every `CHECK` keyword in the item, not inside a string.
        while let Some(pos) = upper[from..].find("CHECK") {
            let at = from + pos;
            from = at + 5;
            let before_ok =
                at == 0 || !upper[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
            if before_ok && let Some(expr) = paren_group(&item[at + 5..]) {
                out.push(Check {
                    column: column.clone(),
                    expr: expr.to_string(),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> SqliteClient {
        SqliteClient::open_memory()
    }

    #[test]
    fn read_only_transaction_refuses_writes_and_restores_the_session() {
        let mut c = client();
        c.execute("create table t(a);").unwrap();
        c.exporter().begin_read_only().unwrap();
        for sql in [
            "insert into t values (1)",
            "create table u(a)",
            "drop table t",
        ] {
            let e = c.execute(sql).unwrap_err().to_string();
            assert!(e.contains("readonly"), "{sql}: {e}");
        }
        // Nested, it would end the user's own transaction.
        assert!(c.exporter().begin_read_only().is_err());
        c.exporter().end_read_only();
        c.execute("insert into t values (1)").unwrap();

        // Left as it was when the session had `query_only` on already.
        c.execute("pragma query_only = on;").unwrap();
        c.exporter().begin_read_only().unwrap();
        c.exporter().end_read_only();
        assert!(c.execute("insert into t values (2)").is_err());
    }

    #[test]
    fn two_statements_two_results() {
        let mut c = client();
        let r = c
            .execute("create table t(a); insert into t values (1),(2);")
            .unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[1], StatementResult::Affected(2));
    }

    #[test]
    fn mixed_value_types() {
        let mut c = client();
        let r = c.execute("select null, 1, 2.5, 'hi', x'0102';").unwrap();
        let StatementResult::Rows(rs) = &r[0] else {
            panic!("expected rows")
        };
        assert_eq!(
            rs.rows[0],
            vec![
                Value::Null,
                Value::Integer(1),
                Value::Real(2.5),
                Value::Text("hi".into()),
                Value::Blob(vec![1, 2]),
            ]
        );
    }

    #[test]
    fn zero_rows_keeps_columns() {
        let mut c = client();
        c.execute("create table t(a);").unwrap();
        let r = c.execute("select a from t where 0;").unwrap();
        let StatementResult::Rows(rs) = &r[0] else {
            panic!("expected rows")
        };
        assert_eq!(rs.columns, vec!["a"]);
        assert!(rs.rows.is_empty());
    }

    #[test]
    fn update_count() {
        let mut c = client();
        c.execute("create table t(a); insert into t values (1),(2),(3);")
            .unwrap();
        let r = c.execute("update t set a = 0;").unwrap();
        assert_eq!(r, vec![StatementResult::Affected(3)]);
    }

    #[test]
    fn error_halts_remaining_statements() {
        let mut c = client();
        let err = c
            .execute("select * from missing; create table later(a);")
            .unwrap_err();
        assert!(err.to_string().contains("no such table: missing"));
        assert!(c.tables(Some("later")).unwrap().is_empty());
    }

    #[test]
    fn error_keeps_partial_results() {
        let mut c = client();
        let err = c.execute("select 1; select * from missing;").unwrap_err();
        assert_eq!(err.partial().len(), 1);
    }

    #[test]
    fn interrupt_long_query_then_reuse() {
        let mut c = client();
        let h = c.interrupt_handle();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            h.interrupt();
        });
        let err = c
            .execute(
                "with recursive c(x) as (select 1 union all select x+1 from c) \
                 select count(*) from c;",
            )
            .unwrap_err();
        t.join().unwrap();
        assert!(matches!(err, ClientError::Interrupted { .. }));
        assert!(c.execute("select 1;").is_ok());
    }

    #[test]
    fn tables_exclude_internal_objects() {
        let mut c = client();
        c.execute("create table users(id integer primary key autoincrement);")
            .unwrap();
        c.execute("insert into users default values;").unwrap();
        assert_eq!(c.tables(None).unwrap(), vec!["users"]);
        assert!(
            !c.schema(None)
                .unwrap()
                .iter()
                .any(|s| s.contains("sqlite_sequence"))
        );
    }

    #[test]
    fn prefix_filters_and_sorts() {
        let mut c = client();
        c.execute("create table users(a); create table user_roles(a); create table orders(a);")
            .unwrap();
        assert_eq!(c.tables(Some("user")).unwrap(), vec!["user_roles", "users"]);
    }

    #[test]
    fn views_only() {
        let mut c = client();
        c.execute("create table t(a); create view v as select a from t;")
            .unwrap();
        assert_eq!(c.views(None).unwrap(), vec!["v"]);
        assert_eq!(c.tables(None).unwrap(), vec!["t", "v"]);
    }

    #[test]
    fn columns_of_table() {
        let mut c = client();
        c.execute("create table p(id integer primary key, name text not null default 'x');")
            .unwrap();
        let cols = c.columns("p").unwrap();
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].name, "id");
        assert_eq!(cols[0].type_name, "INTEGER");
        assert!(cols[0].primary_key);
        assert_eq!(cols[1].name, "name");
        assert!(cols[1].not_null);
        assert_eq!(cols[1].default.as_deref(), Some("'x'"));
    }

    #[test]
    fn indexes_and_schema_by_table() {
        let mut c = client();
        c.execute(
            "create table users(id, email); create index idx_users_email on users(email); \
             create table other(a); create index idx_other on other(a);",
        )
        .unwrap();
        let idx = c.indexes(Some("users")).unwrap();
        assert_eq!(idx.rows.len(), 1);
        assert_eq!(idx.rows[0][0], Value::Text("idx_users_email".into()));
        assert_eq!(c.schema(Some("users")).unwrap().len(), 2);
        assert_eq!(c.indexes(None).unwrap().rows.len(), 2);
    }

    #[test]
    fn databases_lists_main() {
        let mut c = client();
        let rs = c.databases().unwrap();
        assert_eq!(rs.rows[0][1], Value::Text("main".into()));
    }

    #[test]
    fn open_creates_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("new.db");
        let mut c = SqliteClient::open(Some(p.to_str().unwrap())).unwrap();
        c.execute("create table t(a);").unwrap();
        assert!(p.exists());
    }
}
