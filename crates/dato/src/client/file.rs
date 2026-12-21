//! File client: SQL over static JSON, BSON, XML, CSV and Parquet files.
//!
//! The engine lives in the `dato-file` crate; this adapts it to [`Client`]:
//! results become [`ResultSet`]s, errors become [`ClientError`]s, and the
//! tables of the files are described the way the shell expects.
//!
//! Opening files is like opening a database: every file becomes a table named
//! after its file name. The files are only read. `CREATE TABLE ... AS` keeps
//! its result in memory for the rest of the session.

use std::path::Path;
use std::sync::Arc;

use dato_file::types::{DataType, FileError, SchemaRef, Value as Cell};
use dato_file::{Engine, Interrupter, Outcome, type_name};

use crate::dialect::file::RULES;
use crate::server::Server;
use crate::sql::split_statements_with;

use super::{
    Client, ClientError, ColumnInfo, ColumnMeta, Constraints, Export, ExportPlan, ExportTable,
    Interrupt, ResultSet, Source, StatementResult, Value,
};

/// What to open: files, or directories holding them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileOptions {
    /// A file, or a directory whose files with a supported extension are all
    /// opened (not its subdirectories).
    pub paths: Vec<String>,
}

pub struct FileClient {
    engine: Engine,
}

struct Cancel(Interrupter);

impl Interrupt for Cancel {
    fn interrupt(&self) {
        self.0.interrupt();
    }
}

fn open_error(err: FileError) -> ClientError {
    ClientError::Open(err.to_string())
}

fn query_error(err: &FileError, partial: Vec<StatementResult>) -> ClientError {
    match err {
        FileError::Interrupted => ClientError::Interrupted { partial },
        other => ClientError::Sql {
            message: other.to_string(),
            partial,
        },
    }
}

fn value_of(v: &Cell) -> Value {
    match v {
        Cell::Null => Value::Null,
        Cell::Boolean(b) => Value::Text(b.to_string()),
        Cell::Int64(i) => Value::Integer(*i),
        Cell::Float64(f) => Value::Real(*f),
        Cell::Utf8(s) => Value::Text(s.to_string()),
        Cell::Date(d) => Value::Text(d.to_string()),
        Cell::Timestamp(t) => Value::Text(t.to_string()),
    }
}

fn meta_of(schema: &SchemaRef) -> Vec<ColumnMeta> {
    schema
        .fields
        .iter()
        .map(|f| ColumnMeta {
            type_name: Some(type_name(f.data_type).into()),
            boolean: f.data_type == DataType::Boolean,
            ..Default::default()
        })
        .collect()
}

impl FileClient {
    pub fn open(opts: &FileOptions) -> Result<Self, ClientError> {
        Ok(Self {
            engine: Engine::open(&opts.paths).map_err(open_error)?,
        })
    }

    fn run_one(
        &mut self,
        stmt: &str,
        partial: &[StatementResult],
    ) -> Result<StatementResult, ClientError> {
        let outcome = self
            .engine
            .run(stmt)
            .map_err(|e| query_error(&e, partial.to_vec()))?;
        Ok(match outcome {
            Outcome::Plan(plan) => {
                let mut rs = ResultSet::new(&["plan"]);
                rs.rows = plan
                    .lines()
                    .map(|l| vec![Value::Text(l.to_string())])
                    .collect();
                StatementResult::Rows(rs)
            }
            Outcome::Created { rows, .. } => StatementResult::Affected(rows),
            Outcome::Rows { schema, rows } => StatementResult::Rows(ResultSet {
                columns: schema.fields.iter().map(|f| f.name.clone()).collect(),
                rows: rows
                    .iter()
                    .map(|r| r.0.iter().map(value_of).collect())
                    .collect(),
                meta: meta_of(&schema),
            }),
        })
    }

    fn schema_of(&self, table: &str) -> Result<SchemaRef, ClientError> {
        self.engine
            .schema(table)
            .ok_or_else(|| ClientError::Unsupported(format!("no such table: {table}")))
    }

