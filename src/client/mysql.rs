//! MySQL client built on the sync `mysql` crate.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mysql::prelude::Queryable;
use mysql::{Conn, Opts, OptsBuilder, Params, Row};

use crate::dialect;
use crate::server::Server;
use crate::sql::split_statements_with;

use super::{
    Check, Client, ClientError, ColumnInfo, ColumnMeta, Constraints, Export, ExportPlan,
    ExportTable, ForeignKey, Interrupt, Relation, RelationKind, ResultSet, StatementResult, Value,
};

pub use options::MySqlOptions;

mod options;
mod value;

/// `ER_QUERY_INTERRUPTED`: the statement was stopped by `KILL QUERY`.
const QUERY_INTERRUPTED: u16 = 1317;

/// `ER_CANT_CHANGE_TX_CHARACTERISTICS`: a transaction is running.
const TRANSACTION_IN_PROGRESS: u16 = 1568;

/// Schemas that hold server metadata, left out of `db.` completion.
const SYSTEM_SCHEMAS: &str = "'information_schema','mysql','performance_schema','sys'";

pub struct MySqlClient {
    conn: Conn,
    opts: Opts,
    user: String,
    host: String,
    database: Option<String>,
    /// Set by [`MySqlInterrupt`]. `KILL QUERY` does not always fail the statement
    /// (an interrupted `SLEEP()` just returns 1), so the client checks this too.
    interrupted: Arc<AtomicBool>,
}

/// Stops the running statement from a second connection.
struct MySqlInterrupt {
    opts: Opts,
    id: u32,
    interrupted: Arc<AtomicBool>,
}

impl Interrupt for MySqlInterrupt {
    fn interrupt(&self) {
        self.interrupted.store(true, Ordering::SeqCst);
        // A failed kill is ignored: the statement then runs to completion.
        if let Ok(mut c) = Conn::new(self.opts.clone()) {
            let _ = c.query_drop(format!("KILL QUERY {}", self.id));
        }
    }
}

fn convert_err(err: mysql::Error, partial: Vec<StatementResult>) -> ClientError {
    match err {
        mysql::Error::MySqlError(e) if e.code == QUERY_INTERRUPTED => {
            ClientError::Interrupted { partial }
        }
        e => ClientError::Sql {
            message: e.to_string(),
            partial,
        },
    }
}

fn err(e: mysql::Error) -> ClientError {
    convert_err(e, Vec::new())
}

/// Converts a row using its own column metadata.
fn row_values(row: Row) -> Vec<Value> {
    let kinds: Vec<_> = row
        .columns_ref()
        .iter()
        .map(|c| value::kind_of(c.column_type(), c.character_set()))
        .collect();
    row.unwrap()
        .into_iter()
        .zip(kinds)
        .map(|(v, k)| value::convert(k, v))
        .collect()
}

/// Type name, primary-key flag and boolean-ness (`TINYINT(1)`, MySQL's
/// `BOOLEAN`) of a result column.
fn column_meta(c: &mysql::Column) -> ColumnMeta {
    use mysql::consts::{ColumnFlags, ColumnType as T};
    let ty = c.column_type();
    let boolean = ty == T::MYSQL_TYPE_TINY && c.column_length() == 1;
    let name = match ty {
        T::MYSQL_TYPE_TINY if boolean => "tinyint(1)".to_string(),
        T::MYSQL_TYPE_TINY => "tinyint".into(),
        T::MYSQL_TYPE_SHORT => "smallint".into(),
        T::MYSQL_TYPE_INT24 => "mediumint".into(),
        T::MYSQL_TYPE_LONG => "int".into(),
        T::MYSQL_TYPE_LONGLONG => "bigint".into(),
        T::MYSQL_TYPE_DECIMAL | T::MYSQL_TYPE_NEWDECIMAL => "decimal".into(),
        T::MYSQL_TYPE_VAR_STRING | T::MYSQL_TYPE_VARCHAR => "varchar".into(),
        T::MYSQL_TYPE_STRING => "char".into(),
        other => format!("{other:?}")
            .trim_start_matches("MYSQL_TYPE_")
            .to_ascii_lowercase(),
    };
    ColumnMeta {
        type_name: Some(name),
        primary_key: c.flags().contains(ColumnFlags::PRI_KEY_FLAG),
        boolean,
        json: ty == T::MYSQL_TYPE_JSON,
        foreign_key: None,
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::Text(t) | Value::Numeric(t) => t.clone(),
        Value::Integer(i) => i.to_string(),
        Value::Blob(b) => String::from_utf8_lossy(b).into_owned(),
        _ => String::new(),
    }
}

