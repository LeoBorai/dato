//! The engine's entry point: a set of files, each queried as a table.
//!
//! An [`Engine`] opens files (or directories of them), names a table after
//! each, and runs SQL statements over them. It knows nothing about terminals,
//! sessions or output formats.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::catalog::{Catalog, MemTable};
use crate::plan::{Binder, optimize};
use crate::source::default_registry;
use crate::sql::{self, Statement};
use crate::types::{DataType, FileError, Row, SchemaRef};

/// File extensions the engine can open.
pub const EXTENSIONS: &[&str] = &["csv", "json", "jsonc", "bson", "xml", "parquet"];

/// A file the engine reads, and the table it is queried as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub table: String,
    pub path: PathBuf,
}

/// What a statement produced.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// A query's rows, with their schema.
    Rows { schema: SchemaRef, rows: Vec<Row> },
    /// `CREATE TABLE ... AS` registered an in-memory table of `rows` rows.
    Created { table: String, rows: u64 },
    /// `EXPLAIN`: the logical plan, as text.
    Plan(String),
}

/// Cancels the query an [`Engine`] is running. Cheap to clone, usable from any
/// thread.
#[derive(Debug, Clone, Default)]
pub struct Interrupter(Arc<AtomicBool>);

impl Interrupter {
    pub fn interrupt(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn take(&self) -> bool {
        self.0.swap(false, Ordering::SeqCst)
    }

    fn clear(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub struct Engine {
    catalog: Catalog,
    /// Table names in the order they were registered.
    names: Vec<String>,
    /// The files, in the order they were added.
    loaded: Vec<Source>,
    interrupter: Interrupter,
}

/// Whether `path` has an extension the engine can open.
#[must_use]
pub fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// The formats of `paths`, upper-case and sorted: the extension of each file,
/// and of the supported files inside each directory.
#[must_use]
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

/// How a column type is named to the user.
#[must_use]
pub fn type_name(t: DataType) -> &'static str {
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
fn expand(path: &str) -> Result<Vec<PathBuf>, FileError> {
    let p = Path::new(path);
    let open = |e: std::io::Error| FileError::Open(format!("{path}: {e}"));
    let meta = std::fs::metadata(p).map_err(open)?;
    if !meta.is_dir() {
        return Ok(vec![p.to_path_buf()]);
    }
    let entries = std::fs::read_dir(p).map_err(open)?;
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|f| f.is_file() && is_supported(f))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(FileError::Open(format!(
            "{path}: no {} files",
            EXTENSIONS.join(", ")
        )));
    }
    Ok(files)
}

impl Engine {
    /// Opens `paths`: files, or directories whose supported files are all
    /// opened (not their subdirectories).
    ///
    /// # Errors
    ///
    /// Returns an error if `paths` is empty, or one cannot be read or parsed.
    pub fn open(paths: &[String]) -> Result<Self, FileError> {
        if paths.is_empty() {
            return Err(FileError::Open("no files to open".into()));
        }
        let mut engine = Self {
            catalog: Catalog::new(default_registry()),
            names: Vec::new(),
            loaded: Vec::new(),
            interrupter: Interrupter::default(),
        };
        for path in paths {
            engine.load(path)?;
        }
        Ok(engine)
    }

