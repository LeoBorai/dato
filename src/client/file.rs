//! File client: SQL over static JSON, BSON, CSV and Parquet files.
//!
//! Opening files is like opening a database: every file becomes a table named
//! after its file name, and queries run in the engine under [`crate::file`].
//! The files are only read. `CREATE TABLE ... AS` keeps its result in memory
//! for the rest of the session.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dialect::file::RULES;
use crate::file::catalog::{Catalog, MemTable};
use crate::file::plan::{Binder, optimize};
use crate::file::source::default_registry;
use crate::file::sql::{self, Statement};
use crate::file::types::{DataType, FileError, Row, SchemaRef, Value as Cell};
use crate::server::Server;
use crate::sql::split_statements_with;

use super::{
    Client, ClientError, ColumnInfo, ColumnMeta, Constraints, Export, ExportPlan, ExportTable,
    Interrupt, ResultSet, Source, StatementResult, Value,
};

/// File extensions the engine can open.
pub const EXTENSIONS: &[&str] = &["csv", "json", "jsonc", "bson", "parquet"];

/// What to open: files, or directories holding them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileOptions {
    /// A file, or a directory whose files with a supported extension are all
    /// opened (not its subdirectories).
    pub paths: Vec<String>,
}

pub struct FileClient {
    catalog: Catalog,
    /// Table names in the order they were registered.
    names: Vec<String>,
    /// The files, in the order they were added.
    loaded: Vec<Source>,
    cancel: Arc<Cancel>,
}

/// Set from another thread; the engine looks at it between batches.
#[derive(Default)]
struct Cancel(AtomicBool);

impl Interrupt for Cancel {
    fn interrupt(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The formats of `paths`, upper-case and sorted: the extension of each file,
/// and of the supported files inside each directory.
pub fn formats(paths: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |p: &Path| {
        if is_supported(p)
            && let Some(e) = p.extension().and_then(|e| e.to_str())
        {
            // `jsonc` is JSON with comments.
            let e = e.to_ascii_uppercase();
            let e = if e == "JSONC" { "JSON".into() } else { e };
            if !out.contains(&e) {
                out.push(e);
            }
        }
    };
    for path in paths {
        let p = Path::new(path);
        match std::fs::read_dir(p) {
            Ok(entries) => entries.filter_map(Result::ok).for_each(|e| add(&e.path())),
            Err(_) => add(p),
        }
    }
    out.sort();
    out
}

pub fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// The table name for a file: its name without extension, with characters
/// that would need quoting replaced by `_`.
fn table_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map_or_else(|| "data".into(), |s| s.to_string_lossy().into_owned());
    let mut name: String = stem
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        name.insert(0, '_');
    }
    name
}

/// The files `path` stands for: itself, or the supported files of a directory.
fn expand(path: &str) -> Result<Vec<PathBuf>, ClientError> {
    let p = Path::new(path);
    let meta = std::fs::metadata(p).map_err(|e| ClientError::Open(format!("{path}: {e}")))?;
    if !meta.is_dir() {
        return Ok(vec![p.to_path_buf()]);
    }
    let entries = std::fs::read_dir(p).map_err(|e| ClientError::Open(format!("{path}: {e}")))?;
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|f| f.is_file() && is_supported(f))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(ClientError::Open(format!(
            "{path}: no {} files",
            EXTENSIONS.join(", ")
        )));
    }
    Ok(files)
}

fn sql_error(err: &FileError, partial: Vec<StatementResult>) -> ClientError {
    ClientError::Sql {
        message: err.to_string(),
        partial,
    }
}

fn data_type_name(t: DataType) -> &'static str {
    match t {
        DataType::Null => "null",
        DataType::Boolean => "boolean",
        DataType::Int64 => "bigint",
        DataType::Float64 => "double",
        DataType::Utf8 => "text",
        DataType::Date => "date",
        DataType::Timestamp => "timestamp",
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
            type_name: Some(data_type_name(f.data_type).into()),
            boolean: f.data_type == DataType::Boolean,
            ..Default::default()
        })
        .collect()
}

impl FileClient {
    pub fn open(opts: &FileOptions) -> Result<Self, ClientError> {
        if opts.paths.is_empty() {
            return Err(ClientError::Open("no files to open".into()));
        }
        let mut client = Self {
            catalog: Catalog::new(default_registry()),
            names: Vec::new(),
            loaded: Vec::new(),
            cancel: Arc::new(Cancel::default()),
        };
        for path in &opts.paths {
            client.add(path)?;
        }
        Ok(client)
    }