/// Escapes `%`, `_` and `\` for `LIKE` (MySQL's default escape is `\`).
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

fn quote_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// Orders `(name, definition)` views so each comes after the views it reads.
fn by_dependency(mut pending: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut ordered = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let ready = pending.iter().position(|(name, body)| {
            !pending
                .iter()
                .any(|(other, _)| other != name && body.contains(&quote_ident(other)))
        });
        // Views cannot form a cycle; a false match must not loop forever.
        ordered.push(pending.remove(ready.unwrap_or(0)));
    }
    ordered
}

fn builder(o: &MySqlOptions) -> OptsBuilder {
    let b = OptsBuilder::new()
        .ip_or_hostname(Some(o.host.clone()))
        .tcp_port(o.port)
        .user(Some(o.user.clone()))
        .pass(o.password.clone())
        .db_name(o.database.clone())
        // Metadata queries use `DATABASE()`, which a cached prepared statement
        // keeps resolving to the database it was first prepared under, so they
        // would go stale after `USE`.
        .stmt_cache_size(0)
        .tcp_connect_timeout(Some(Duration::from_secs(10)));
    match &o.socket {
        Some(s) => b.socket(Some(s.clone())).prefer_socket(true),
        None => b,
    }
}

pub fn open(o: &MySqlOptions) -> Result<Box<dyn Client>, ClientError> {
    Ok(Box::new(MySqlClient::open(o)?))
}

impl MySqlClient {
    pub fn open(o: &MySqlOptions) -> Result<Self, ClientError> {
        let opts = Opts::from(builder(o));
        let conn = Conn::new(opts.clone()).map_err(|e| {
            let at = o
                .socket
                .clone()
                .unwrap_or_else(|| format!("{}:{}", o.host, o.port));
            ClientError::Open(format!("cannot connect to {}@{at}: {e}", o.user))
        })?;
        let mut c = Self {
            conn,
            opts,
            user: o.user.clone(),
            host: o.host.clone(),
            database: None,
            interrupted: Arc::default(),
        };
        c.sync_database();
        Ok(c)
    }

    /// Re-reads the current database (after connecting or `USE`).
    fn sync_database(&mut self) {
        self.database = self
            .conn
            .query_first::<Option<String>, _>("SELECT DATABASE()")
            .ok()
            .flatten()
            .flatten();
    }

    fn run_one(&mut self, sql: &str) -> Result<Vec<StatementResult>, mysql::Error> {
        let mut out = Vec::new();
        // Where each column of each result comes from: schema, table, column.
        let mut origins: Vec<Vec<(String, String, String)>> = Vec::new();
        let mut result = self.conn.query_iter(sql)?;
        while let Some(set) = result.iter() {
            let columns: Vec<String> = set
                .columns()
                .as_ref()
                .iter()
                .map(|c| c.name_str().into_owned())
                .collect();
            if columns.is_empty() {
                out.push(StatementResult::Affected(set.affected_rows()));
                continue;
            }
            let meta = set.columns().as_ref().iter().map(column_meta).collect();
            origins.push(
                set.columns()
                    .as_ref()
                    .iter()
                    .map(|c| {
                        (
                            c.schema_str().into_owned(),
                            c.org_table_str().into_owned(),
                            c.org_name_str().into_owned(),
                        )
                    })
                    .collect(),
            );
            let mut rows = Vec::new();
            for row in set {
                rows.push(row_values(row?));
            }
            out.push(StatementResult::Rows(ResultSet {
                columns,
                rows,
                meta,
            }));
        }
        drop(result);
        self.flag_foreign_keys(&mut out, &origins);
        Ok(out)
    }

