//! Tabular data: CSV and JSON parsing, and writing rows as SQL.

use serde_json::Value as Json;

use super::{Cancel, ImportError, Progress};
use crate::client::Client;
use crate::server::Server;

/// Most rows in one `INSERT`.
pub(crate) const BATCH_ROWS: usize = 500;
/// Size at which an `INSERT` is closed and a new one started. Bounds wide rows
/// (long text, blobs) that `BATCH_ROWS` alone would not. Checked after each row
/// is added, so a statement can pass it by one row. Kept well under MySQL's
/// default `max_allowed_packet` (4 MiB or more), above which the load fails.
pub(crate) const BATCH_BYTES: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cell {
    Null,
    Bool(bool),
    /// A JSON number, digit for digit.
    Number(String),
    Text(String),
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColumnType {
    Integer,
    Real,
    Boolean,
    Text,
    // The rest come from Parquet schemas only.
    UInt64,
    Decimal {
        precision: i32,
        scale: i32,
    },
    Date,
    Time,
    /// `utc` marks an instant rather than a wall-clock reading.
    Timestamp {
        utc: bool,
    },
    Binary,
}

impl ColumnType {
    /// The type to declare on `server`.
    fn sql(self, server: Server) -> String {
        use Server::{File, MySql, PostgreSql, Sqlite};
        let name = match (self, server) {
            (ColumnType::Integer, _) => "BIGINT",
            (ColumnType::Real, _) => "DOUBLE PRECISION",
            (ColumnType::Boolean, _) => "BOOLEAN",
            (ColumnType::Text, _) => "TEXT",
            // SQLite would turn digits beyond its integers and doubles into floats.
            (ColumnType::UInt64, Sqlite) => "TEXT",
            (ColumnType::UInt64, _) => "NUMERIC(20,0)",
            (ColumnType::Decimal { precision, .. }, Sqlite) if precision > 15 => "TEXT",
            // MySQL's limits.
            (ColumnType::Decimal { precision, scale }, MySql) if precision > 65 || scale > 30 => {
                "TEXT"
            }
            (ColumnType::Decimal { precision, scale }, _) => {
                return format!("NUMERIC({precision},{scale})");
            }
            (ColumnType::Date, _) => "DATE",
            (ColumnType::Time, MySql) => "TIME(6)",
            (ColumnType::Time, _) => "TIME",
            // MySQL's `TIMESTAMP` ends in 2038.
            (ColumnType::Timestamp { .. }, MySql) => "DATETIME(6)",
            (ColumnType::Timestamp { utc: true }, PostgreSql) => "TIMESTAMPTZ",
            (ColumnType::Timestamp { .. }, _) => "TIMESTAMP",
            (ColumnType::Binary, Sqlite | File) => "BLOB",
            (ColumnType::Binary, MySql) => "LONGBLOB",
            (ColumnType::Binary, PostgreSql) => "BYTEA",
        };
        name.to_string()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Data {
    columns: Vec<String>,
    /// Type of each column when the table has to be created.
    types: Vec<ColumnType>,
    rows: Vec<Vec<Cell>>,
}

impl Data {
    pub(super) fn new(
        columns: Vec<String>,
        types: Vec<ColumnType>,
        rows: Vec<Vec<Cell>>,
    ) -> Result<Self, String> {
        if columns.is_empty() {
            return Err("the file has no columns".into());
        }
        check_columns(&columns)?;
        Ok(Self {
            columns,
            types,
            rows,
        })
    }
}

impl Data {
    /// Column names, column types and rows.
    pub(crate) fn into_parts(self) -> (Vec<String>, Vec<ColumnType>, Vec<Vec<Cell>>) {
        (self.columns, self.types, self.rows)
    }
}

/// Splits CSV (RFC 4180) into records. An empty unquoted field is `None`, so it
/// can be told apart from `""`. Blank lines are skipped.
fn csv_records(text: &str) -> Result<Vec<Vec<Option<String>>>, String> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    let mut line = 1;
    loop {
        let c = chars.next();
        match c {
            Some('"') if field.is_empty() && !quoted => {
                quoted = true;
                let opened = line;
                loop {
                    match chars.next() {
                        Some('"') if chars.peek() == Some(&'"') => {
                            chars.next();
                            field.push('"');
                        }
                        Some('"') => break,
                        Some(c) => {
                            line += usize::from(c == '\n');
                            field.push(c);
                        }
                        None => return Err(format!("line {opened}: unterminated quote")),
                    }
                }
                if !matches!(chars.peek(), None | Some(',' | '\r' | '\n')) {
                    return Err(format!("line {line}: text after a closing quote"));
                }
            }
            Some(',') => {
                let value = std::mem::take(&mut field);
                record.push((quoted || !value.is_empty()).then_some(value));
                quoted = false;
            }
            Some('\r') if chars.peek() == Some(&'\n') => {}
            Some('\n') | None => {
                if !record.is_empty() || quoted || !field.is_empty() {
                    let value = std::mem::take(&mut field);
                    record.push((quoted || !value.is_empty()).then_some(value));
                    records.push(std::mem::take(&mut record));
                    quoted = false;
                }
                line += 1;
                if c.is_none() {
                    return Ok(records);
                }
            }
            Some(c) => field.push(c),
        }
    }
}

/// The narrowest type that keeps every value as written: `007` stays text.
fn infer<'a>(values: impl Iterator<Item = &'a str>) -> ColumnType {
    let mut found = None;
    for v in values {
        let this = if v.parse::<i64>().is_ok_and(|n| n.to_string() == v) {
            ColumnType::Integer
        } else if is_real(v) {
            ColumnType::Real
        } else {
            return ColumnType::Text;
        };
        if found != Some(ColumnType::Real) {
            found = Some(this);
        }
    }
    found.unwrap_or(ColumnType::Text)
}

/// A plain decimal such as `-12.50` that a double holds without losing digits.
fn is_real(v: &str) -> bool {
    let digits = v.strip_prefix('-').unwrap_or(v);
    let Some((int, frac)) = digits.split_once('.') else {
        return false;
    };
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    all_digits(int)
        && all_digits(frac)
        && (int == "0" || !int.starts_with('0'))
        && int.len() + frac.len() <= 15
}

fn check_columns(columns: &[String]) -> Result<(), String> {
    for (i, name) in columns.iter().enumerate() {
        if name.is_empty() {
            return Err(format!("column {} has no name", i + 1));
        }
        if columns[..i].iter().any(|c| c.eq_ignore_ascii_case(name)) {
            return Err(format!("duplicate column: {name}"));
        }
    }
    Ok(())
}

/// The first record names the columns.
pub(super) fn parse_csv(text: &str) -> Result<Data, String> {
    let mut records = csv_records(text)?.into_iter();
    let Some(header) = records.next() else {
        return Err("the file is empty".into());
    };
    let columns: Vec<String> = header.into_iter().map(Option::unwrap_or_default).collect();
    check_columns(&columns)?;
    let mut rows = Vec::new();
    for (i, record) in records.enumerate() {
        if record.len() != columns.len() {
            return Err(format!(
                "record {}: {} fields, expected {}",
                i + 2,
                record.len(),
                columns.len()
            ));
        }
        rows.push(
            record
                .into_iter()
                .map(|f| f.map_or(Cell::Null, Cell::Text))
                .collect::<Vec<_>>(),
        );
    }
    let types = (0..columns.len())
        .map(|i| {
            infer(rows.iter().filter_map(|r| match &r[i] {
                Cell::Text(t) => Some(t.as_str()),
                _ => None,
            }))
        })
        .collect();
    Ok(Data {
        columns,
        types,
        rows,
    })
}

fn json_type(cell: &Cell) -> Option<ColumnType> {
    match cell {
        Cell::Null => None,
        Cell::Bool(_) => Some(ColumnType::Boolean),
        Cell::Number(n) if n.parse::<i64>().is_ok() => Some(ColumnType::Integer),
        // Digits a double cannot hold are kept as text.
        Cell::Number(n) if is_real(n) => Some(ColumnType::Real),
        Cell::Number(_) | Cell::Text(_) | Cell::Bytes(_) => Some(ColumnType::Text),
    }
}

/// An array of objects. The columns are their keys, in order of appearance;
/// a missing key is `NULL` and a nested array or object is kept as JSON text.
pub(super) fn parse_json(text: &str) -> Result<Data, String> {
    const SHAPE: &str = "expected a JSON array of objects";
    let json: Json = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    let Json::Array(items) = json else {
        return Err(SHAPE.into());
    };
    let mut columns: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in &items {
        let Json::Object(object) = item else {
            return Err(SHAPE.into());
        };
        for key in object.keys() {
            if seen.insert(key.as_str()) {
                columns.push(key.clone());
            }
        }
    }
    if columns.is_empty() {
        return Err("the file has no data".into());
    }
    check_columns(&columns)?;
    let rows: Vec<Vec<Cell>> = items
        .iter()
        .map(|item| {
            columns
                .iter()
                .map(|c| match item.get(c) {
                    None | Some(Json::Null) => Cell::Null,
                    Some(Json::Bool(b)) => Cell::Bool(*b),
                    Some(Json::Number(n)) => Cell::Number(n.to_string()),
                    Some(Json::String(s)) => Cell::Text(s.clone()),
                    Some(nested) => Cell::Text(nested.to_string()),
                })
                .collect()
        })
        .collect();
    let types = (0..columns.len())
        .map(|i| {
            let mut types = rows.iter().filter_map(|r| json_type(&r[i]));
            let Some(first) = types.next() else {
                return ColumnType::Text;
            };
            types.fold(first, |a, b| match (a, b) {
                _ if a == b => a,
                (ColumnType::Integer, ColumnType::Real)
                | (ColumnType::Real, ColumnType::Integer) => ColumnType::Real,
                _ => ColumnType::Text,
            })
        })
        .collect();
    Ok(Data {
        columns,
        types,
        rows,
    })
}

pub(crate) fn quote_ident(server: Server, name: &str) -> String {
    match server {
        Server::MySql => format!("`{}`", name.replace('`', "``")),
        Server::Sqlite | Server::PostgreSql | Server::File => {
            format!("\"{}\"", name.replace('"', "\"\""))
        }
    }
}

/// A string literal that reads the same whatever the server's backslash
/// settings are.
fn quote_text(server: Server, text: &str) -> String {
    let plain = || format!("'{}'", text.replace('\'', "''"));
    if !text.contains('\\') {
        return plain();
    }
    match server {
        Server::Sqlite | Server::File => plain(),
        Server::PostgreSql => {
            format!("E'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
        }
        Server::MySql => {
            let hex: String = text.bytes().map(|b| format!("{b:02X}")).collect();
            format!("CONVERT(X'{hex}' USING utf8mb4)")
        }
    }
}

/// `cell` as a value of a column holding `column` data. In a text column every
/// value is quoted, so one statement never mixes literal types.
pub(crate) fn literal(server: Server, column: ColumnType, cell: &Cell) -> String {
    match cell {
        Cell::Null => "NULL".into(),
        Cell::Bool(b) => {
            let word = if *b { "TRUE" } else { "FALSE" };
            if column == ColumnType::Text {
                quote_text(server, &word.to_ascii_lowercase())
            } else {
                word.into()
            }
        }
        Cell::Number(n) if column != ColumnType::Text => n.clone(),
        // CSV values are always quoted: the server converts them to the type of
        // the column they go into.
        Cell::Number(t) | Cell::Text(t) => quote_text(server, t),
        Cell::Bytes(bytes) => {
            let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
            match server {
                Server::PostgreSql => format!("decode('{hex}', 'hex')"),
                Server::Sqlite | Server::MySql | Server::File => format!("X'{hex}'"),
            }
        }
    }
}

/// The existing table `name` refers to. Only PostgreSQL tells names apart by case.
fn find_table(client: &mut dyn Client, name: &str) -> Result<Option<String>, ImportError> {
    let tables = client.tables(None)?;
    let exact = tables.iter().find(|t| *t == name);
    let found = exact.or_else(|| {
        (client.server() != Server::PostgreSql)
            .then(|| tables.iter().find(|t| t.eq_ignore_ascii_case(name)))
            .flatten()
    });
    Ok(found.cloned())
}

fn insert_rows(
    client: &mut dyn Client,
    data: &Data,
    table: &str,
    cancel: &Cancel,
    progress: &mut dyn Progress,
) -> Result<(), ImportError> {
    let total = data.rows.len();
    progress.advance(0, total, "rows");
    let server = client.server();
    let columns: Vec<String> = data
        .columns
        .iter()
        .map(|c| quote_ident(server, c))
        .collect();
    let head = format!(
        "INSERT INTO {} ({}) VALUES ",
        quote_ident(server, table),
        columns.join(", ")
    );
    let mut sql = head.clone();
    let mut pending = 0;
    for (i, row) in data.rows.iter().enumerate() {
        let values: Vec<String> = row
            .iter()
            .zip(&data.types)
            .map(|(cell, ty)| literal(server, *ty, cell))
            .collect();
        if pending > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&format!("({})", values.join(", ")));
        pending += 1;
        if pending == BATCH_ROWS || sql.len() >= BATCH_BYTES || i + 1 == data.rows.len() {
            cancel.check()?;
            client.execute(&sql)?;
            progress.advance(i + 1, total, "rows");
            sql.clone_from(&head);
            pending = 0;
        }
    }
    Ok(())
}

/// Creates `table` if missing and inserts every row, all or nothing.
pub(super) fn insert(
    client: &mut dyn Client,
    data: &Data,
    table: &str,
    cancel: &Cancel,
    progress: &mut dyn Progress,
) -> Result<String, ImportError> {
    if table.is_empty() {
        return Err(ImportError::Invalid("the table needs a name".into()));
    }
    let has_nul = data.columns.iter().any(|c| c.contains('\0'))
        || data.rows.iter().flatten().any(|c| match c {
            Cell::Text(t) => t.contains('\0'),
            _ => false,
        });
    if has_nul {
        return Err(ImportError::Invalid(
            "the file contains NUL characters".into(),
        ));
    }
    let server = client.server();
    let existing = find_table(client, table)?;
    let created = existing.is_none();
    let table = existing.as_deref().unwrap_or(table);

    client.execute("BEGIN")?;
    let mut run = || -> Result<(), ImportError> {
        if created {
            let columns: Vec<String> = data
                .columns
                .iter()
                .zip(&data.types)
                .map(|(c, t)| format!("{} {}", quote_ident(server, c), t.sql(server)))
                .collect();
            client.execute(&format!(
                "CREATE TABLE {} ({})",
                quote_ident(server, table),
                columns.join(", ")
            ))?;
        }
        let inserted = insert_rows(client, data, table, cancel, progress);
        let done = inserted.and_then(|()| {
            client.execute("COMMIT")?;
            Ok(())
        });
        if done.is_err() {
            // The first error is the one worth reporting.
            let _ = client.execute("ROLLBACK");
            // MySQL commits `CREATE TABLE` at once, so undo it by hand.
            if created && server == Server::MySql {
                let _ = client.execute(&format!("DROP TABLE {}", quote_ident(server, table)));
            }
        }
        done
    };
    if let Err(e) = run() {
        // Covers a failed `CREATE TABLE`; a no-op after the rollback above.
        let _ = client.execute("ROLLBACK");
        return Err(e);
    }

    let n = data.rows.len();
    let rows = if n == 1 { "row" } else { "rows" };
    let new = if created { "new " } else { "" };
    Ok(format!("Imported {n} {rows} into {new}table {table}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Cell {
        Cell::Text(s.into())
    }

    #[test]
    fn csv_quotes_nulls_and_line_endings() {
        let data = parse_csv("a,b,c\r\n\"x, \"\"y\"\"\",,\"\"\r\n\r\n\"two\nlines\",2,z").unwrap();
        assert_eq!(data.columns, ["a", "b", "c"]);
        assert_eq!(
            data.rows,
            [
                vec![text("x, \"y\""), Cell::Null, text("")],
                vec![text("two\nlines"), text("2"), text("z")],
            ]
        );
    }

    #[test]
    fn csv_errors() {
        for (input, part) in [
            ("", "empty"),
            ("a,b\n1\n", "expected 2"),
            ("a,A\n", "duplicate"),
            ("a,\n", "no name"),
            ("a\n\"x", "unterminated"),
            ("a\n\"x\"y\n", "after a closing quote"),
        ] {
            let e = parse_csv(input).unwrap_err();
            assert!(e.contains(part), "{input:?}: {e}");
        }
    }

    #[test]
    fn csv_types_keep_values_as_written() {
        use ColumnType::*;
        let data =
            parse_csv("i,r,code,big,e\n1,1.5,007,12345678901234567890,\n-2,3,1,1,\n").unwrap();
        assert_eq!(data.types, [Integer, Real, Text, Text, Text]);
    }

    #[test]
    fn json_columns_and_types() {
        use ColumnType::*;
        let data =
            parse_json(r#"[{"a":1,"b":true,"c":"x"},{"a":2.5,"d":{"k":[1]},"c":3,"b":null}]"#)
                .unwrap();
        assert_eq!(data.columns, ["a", "b", "c", "d"]);
        assert_eq!(data.types, [Real, Boolean, Text, Text]);
        assert_eq!(data.rows[0][3], Cell::Null);
        assert_eq!(data.rows[1][3], text(r#"{"k":[1]}"#));
        for bad in ["{}", "[1]", "[]", "[{}]", "nope"] {
            assert!(parse_json(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn literals_per_server() {
        assert_eq!(quote_text(Server::Sqlite, "a'\\b"), "'a''\\b'");
        assert_eq!(quote_text(Server::PostgreSql, "a'\\b"), "E'a''\\\\b'");
        assert_eq!(
            quote_text(Server::MySql, "a\\"),
            "CONVERT(X'615C' USING utf8mb4)"
        );
        assert_eq!(quote_text(Server::MySql, "it's"), "'it''s'");
        assert_eq!(
            literal(Server::Sqlite, ColumnType::Text, &Cell::Number("3".into())),
            "'3'"
        );
        assert_eq!(quote_ident(Server::MySql, "a`b"), "`a``b`");
    }
}