    /// `CREATE TABLE` text for a table, as `\schema` and exports show it.
    fn create_sql(&self, table: &str) -> Result<String, ClientError> {
        let schema = self.schema_of(table)?;
        let cols: Vec<String> = schema
            .fields
            .iter()
            .map(|f| {
                format!(
                    "  {} {}{}",
                    self.quote_ident(&f.name),
                    type_name(f.data_type).to_uppercase(),
                    if f.nullable { "" } else { " NOT NULL" }
                )
            })
            .collect();
        Ok(format!(
            "CREATE TABLE {} (\n{}\n)",
            self.quote_ident(table),
            cols.join(",\n")
        ))
    }
}

impl Client for FileClient {
    fn server(&self) -> Server {
        Server::File
    }

    fn execute(&mut self, sql: &str) -> Result<Vec<StatementResult>, ClientError> {
        self.engine.clear_interrupt();
        let mut results = Vec::new();
        for stmt in split_statements_with(sql, &RULES) {
            let r = self.run_one(stmt, &results)?;
            results.push(r);
        }
        Ok(results)
    }

    fn tables(&mut self, prefix: Option<&str>) -> Result<Vec<String>, ClientError> {
        Ok(self.engine.tables(prefix.unwrap_or("")))
    }

    fn views(&mut self, _prefix: Option<&str>) -> Result<Vec<String>, ClientError> {
        Ok(Vec::new())
    }

    fn indexes(&mut self, _table: Option<&str>) -> Result<ResultSet, ClientError> {
        Ok(ResultSet::new(&["name", "sql"]))
    }

    fn schema(&mut self, table: Option<&str>) -> Result<Vec<String>, ClientError> {
        let names = match table {
            Some(t) => vec![self.resolve_table(t)?],
            None => self.tables(None)?,
        };
        names.iter().map(|n| self.create_sql(n)).collect()
    }

    /// One row per open table: its name and the file it reads.
    fn databases(&mut self) -> Result<ResultSet, ClientError> {
        let mut rs = ResultSet::new(&["table", "source"]);
        for name in self.tables(None)? {
            let source = self
                .engine
                .path(&name)
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            rs.rows.push(vec![Value::Text(name), Value::Text(source)]);
        }
        Ok(rs)
    }

    fn columns(&mut self, table: &str) -> Result<Vec<ColumnInfo>, ClientError> {
        let table = self.resolve_table(table)?;
        Ok(self
            .schema_of(&table)?
            .fields
            .iter()
            .map(|f| ColumnInfo {
                name: f.name.clone(),
                type_name: type_name(f.data_type).into(),
                not_null: !f.nullable,
                default: None,
                primary_key: false,
            })
            .collect())
    }

    fn constraints(&mut self, _table: &str) -> Result<Constraints, ClientError> {
        Ok(Constraints::default())
    }

    fn exporter(&mut self) -> &mut dyn Export {
        self
    }

    fn interrupt_handle(&self) -> Arc<dyn Interrupt> {
        Arc::new(Cancel(self.engine.interrupter()))
    }

    fn prompt_label(&self) -> String {
        match self.engine.sources() {
            [one] => one
                .path
                .file_name()
                .map_or_else(|| one.table.clone(), |f| f.to_string_lossy().into_owned()),
            many => format!("{} files", many.len()),
        }
    }

    fn load(&mut self, path: &Path) -> Result<Vec<Source>, ClientError> {
        self.engine
            .load(&path.to_string_lossy())
            .map_err(open_error)
    }

    fn sources(&self) -> Vec<Source> {
        self.engine.sources().to_vec()
    }
}

impl Export for FileClient {
    // Files are never written, so a read needs no transaction to be safe.
    fn begin_read_only(&mut self) -> Result<(), ClientError> {
        Ok(())
    }

    fn end_read_only(&mut self) {}