    /// Marks the result columns that belong to a foreign key. Done once the
    /// results are read, as the connection is busy until then.
    fn flag_foreign_keys(
        &mut self,
        results: &mut [StatementResult],
        origins: &[Vec<(String, String, String)>],
    ) {
        let mut known: std::collections::HashMap<(String, String), Vec<ForeignKey>> =
            Default::default();
        let sets = results.iter_mut().filter_map(|r| match r {
            StatementResult::Rows(rs) => Some(rs),
            _ => None,
        });
        for (rs, cols) in sets.zip(origins) {
            for (meta, (schema, table, column)) in rs.meta.iter_mut().zip(cols) {
                if table.is_empty() || column.is_empty() {
                    continue;
                }
                let keys = known
                    .entry((schema.clone(), table.clone()))
                    .or_insert_with(|| {
                        self.conn
                            .exec::<(String, String, String), _, _>(
                                "SELECT COLUMN_NAME, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
                                 FROM information_schema.KEY_COLUMN_USAGE \
                                 WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                                 AND REFERENCED_TABLE_NAME IS NOT NULL",
                                (schema.as_str(), table.as_str()),
                            )
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(column, ref_table, ref_column)| ForeignKey {
                                column,
                                ref_table,
                                ref_column,
                            })
                            .collect()
                    });
                meta.foreign_key = keys
                    .iter()
                    .find(|k| k.column.eq_ignore_ascii_case(column))
                    .cloned();
            }
        }
    }

    fn query_set(&mut self, sql: &str, params: Params) -> Result<ResultSet, ClientError> {
        let mut result = self.conn.exec_iter(sql, params).map_err(err)?;
        let mut rs = ResultSet::default();
        if let Some(set) = result.iter() {
            rs.columns = set
                .columns()
                .as_ref()
                .iter()
                .map(|c| c.name_str().into_owned())
                .collect();
            rs.meta = set.columns().as_ref().iter().map(column_meta).collect();
            for row in set {
                rs.rows.push(row_values(row.map_err(err)?));
            }
        }
        Ok(rs)
    }

    fn names(&mut self, sql: &str, params: Params) -> Result<Vec<String>, ClientError> {
        Ok(self
            .query_set(sql, params)?
            .rows
            .iter()
            .filter_map(|r| r.first().map(text))
            .collect())
    }
}

impl Client for MySqlClient {
    fn server(&self) -> Server {
        Server::MySql
    }

    fn execute(&mut self, sql: &str) -> Result<Vec<StatementResult>, ClientError> {
        let mut results = Vec::new();
        for stmt in split_statements_with(sql, &dialect::mysql::RULES) {
            self.interrupted.store(false, Ordering::SeqCst);
            let outcome = self.run_one(stmt);
            if stmt
                .split_whitespace()
                .next()
                .is_some_and(|w| w.eq_ignore_ascii_case("use"))
            {
                self.sync_database();
            }
            if self.interrupted.swap(false, Ordering::SeqCst) {
                return Err(ClientError::Interrupted { partial: results });
            }
            match outcome {
                Ok(r) => results.extend(r),
                Err(e) => return Err(convert_err(e, results)),
            }
        }
        Ok(results)
    }

    fn tables(&mut self, prefix: Option<&str>) -> Result<Vec<String>, ClientError> {
        self.names(
            "SELECT TABLE_NAME FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME LIKE ? ORDER BY 1",
            Params::Positional(vec![like_prefix(prefix.unwrap_or("")).into()]),
        )
    }

    fn views(&mut self, prefix: Option<&str>) -> Result<Vec<String>, ClientError> {
        self.names(
            "SELECT TABLE_NAME FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'VIEW' AND TABLE_NAME LIKE ? \
             ORDER BY 1",
            Params::Positional(vec![like_prefix(prefix.unwrap_or("")).into()]),
        )
    }

    fn indexes(&mut self, table: Option<&str>) -> Result<ResultSet, ClientError> {
        self.query_set(
            "SELECT INDEX_NAME AS name, \
               CONCAT(IF(NON_UNIQUE = 0, 'UNIQUE ', ''), 'INDEX ', INDEX_NAME, ' ON ', \
                      TABLE_NAME, ' (', \
                      GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX SEPARATOR ', '), ')') AS `sql` \
             FROM information_schema.STATISTICS \
             WHERE TABLE_SCHEMA = DATABASE() AND (? IS NULL OR TABLE_NAME = ?) \
             GROUP BY TABLE_NAME, INDEX_NAME, NON_UNIQUE ORDER BY TABLE_NAME, INDEX_NAME",
            Params::Positional(vec![table.into(), table.into()]),
        )
    }

    fn schema(&mut self, table: Option<&str>) -> Result<Vec<String>, ClientError> {
        let names = match table {
            Some(t) => vec![t.to_string()],
            None => self.tables(None)?,
        };
        let mut out = Vec::new();
        for name in names {
            let rs = self.query_set(
                &format!("SHOW CREATE TABLE {}", quote_ident(&name)),
                Params::Empty,
            )?;
            if let Some(stmt) = rs.rows.first().and_then(|r| r.get(1)) {
                out.push(text(stmt));
            }
        }
        Ok(out)
    }