    /// Registers `path`, or the files in it, as tables. Nothing is registered
    /// when one of them cannot be opened.
    fn add(&mut self, path: &str) -> Result<Vec<Source>, ClientError> {
        let mut providers = Vec::new();
        for file in expand(path)? {
            if let Some(s) = self.loaded.iter().find(|s| s.path == file) {
                return Err(ClientError::Open(format!(
                    "{} is already loaded as {}",
                    file.display(),
                    s.table
                )));
            }
            let provider = self
                .catalog
                .open(&file)
                .map_err(|e| ClientError::Open(format!("{}: {e}", file.display())))?;
            providers.push((file, provider));
        }
        let mut added = Vec::new();
        for (file, provider) in providers {
            let base = table_name(&file);
            let mut name = base.clone();
            let mut n = 1;
            while self.catalog.table(&name).is_some() {
                n += 1;
                name = format!("{base}_{n}");
            }
            self.catalog.register_table(&name, file.clone(), provider);
            self.names.push(name.clone());
            let source = Source {
                table: name,
                path: file,
            };
            self.loaded.push(source.clone());
            added.push(source);
        }
        Ok(added)
    }

    /// Runs `plan` to completion, stopping early when interrupted.
    fn collect(
        &self,
        plan: &crate::file::plan::LogicalPlan,
        partial: &[StatementResult],
    ) -> Result<Vec<Row>, ClientError> {
        let mut op = crate::file::exec::build(plan).map_err(|e| sql_error(&e, partial.to_vec()))?;
        let mut rows = Vec::new();
        loop {
            if self.cancel.0.swap(false, Ordering::SeqCst) {
                return Err(ClientError::Interrupted {
                    partial: partial.to_vec(),
                });
            }
            match op.next_batch() {
                Ok(Some(batch)) => rows.extend(batch.rows),
                Ok(None) => return Ok(rows),
                Err(e) => return Err(sql_error(&e, partial.to_vec())),
            }
        }
    }

    fn run_one(
        &mut self,
        stmt: &str,
        partial: &[StatementResult],
    ) -> Result<StatementResult, ClientError> {
        let fail = |e: FileError| sql_error(&e, partial.to_vec());
        let statement = sql::parse(stmt).map_err(fail)?;
        let (plan, explain) = Binder::new(&self.catalog).bind(&statement).map_err(fail)?;
        let plan = optimize(plan);
        if explain {
            let mut rs = ResultSet::new(&["plan"]);
            rs.rows = plan
                .to_string()
                .lines()
                .map(|l| vec![Value::Text(l.to_string())])
                .collect();
            return Ok(StatementResult::Rows(rs));
        }
        let schema = plan.schema();
        let rows = self.collect(&plan, partial)?;
        if let Statement::CreateTableAs { name, .. } = &statement {
            let count = rows.len() as u64;
            self.catalog
                .register_memory_table(name, Arc::new(MemTable::new(schema, rows)));
            if !self.names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                self.names.push(name.clone());
            }
            return Ok(StatementResult::Affected(count));
        }
        Ok(StatementResult::Rows(ResultSet {
            columns: schema.fields.iter().map(|f| f.name.clone()).collect(),
            rows: rows
                .iter()
                .map(|r| r.0.iter().map(value_of).collect())
                .collect(),
            meta: meta_of(&schema),
        }))
    }

    fn schema_of(&self, table: &str) -> Result<SchemaRef, ClientError> {
        self.catalog
            .table(table)
            .map(|t| t.provider.schema())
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
                    data_type_name(f.data_type).to_uppercase(),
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
        self.cancel.0.store(false, Ordering::SeqCst);
        let mut results = Vec::new();
        for stmt in split_statements_with(sql, &RULES) {
            let r = self.run_one(stmt, &results)?;
            results.push(r);
        }
        Ok(results)
    }

    fn tables(&mut self, prefix: Option<&str>) -> Result<Vec<String>, ClientError> {
        let prefix = prefix.unwrap_or("").to_ascii_lowercase();
        let mut names: Vec<String> = self
            .names
            .iter()
            .filter(|n| n.to_ascii_lowercase().starts_with(&prefix))
            .cloned()
            .collect();
        names.sort();
        Ok(names)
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
                .catalog
                .table(&name)
                .map(|t| t.path.display().to_string())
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
                type_name: data_type_name(f.data_type).into(),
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
        self.cancel.clone()
    }

    fn prompt_label(&self) -> String {
        match self.loaded.as_slice() {
            [one] => one
                .path
                .file_name()
                .map_or_else(|| one.table.clone(), |f| f.to_string_lossy().into_owned()),
            many => format!("{} files", many.len()),
        }
    }

    fn load(&mut self, path: &Path) -> Result<Vec<Source>, ClientError> {
        self.add(&path.to_string_lossy())
    }

    fn sources(&self) -> Vec<Source> {
        self.loaded.clone()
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
    fn formats_of_files_and_directories() {
        let d = dir();
        let p = d.path().to_str().unwrap().to_string();
        assert_eq!(formats(&[p]), ["CSV", "JSON"]);
        assert_eq!(
            formats(&["x/a.jsonc".into(), "b.bson".into()]),
            ["BSON", "JSON"]
        );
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
    fn names_are_made_unique_and_safe() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("my data.csv"), "a\n1\n").unwrap();
        std::fs::write(d.path().join("my_data.json"), r#"[{"a": 1}]"#).unwrap();
        std::fs::write(d.path().join("2020.csv"), "a\n1\n").unwrap();
        let mut c = client(&d);
        assert_eq!(c.tables(None).unwrap(), ["_2020", "my_data", "my_data_2"]);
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
