//! `\export`: writes the database, or one table, in the formats `\import` reads.
//!
//! An SQL dump holds everything. CSV, JSON and Parquet files hold one table each:
//! `dir/*.csv` writes one file per table into `dir`.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

use crate::client::{Client, ExportPlan, ExportTable, ResultSet, StatementResult, Value};
use crate::import::data::{BATCH_BYTES, BATCH_ROWS, Cell, ColumnType, literal, quote_ident};
use crate::import::{self, Cancel, FileFormat, ImportError as Error, Progress};
use crate::server::Server;

mod parquet;
mod text;

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

fn write_error(path: &Path, e: std::io::Error) -> Error {
    invalid(format!("cannot write {}: {e}", path.display()))
}

/// Exports to `path`, whose extension selects the format. Returns what was done,
/// for the user. Existing files are never overwritten.
pub fn run(
    client: &mut dyn Client,
    path: &Path,
    table: Option<&str>,
    cancel: &Cancel,
    progress: &mut dyn Progress,
) -> Result<String, Error> {
    let Some(format) = FileFormat::of(path) else {
        return Err(invalid(format!(
            "unsupported file: {} (supported: .{})",
            path.display(),
            import::EXTENSIONS.join(", .")
        )));
    };
    let each = path.file_stem().is_some_and(|s| s == "*");
    if each && (format == FileFormat::Sql || table.is_some()) {
        return Err(invalid(
            "`*` writes every table to its own CSV, JSON or Parquet file",
        ));
    }
    // Everything below reads one snapshot, and cannot write to the database.
    client.begin_read_only()?;
    let result = write(client, path, format, table, each, cancel, progress);
    client.end_read_only();
    result
}

fn write(
    client: &mut dyn Client,
    path: &Path,
    format: FileFormat,
    table: Option<&str>,
    each: bool,
    cancel: &Cancel,
    progress: &mut dyn Progress,
) -> Result<String, Error> {
    // A data file without a table named is named after its table, as on import.
    let table = match table {
        Some(t) => Some(t.to_string()),
        None if each || format == FileFormat::Sql => None,
        None => Some(import::table_name(path)),
    };
    let table = match table {
        Some(t) => Some(find_table(client, t)?),
        None => None,
    };
    if !each {
        refuse_existing(path)?;
    }
    let plan = client.export_plan(table.as_deref())?;
    match format {
        FileFormat::Sql => dump(client, &plan, path, cancel, progress),
        _ if each => every_table(client, &plan, path, format, cancel, progress),
        _ => {
            let [only] = plan.tables.as_slice() else {
                return Err(invalid("name the table to export"));
            };
            let n = data_file(client, only, path, format)?;
            Ok(format!(
                "Exported {} from table {} to {}.",
                count(n, "row"),
                only.name,
                path.display()
            ))
        }
    }
}

fn count(n: usize, what: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} {what}{s}")
}

/// The table `name` refers to. Only PostgreSQL tells names apart by case.
fn find_table(client: &mut dyn Client, name: String) -> Result<String, Error> {
    if client.server() == Server::PostgreSql {
        return Ok(name);
    }
    let tables = client.tables(None)?;
    if tables.contains(&name) {
        return Ok(name);
    }
    let other = tables.into_iter().find(|t| t.eq_ignore_ascii_case(&name));
    Ok(other.unwrap_or(name))
}

fn refuse_existing(path: &Path) -> Result<(), Error> {
    if path.symlink_metadata().is_ok() {
        return Err(invalid(format!("{} already exists", path.display())));
    }
    Ok(())
}

/// Writes `path` through a temporary file next to it, so a failed export leaves
/// nothing behind. The file is readable by its owner only.
fn create(
    path: &Path,
    write: impl FnOnce(&mut dyn Write) -> Result<(), Error>,
) -> Result<(), Error> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let file = NamedTempFile::new_in(dir).map_err(|e| write_error(path, e))?;
    let mut out = BufWriter::new(file);
    write(&mut out)?;
    let file = out
        .into_inner()
        .map_err(|e| write_error(path, e.into_error()))?;
    file.persist_noclobber(path)
        .map_err(|e| write_error(path, e.error))?;
    Ok(())
}

/// Every row of the columns `table` can be given back.
fn rows(client: &mut dyn Client, table: &ExportTable) -> Result<ResultSet, Error> {
    let server = client.server();
    let columns: Vec<String> = table
        .columns
        .iter()
        .map(|c| quote_ident(server, c))
        .collect();
    let sql = format!(
        "SELECT {} FROM {}",
        columns.join(", "),
        quote_ident(server, &table.name)
    );
    match client.execute(&sql)?.pop() {
        Some(StatementResult::Rows(rs)) => Ok(rs),
        _ => Err(invalid(format!("cannot read table {}", table.name))),
    }
}