    fn databases(&mut self) -> Result<ResultSet, ClientError> {
        self.query_set(
            "SELECT SCHEMA_NAME AS name FROM information_schema.SCHEMATA ORDER BY 1",
            Params::Empty,
        )
    }

    fn columns(&mut self, table: &str) -> Result<Vec<ColumnInfo>, ClientError> {
        let rs = self.query_set(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY \
             FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
            Params::Positional(vec![table.into()]),
        )?;
        Ok(rs.rows.iter().map(|r| column_info(&r[0..5])).collect())
    }

    fn constraints(&mut self, table: &str) -> Result<Constraints, ClientError> {
        let checks = self.query_set(
            "SELECT cc.CHECK_CLAUSE FROM information_schema.CHECK_CONSTRAINTS cc \
             JOIN information_schema.TABLE_CONSTRAINTS tc \
               ON tc.CONSTRAINT_SCHEMA = cc.CONSTRAINT_SCHEMA \
              AND tc.CONSTRAINT_NAME = cc.CONSTRAINT_NAME \
             WHERE tc.TABLE_SCHEMA = DATABASE() AND tc.TABLE_NAME = ? \
               AND tc.CONSTRAINT_TYPE = 'CHECK' ORDER BY cc.CONSTRAINT_NAME",
            Params::Positional(vec![table.into()]),
        );
        // Servers without `CHECK_CONSTRAINTS` have no checks to show.
        let checks = checks
            .map(|rs| {
                rs.rows
                    .iter()
                    .map(|r| Check {
                        column: None,
                        expr: text(&r[0]),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let fks = self.query_set(
            "SELECT COLUMN_NAME, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
             FROM information_schema.KEY_COLUMN_USAGE \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? \
               AND REFERENCED_TABLE_NAME IS NOT NULL \
             ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION",
            Params::Positional(vec![table.into()]),
        )?;
        Ok(Constraints {
            checks,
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

    /// All tables and views of the current database with their columns, in one query.
    fn relations(&mut self) -> Result<Vec<Relation>, ClientError> {
        let rs = self.query_set(
            "SELECT t.TABLE_NAME, t.TABLE_TYPE, \
               c.COLUMN_NAME, c.COLUMN_TYPE, c.IS_NULLABLE, c.COLUMN_DEFAULT, c.COLUMN_KEY \
             FROM information_schema.TABLES t \
             LEFT JOIN information_schema.COLUMNS c \
               ON c.TABLE_SCHEMA = t.TABLE_SCHEMA AND c.TABLE_NAME = t.TABLE_NAME \
             WHERE t.TABLE_SCHEMA = DATABASE() \
             ORDER BY t.TABLE_NAME, c.ORDINAL_POSITION",
            Params::Empty,
        )?;
        let mut out: Vec<Relation> = Vec::new();
        for r in &rs.rows {
            let name = text(&r[0]);
            if out.last().is_none_or(|l| l.name != name) {
                let kind = if text(&r[1]) == "VIEW" {
                    RelationKind::View
                } else {
                    RelationKind::Table
                };
                out.push(Relation {
                    schema: None,
                    name,
                    kind,
                    columns: Vec::new(),
                });
            }
            if r[2] != Value::Null {
                out.last_mut().unwrap().columns.push(column_info(&r[2..7]));
            }
        }
        Ok(out)
    }

    fn database_names(&mut self) -> Result<Vec<String>, ClientError> {
        self.names(
            "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY 1",
            Params::Empty,
        )
    }

    fn qualified_tables(&mut self) -> Result<Vec<(String, String)>, ClientError> {
        let rs = self.query_set(
            &format!(
                "SELECT TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES \
                 WHERE TABLE_SCHEMA NOT IN ({SYSTEM_SCHEMAS}) ORDER BY 1, 2"
            ),
            Params::Empty,
        )?;
        Ok(rs.rows.iter().map(|r| (text(&r[0]), text(&r[1]))).collect())
    }

    fn exporter(&mut self) -> &mut dyn Export {
        self
    }

    fn interrupt_handle(&self) -> Arc<dyn Interrupt> {
        Arc::new(MySqlInterrupt {
            opts: self.opts.clone(),
            id: self.conn.connection_id(),
            interrupted: Arc::clone(&self.interrupted),
        })
    }

    fn database(&self) -> Option<String> {
        self.database.clone()
    }

    fn prompt_label(&self) -> String {
        match &self.database {
            Some(db) => format!("{}@{}/{db}", self.user, self.host),
            None => format!("{}@{}", self.user, self.host),
        }
    }
}

impl Export for MySqlClient {
    fn begin_read_only(&mut self) -> Result<(), ClientError> {
        // `START TRANSACTION` would commit the one that is open, so ask first:
        // the server refuses to change the characteristics of a running one.
        match self.conn.query_drop("SET TRANSACTION READ ONLY") {
            Ok(()) => {}
            Err(mysql::Error::MySqlError(e)) if e.code == TRANSACTION_IN_PROGRESS => {
                return Err(ClientError::Unsupported(
                    "a transaction is open: commit or roll it back first".into(),
                ));
            }
            Err(e) => return Err(err(e)),
        }
        self.conn
            .query_drop("START TRANSACTION READ ONLY, WITH CONSISTENT SNAPSHOT")
            .map_err(err)
    }

    fn end_read_only(&mut self) {
        let _ = self.conn.query_drop("ROLLBACK");
    }

    fn export_plan(&mut self, table: Option<&str>) -> Result<ExportPlan, ClientError> {
        let mut plan = ExportPlan::default();
        let db = self
            .names("SELECT DATABASE()", Params::Empty)?
            .pop()
            .filter(|d| !d.is_empty())
            .ok_or_else(|| ClientError::Unsupported("no database selected".into()))?;
        let tables = self.names(
            "SELECT TABLE_NAME FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE' \
               AND (? IS NULL OR TABLE_NAME = ?) ORDER BY 1",
            Params::Positional(vec![table.into(), table.into()]),
        )?;
        if let Some(t) = table
            && tables.is_empty()
        {
            return Err(ClientError::Unsupported(format!("no such table: {t}")));
        }
        for name in tables {
            let rs = self.query_set(
                &format!("SHOW CREATE TABLE {}", quote_ident(&name)),
                Params::Empty,
            )?;
            let create = rs.rows.first().and_then(|r| r.get(1)).map(text);
            let columns = self.names(
                "SELECT COLUMN_NAME FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? \
                   AND EXTRA NOT LIKE '%VIRTUAL GENERATED%' \
                   AND EXTRA NOT LIKE '%STORED GENERATED%' \
                 ORDER BY ORDINAL_POSITION",
                Params::Positional(vec![name.as_str().into()]),
            )?;
            plan.tables.push(ExportTable {
                create: create.unwrap_or_default(),
                name,
                columns,
                overriding: false,
            });
        }
        // Saved in the loading session, which may not have the checks on.
        plan.before
            .push("SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0".into());
        if table.is_none() {
            let views = self.query_set(
                "SELECT TABLE_NAME, VIEW_DEFINITION FROM information_schema.VIEWS \
                 WHERE TABLE_SCHEMA = DATABASE() ORDER BY 1",
                Params::Empty,
            )?;
            // Without the database name, so the dump loads into any database.
            let qualifier = format!("{}.", quote_ident(&db));
            let views = views
                .rows
                .iter()
                .map(|r| (text(&r[0]), text(&r[1]).replace(&qualifier, "")))
                .collect();
            for (name, body) in by_dependency(views) {
                plan.after
                    .push(format!("CREATE VIEW {} AS {body}", quote_ident(&name)));
            }
            let other = self.query_set(
                "SELECT 'trigger', TRIGGER_NAME FROM information_schema.TRIGGERS \
                   WHERE TRIGGER_SCHEMA = DATABASE() \
                 UNION ALL SELECT LOWER(ROUTINE_TYPE), ROUTINE_NAME \
                   FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE()",
                Params::Empty,
            )?;
            plan.skipped = other
                .rows
                .iter()
                .map(|r| format!("{} {}", text(&r[0]), text(&r[1])))
                .collect();
        }
        plan.after
            .push("SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS".into());
        Ok(plan)
    }
}

/// `COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY`.
fn column_info(r: &[Value]) -> ColumnInfo {
    ColumnInfo {
        name: text(&r[0]),
        type_name: text(&r[1]),
        not_null: text(&r[2]) == "NO",
        default: match &r[3] {
            Value::Null => None,
            v => Some(text(v)),
        },
        primary_key: text(&r[4]) == "PRI",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_and_like_patterns() {
        assert_eq!(quote_ident("a`b"), "`a``b`");
        assert_eq!(like_prefix("us_r%"), "us\\_r\\%%");
    }
}