    fn export_plan(&mut self, table: Option<&str>) -> Result<ExportPlan, ClientError> {
        let names = match table {
            Some(t) => vec![self.resolve_table(t)?],
            None => self.tables(None)?,
        };
        let mut plan = ExportPlan::default();
        for name in names {
            let schema = self.schema_of(&name)?;
            plan.tables.push(ExportTable {
                create: self.create_sql(&name)?,
                columns: schema.fields.iter().map(|f| f.name.clone()).collect(),
                name,
                overriding: false,
            });
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{ConnectOptions, open};

    fn dir() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("people.csv"),
            "id,name,age\n1,Ann,30\n2,Bob,25\n3,Cy,41\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("pets.json"),
            r#"[{"owner": 1, "pet": "cat"}, {"owner": 3, "pet": "dog"}]"#,
        )
        .unwrap();
        std::fs::write(d.path().join("notes.txt"), "ignored").unwrap();
        d
    }

    fn client(d: &tempfile::TempDir) -> Box<dyn Client> {
        let opts = ConnectOptions::file([d.path().to_str().unwrap()]);
        open(&opts).unwrap()
    }

    fn rows(c: &mut dyn Client, sql: &str) -> Vec<Vec<Value>> {
        match c.execute(sql).unwrap().pop().unwrap() {
            StatementResult::Rows(rs) => rs.rows,
            other => panic!("not rows: {other:?}"),
        }
    }

    #[test]
    fn directory_opens_supported_files_as_tables() {
        let d = dir();
        let mut c = client(&d);
        assert_eq!(c.server(), Server::File);
        assert_eq!(c.tables(None).unwrap(), ["people", "pets"]);
        assert_eq!(c.tables(Some("pe")).unwrap(), ["people", "pets"]);
        assert_eq!(c.tables(Some("peo")).unwrap(), ["people"]);
    }

    #[test]
    fn select_filters_and_joins() {
        let d = dir();
        let mut c = client(&d);
        assert_eq!(
            rows(
                &mut *c,
                "select name from people where age > 28 order by id"
            ),
            [[Value::Text("Ann".into())], [Value::Text("Cy".into())]]
        );
        assert_eq!(
            rows(
                &mut *c,
                "select p.name, t.pet from people p join pets t on t.owner = p.id order by p.id"
            )
            .len(),
            2
        );
    }

    #[test]
    fn several_statements_and_create_table_as() {
        let d = dir();
        let mut c = client(&d);
        let r = c
            .execute(
                "create table old as select * from people where age > 28; select count(*) from old",
            )
            .unwrap();
        assert_eq!(r[0], StatementResult::Affected(2));
        assert_eq!(c.tables(None).unwrap(), ["old", "people", "pets"]);
    }

    #[test]
    fn errors_keep_earlier_results() {
        let d = dir();
        let mut c = client(&d);
        let err = c
            .execute("select * from people; select * from nope")
            .unwrap_err();
        assert_eq!(err.partial().len(), 1);
    }

    #[test]
    fn explain_returns_the_plan() {
        let d = dir();
        let mut c = client(&d);
        assert!(!rows(&mut *c, "explain select * from people").is_empty());
    }

    #[test]
    fn describes_columns_and_schema() {
        let d = dir();
        let mut c = client(&d);
        let cols = c.columns("people").unwrap();
        assert_eq!(cols[0].name, "id");
        assert_eq!(cols[0].type_name, "bigint");
        assert!(c.schema(Some("people")).unwrap()[0].starts_with("CREATE TABLE \"people\""));
        assert!(c.columns("nope").is_err());
    }

    #[test]
    fn bad_paths_fail_to_open() {
        assert!(open(&ConnectOptions::file(["/no/such/file.csv"])).is_err());
        let empty = tempfile::tempdir().unwrap();
        assert!(open(&ConnectOptions::file([empty.path().to_str().unwrap()])).is_err());
        assert!(FileClient::open(&FileOptions::default()).is_err());
    }

    #[test]
    fn export_reads_every_table() {
        let d = dir();
        let mut c = client(&d);
        let plan = c.exporter().export_plan(None).unwrap();
        assert_eq!(plan.tables.len(), 2);
        assert_eq!(plan.tables[0].columns, ["id", "name", "age"]);
    }
}