/// Whether column `i` of `rs` is declared boolean.
fn is_boolean(rs: &ResultSet, i: usize) -> bool {
    rs.meta.get(i).is_some_and(|m| m.boolean)
}

/// The value of a boolean column as a boolean: `0`/`1`, or PostgreSQL's `f`/`t`.
fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Integer(0) => Some(false),
        Value::Integer(1) => Some(true),
        Value::Text(t) if t == "f" => Some(false),
        Value::Text(t) if t == "t" => Some(true),
        _ => None,
    }
}

/// The SQL literal that gives `value` back.
fn sql_literal(server: Server, value: &Value, boolean: bool) -> Result<String, Error> {
    let cell = match value {
        Value::Null => Cell::Null,
        v if boolean && as_bool(v).is_some() => Cell::Bool(as_bool(v) == Some(true)),
        Value::Integer(i) => Cell::Number(i.to_string()),
        Value::Real(r) if r.is_finite() => Cell::Number(format!("{r:?}")),
        // SQLite reads an overflowing literal as infinity.
        Value::Real(r) if server == Server::Sqlite => {
            Cell::Number(if *r > 0.0 { "9e999" } else { "-9e999" }.into())
        }
        Value::Real(r) if r.is_nan() => Cell::Text("NaN".into()),
        Value::Real(r) => Cell::Text(if *r > 0.0 { "Infinity" } else { "-Infinity" }.into()),
        Value::Numeric(n) => Cell::Number(n.clone()),
        Value::Text(t) if t.contains('\0') => {
            return Err(invalid("text with NUL characters cannot be written as SQL"));
        }
        Value::Text(t) => Cell::Text(t.clone()),
        Value::Blob(b) => Cell::Bytes(b.clone()),
    };
    // Any type but `Text` leaves numbers unquoted.
    Ok(literal(server, ColumnType::Integer, &cell))
}

fn insert_statements(
    server: Server,
    table: &ExportTable,
    rs: &ResultSet,
    path: &Path,
    out: &mut dyn Write,
) -> Result<(), Error> {
    let columns: Vec<String> = table
        .columns
        .iter()
        .map(|c| quote_ident(server, c))
        .collect();
    let overriding = if table.overriding {
        " OVERRIDING SYSTEM VALUE"
    } else {
        ""
    };
    let head = format!(
        "INSERT INTO {} ({}){overriding} VALUES\n",
        quote_ident(server, &table.name),
        columns.join(", ")
    );
    let mut sql = head.clone();
    let mut pending = 0;
    for (i, row) in rs.rows.iter().enumerate() {
        let values = row
            .iter()
            .enumerate()
            .map(|(c, v)| sql_literal(server, v, is_boolean(rs, c)))
            .collect::<Result<Vec<_>, _>>()?;
        if pending > 0 {
            sql.push_str(",\n");
        }
        sql.push_str(&format!("({})", values.join(", ")));
        pending += 1;
        if pending == BATCH_ROWS || sql.len() >= BATCH_BYTES || i + 1 == rs.rows.len() {
            writeln!(out, "{sql};").map_err(|e| write_error(path, e))?;
            sql.clone_from(&head);
            pending = 0;
        }
    }
    Ok(())
}

fn skipped(plan: &ExportPlan) -> String {
    if plan.skipped.is_empty() {
        String::new()
    } else {
        format!("\nNot exported: {}.", plan.skipped.join(", "))
    }
}

fn dump(
    client: &mut dyn Client,
    plan: &ExportPlan,
    path: &Path,
    cancel: &Cancel,
    progress: &mut dyn Progress,
) -> Result<String, Error> {
    let server = client.server();
    let total = plan.tables.len();
    let mut n = 0;
    create(path, |out| {
        let io = |e| write_error(path, e);
        for stmt in &plan.before {
            writeln!(out, "{stmt};").map_err(io)?;
        }
        // Every table exists before the first row goes in.
        for table in &plan.tables {
            writeln!(out, "{};", table.create).map_err(io)?;
        }
        for (i, table) in plan.tables.iter().enumerate() {
            cancel.check()?;
            progress.advance(i, total, "tables");
            let rs = rows(client, table)?;
            n += rs.rows.len();
            insert_statements(server, table, &rs, path, out)?;
        }
        for stmt in &plan.after {
            writeln!(out, "{stmt};").map_err(io)?;
        }
        Ok(())
    })?;
    Ok(format!(
        "Exported {} and {} to {}.{}",
        count(total, "table"),
        count(n, "row"),
        path.display(),
        skipped(plan)
    ))
}