    /// Registers `path`, or the files in it, as tables. Nothing is registered
    /// when one of them cannot be opened.
    ///
    /// # Errors
    ///
    /// Returns an error if a file is already loaded, or cannot be read or parsed.
    pub fn load(&mut self, path: &str) -> Result<Vec<Source>, FileError> {
        let mut providers = Vec::new();
        for file in expand(path)? {
            if let Some(s) = self.loaded.iter().find(|s| s.path == file) {
                return Err(FileError::Open(format!(
                    "{} is already loaded as {}",
                    file.display(),
                    s.table
                )));
            }
            let provider = self
                .catalog
                .open(&file)
                .map_err(|e| FileError::Open(format!("{}: {e}", file.display())))?;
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

    /// The files, in the order they were added.
    #[must_use]
    pub fn sources(&self) -> &[Source] {
        &self.loaded
    }

    /// Table names that start with `prefix` (ignoring case), sorted. In-memory
    /// tables made by `CREATE TABLE ... AS` are included.
    #[must_use]
    pub fn tables(&self, prefix: &str) -> Vec<String> {
        let prefix = prefix.to_ascii_lowercase();
        let mut names: Vec<String> = self
            .names
            .iter()
            .filter(|n| n.to_ascii_lowercase().starts_with(&prefix))
            .cloned()
            .collect();
        names.sort();
        names
    }

    /// The table called `name` (ignoring case), as it is spelled.
    #[must_use]
    pub fn table_name(&self, name: &str) -> Option<String> {
        self.names
            .iter()
            .find(|n| n.eq_ignore_ascii_case(name))
            .cloned()
    }

    #[must_use]
    pub fn schema(&self, table: &str) -> Option<SchemaRef> {
        self.catalog.table(table).map(|t| t.provider.schema())
    }

    /// The file behind a table; `None` for in-memory tables.
    #[must_use]
    pub fn path(&self, table: &str) -> Option<PathBuf> {
        self.catalog
            .table(table)
            .filter(|t| !t.in_memory)
            .map(|t| t.path.clone())
    }

    /// A handle that cancels the running statement.
    #[must_use]
    pub fn interrupter(&self) -> Interrupter {
        self.interrupter.clone()
    }

    /// Forgets an interrupt that arrived while nothing was running.
    pub fn clear_interrupt(&self) {
        self.interrupter.clear();
    }

    /// Runs one SQL statement: a query, `EXPLAIN`, or `CREATE TABLE ... AS`.
    ///
    /// # Errors
    ///
    /// Returns an error if the statement does not parse, bind or run, or
    /// [`FileError::Interrupted`] when cancelled.
    pub fn run(&mut self, statement: &str) -> Result<Outcome, FileError> {
        let statement = sql::parse(statement)?;
        let (plan, explain) = Binder::new(&self.catalog).bind(&statement)?;
        let plan = optimize(plan);
        if explain {
            return Ok(Outcome::Plan(plan.to_string()));
        }
        let schema = plan.schema();
        let mut op = crate::exec::build(&plan)?;
        let mut rows = Vec::new();
        loop {
            if self.interrupter.take() {
                return Err(FileError::Interrupted);
            }
            match op.next_batch()? {
                Some(batch) => rows.extend(batch.rows),
                None => break,
            }
        }
        if let Statement::CreateTableAs { name, .. } = &statement {
            let count = rows.len() as u64;
            self.catalog
                .register_memory_table(name, Arc::new(MemTable::new(schema, rows)));
            if !self.names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                self.names.push(name.clone());
            }
            return Ok(Outcome::Created {
                table: name.clone(),
                rows: count,
            });
        }
        Ok(Outcome::Rows { schema, rows })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn open(d: &tempfile::TempDir) -> Engine {
        Engine::open(&[d.path().to_str().unwrap().to_string()]).unwrap()
    }

    fn count(e: &mut Engine, sql: &str) -> usize {
        match e.run(sql).unwrap() {
            Outcome::Rows { rows, .. } => rows.len(),
            other => panic!("not rows: {other:?}"),
        }
    }

    #[test]
    fn directory_opens_supported_files_as_tables() {
        let d = dir();
        let e = open(&d);
        assert_eq!(e.tables(""), ["people", "pets"]);
        assert_eq!(e.tables("PEO"), ["people"]);
        assert_eq!(e.table_name("PEOPLE").as_deref(), Some("people"));
        assert_eq!(e.sources().len(), 2);
        assert!(e.path("people").unwrap().ends_with("people.csv"));
    }

    #[test]
    fn queries_join_files_of_different_formats() {
        let d = dir();
        let mut e = open(&d);
        assert_eq!(count(&mut e, "select name from people where age > 28"), 2);
        let sql = "select p.name, t.pet from people p join pets t on t.owner = p.id";
        assert_eq!(count(&mut e, sql), 2);
    }

    #[test]
    fn create_table_as_and_explain() {
        let d = dir();
        let mut e = open(&d);
        let made = e
            .run("create table old as select * from people where age > 28")
            .unwrap();
        assert!(matches!(made, Outcome::Created { rows: 2, .. }));
        assert_eq!(e.tables(""), ["old", "people", "pets"]);
        assert_eq!(e.path("old"), None);
        assert_eq!(count(&mut e, "select * from old"), 2);
        let Outcome::Plan(plan) = e.run("explain select * from people").unwrap() else {
            panic!("not a plan");
        };
        assert!(!plan.is_empty());
    }

    #[test]
    fn load_adds_tables_and_refuses_repeats() {
        let d = dir();
        let mut e = Engine::open(&[d.path().join("people.csv").to_str().unwrap().into()]).unwrap();
        let pets = d.path().join("pets.json");
        let added = e.load(pets.to_str().unwrap()).unwrap();
        assert_eq!(added[0].table, "pets");
        assert!(
            e.load(pets.to_str().unwrap())
                .unwrap_err()
                .to_string()
                .contains("already loaded")
        );
    }

    #[test]
    fn names_are_made_unique_and_safe() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("my data.csv"), "a\n1\n").unwrap();
        std::fs::write(d.path().join("my_data.json"), r#"[{"a": 1}]"#).unwrap();
        std::fs::write(d.path().join("2020.csv"), "a\n1\n").unwrap();
        assert_eq!(open(&d).tables(""), ["_2020", "my_data", "my_data_2"]);
    }

    #[test]
    fn bad_paths_fail_to_open() {
        assert!(Engine::open(&["/no/such/file.csv".into()]).is_err());
        let empty = tempfile::tempdir().unwrap();
        assert!(Engine::open(&[empty.path().to_str().unwrap().into()]).is_err());
        assert!(Engine::open(&[]).is_err());
    }

    #[test]
    fn interrupt_stops_a_statement() {
        let d = dir();
        let mut e = open(&d);
        e.interrupter().interrupt();
        assert!(matches!(
            e.run("select * from people"),
            Err(FileError::Interrupted)
        ));
        // Only that one statement.
        assert_eq!(count(&mut e, "select * from people"), 3);
    }

    #[test]
    fn formats_of_files_and_directories() {
        let d = dir();
        assert_eq!(
            formats(&[d.path().to_str().unwrap().to_string()]),
            ["CSV", "JSON"]
        );
        assert_eq!(
            formats(&["x/a.jsonc".into(), "b.bson".into()]),
            ["BSON", "JSON"]
        );
    }
}