/// Writes one table to a CSV, JSON or Parquet file. Returns its row count.
fn data_file(
    client: &mut dyn Client,
    table: &ExportTable,
    path: &Path,
    format: FileFormat,
) -> Result<usize, Error> {
    let rs = rows(client, table)?;
    let fail = |e: String| invalid(format!("table {}: {e}", table.name));
    create(path, |out| {
        match format {
            FileFormat::Csv => text::csv(&rs, out),
            FileFormat::Json => text::json(&rs, out),
            FileFormat::Parquet => parquet::write(&rs, out),
            FileFormat::Sql => Err("an SQL dump is not a table".into()),
        }
        .map_err(fail)
    })?;
    Ok(rs.rows.len())
}

/// `dir/*.ext`: one file per table into `dir`, which is created when missing.
fn every_table(
    client: &mut dyn Client,
    plan: &ExportPlan,
    path: &Path,
    format: FileFormat,
    cancel: &Cancel,
    progress: &mut dyn Progress,
) -> Result<String, Error> {
    let dir = path.parent().unwrap_or(Path::new(""));
    let extension = path.extension().unwrap_or_default();
    let mut files: Vec<PathBuf> = Vec::new();
    for table in &plan.tables {
        if table.name.contains(['/', '\\']) {
            return Err(invalid(format!(
                "table {} cannot be used as a file name",
                table.name
            )));
        }
        let mut file = dir.join(&table.name).into_os_string();
        file.push(".");
        file.push(extension);
        let file = PathBuf::from(file);
        refuse_existing(&file)?;
        files.push(file);
    }
    if !dir.as_os_str().is_empty() {
        std::fs::create_dir_all(dir).map_err(|e| write_error(dir, e))?;
    }
    let total = plan.tables.len();
    let mut n = 0;
    for (i, (table, file)) in plan.tables.iter().zip(&files).enumerate() {
        cancel.check()?;
        progress.advance(i, total, "tables");
        n += data_file(client, table, file, format)?;
    }
    let into = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    Ok(format!(
        "Exported {} and {} into {}.",
        count(total, "table"),
        count(n, "row"),
        into.display()
    ))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::client::sqlite::SqliteClient;
    use crate::render::Format;
    use crate::tui::session::Output;
    use crate::tui::session::Session;

    const SETUP: &str = "\
        create table parent(id integer primary key, name text, ok boolean, score real);
        create table child(id integer primary key autoincrement,
            parent_id integer references parent(id), data blob,
            twice integer generated always as (id * 2));
        create index child_parent on child(parent_id);
        create view names as select name from parent;
        create view shouted as select upper(name) as name from names;
        create trigger t after delete on parent begin delete from child; end;
        insert into parent values (1, 'a,\"b\"' || char(10) || '\\x;', 1, 2.5),
            (2, '', 0, null), (3, null, null, 9e999);
        insert into child(parent_id, data) values (1, x'00ff'), (2, null);";

    const PARENT: &str = "select id, name, quote(name), ok, score from parent order by id;";

    fn session(sql: &str) -> Session {
        let client = Box::new(SqliteClient::open_memory());
        let mut s = Session::new(client, Format::Tsv, false);
        if !sql.is_empty() {
            run(&mut s, sql);
        }
        s
    }

    fn run(s: &mut Session, input: &str) -> String {
        s.handle(input)
            .into_iter()
            .map(|o| match o {
                Output::Text(t) => t,
                Output::Error(e) => panic!("{input}: {e}"),
                _ => String::new(),
            })
            .collect()
    }

    fn fails(s: &mut Session, input: &str) -> String {
        match s.handle(input).pop() {
            Some(Output::Error(e)) => e,
            other => panic!("{input}: {other:?}"),
        }
    }

    #[test]
    fn sql_dump_recreates_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("all.sql");
        let mut from = session(SETUP);
        let done = run(&mut from, &format!("\\export @{}", file.display()));
        assert!(done.starts_with("Exported 2 tables and 5 rows"), "{done}");

        let mut to = session("");
        run(&mut to, &format!("\\import @{}", file.display()));
        for query in [
            PARENT,
            "select id, parent_id, quote(data), twice from child;",
            "select * from shouted order by 1;",
            "select type, name, sql from sqlite_master order by name;",
        ] {
            assert_eq!(run(&mut to, query), run(&mut from, query), "{query}");
        }
    }

    #[test]
    fn dump_loads_with_foreign_keys_on_and_leaves_the_setting() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("all.sql");
        // The child is created, and filled, before the table it points to.
        let mut from = session(
            "create table child(id integer primary key, p integer references parent(id));
             create table parent(id integer primary key);
             insert into parent values (1);
             insert into child values (1, 1);",
        );
        run(&mut from, &format!("\\export @{}", file.display()));

        let mut to = session("pragma foreign_keys = on;");
        run(&mut to, &format!("\\import @{}", file.display()));
        let query = "select * from child;";
        assert_eq!(run(&mut to, query), run(&mut from, query));
        assert!(run(&mut to, "pragma foreign_keys;").contains('1'));
        // Still enforced afterwards.
        assert!(fails(&mut to, "insert into child values (2, 99);").contains("FOREIGN KEY"));
    }

    #[test]
    fn dump_with_a_dangling_reference_loads_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("all.sql");
        let mut from = session(
            "pragma foreign_keys = off;
             create table parent(id integer primary key);
             create table child(id integer primary key, p integer references parent(id));
             insert into child values (1, 99);",
        );
        run(&mut from, &format!("\\export @{}", file.display()));

        let mut to = session("");
        let e = fails(&mut to, &format!("\\import @{}", file.display()));
        assert!(e.contains("FOREIGN KEY"), "{e}");
        assert_eq!(
            run(&mut to, "select count(*) as n from sqlite_master;"),
            "n\n0\n"
        );
        // No transaction is left open.
        run(&mut to, "begin;");
        run(&mut to, "rollback;");
    }

    #[test]
    fn export_refuses_an_open_transaction_and_ends_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("all.sql");
        let mut s = session("create table t(a integer);");
        run(&mut s, "begin; insert into t values (1);");
        let e = fails(&mut s, &format!("\\export @{}", file.display()));
        assert!(e.contains("transaction is open"), "{e}");
        assert!(!file.exists());
        // The user's transaction is still theirs to end.
        run(&mut s, "rollback;");
        assert_eq!(run(&mut s, "select count(*) as n from t;"), "n\n0\n");

        // A failed export, and a good one, leave the session as they found it.
        fails(
            &mut s,
            &format!("\\export @{}/nope/t.csv", dir.path().display()),
        );
        run(&mut s, &format!("\\export @{}", file.display()));
        run(&mut s, "begin; insert into t values (2); commit;");
        assert_eq!(run(&mut s, "select count(*) as n from t;"), "n\n1\n");
    }

    #[test]
    fn data_files_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut from = session(SETUP);
        run(&mut from, "delete from parent where id = 3;");
        let schema =
            "create table parent(id integer primary key, name text, ok boolean, score real);";
        for ext in ["csv", "json", "parquet"] {
            let file = dir.path().join(format!("parent.{ext}"));
            run(&mut from, &format!("\\export @{}", file.display()));
            let mut to = session(schema);
            run(&mut to, &format!("\\import @{}", file.display()));
            assert_eq!(run(&mut to, PARENT), run(&mut from, PARENT), "{ext}");
        }
    }

    #[test]
    fn star_writes_a_file_per_table() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let mut s = session(SETUP);
        run(&mut s, &format!("\\export @{}/*.parquet", out.display()));
        let mut to = session("");
        for table in ["parent", "child"] {
            let file = out.join(format!("{table}.parquet"));
            run(&mut to, &format!("\\import @{}", file.display()));
        }
        let query = "select quote(data) from child order by id;";
        assert_eq!(run(&mut to, query), run(&mut s, query));
    }

    #[test]
    fn refuses_what_it_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        let mut s = session(
            "create table t(a); create table b(x blob); insert into b values (x'01');\
             insert into t values (null);",
        );
        std::fs::write(dir.path().join("t.sql"), "keep").unwrap();
        for (input, part) in [
            (format!("\\export @{d}/t.sql"), "already exists"),
            (format!("\\export @{d}/t.csv"), "NULL in a single column"),
            (format!("\\export @{d}/b.json"), "binary"),
            (format!("\\export @{d}/nope.csv"), "no such table"),
            (format!("\\export @{d}/x.txt"), "unsupported file"),
            (format!("\\export @{d}/*.sql"), "its own"),
        ] {
            let e = fails(&mut s, &input);
            assert!(e.contains(part), "{input}: {e}");
        }
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1);
        assert_eq!(
            std::fs::read_to_string(Path::new(dir.path()).join("t.sql")).unwrap(),
            "keep"
        );
    }
}
