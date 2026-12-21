//! Result renderers for the supported output formats.

mod delimited;
mod json;
mod table;
mod vertical;

use std::fmt;
use std::io::{self, Write};
use std::str::FromStr;

use crate::client::{ColumnMeta, ResultSet, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    #[default]
    Ascii,
    Psql,
    Markdown,
    Csv,
    Tsv,
    Json,
    Vertical,
}

impl Format {
    pub const NAMES: [&'static str; 7] = [
        "ascii", "psql", "markdown", "csv", "tsv", "json", "vertical",
    ];

    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize]
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Format {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "ascii" => Ok(Format::Ascii),
            "psql" => Ok(Format::Psql),
            "markdown" => Ok(Format::Markdown),
            "csv" => Ok(Format::Csv),
            "tsv" => Ok(Format::Tsv),
            "json" => Ok(Format::Json),
            "vertical" => Ok(Format::Vertical),
            _ => Err(format!(
                "unknown format '{s}'; valid formats: {}",
                Format::NAMES.join(", ")
            )),
        }
    }
}

pub fn render(rs: &ResultSet, format: Format, out: &mut dyn Write) -> io::Result<()> {
    render_with(rs, format, false, out)
}

/// Like [`render`]; `colors` paints the `ascii` table and
/// highlights `json` (other formats stay plain).
pub fn render_with(
    rs: &ResultSet,
    format: Format,
    colors: bool,
    out: &mut dyn Write,
) -> io::Result<()> {
    match format {
        Format::Ascii => table::render_ascii(rs, colors, out),
        Format::Psql | Format::Markdown => table::render(rs, format, out),
        Format::Csv => delimited::render(rs, ',', out),
        Format::Tsv => delimited::render(rs, '\t', out),
        Format::Json => json::render(rs, colors, out),
        Format::Vertical => vertical::render(rs, out),
    }
}

pub fn render_to_string(rs: &ResultSet, format: Format) -> String {
    render_to_string_with(rs, format, false)
}

pub fn render_to_string_with(rs: &ResultSet, format: Format, colors: bool) -> String {
    let mut buf = Vec::new();
    render_with(rs, format, colors, &mut buf).expect("writing to a Vec cannot fail");
    String::from_utf8_lossy(&buf).into_owned()
}

/// The default table with column types stacked under the names.
pub fn stacked_table(rs: &ResultSet, colors: bool) -> String {
    let mut buf = Vec::new();
    table::render_stacked(rs, colors, &mut buf).expect("writing to a Vec cannot fail");
    String::from_utf8_lossy(&buf).into_owned()
}

/// A cell as the viewer shows it in full.
pub struct CellText {
    /// The value as stored.
    pub raw: String,
    /// The document pretty-printed, when the value is JSON.
    pub pretty: Option<String>,
}

/// The cell at `row`, `col`: its text, and its pretty-printed form when it is
/// a JSON document (a `JSON`/`JSONB` column, or text that holds an object or
/// an array).
pub fn cell_text(rs: &ResultSet, row: usize, col: usize) -> Option<CellText> {
    let v = rs.rows.get(row)?.get(col)?;
    let raw = match v {
        Value::Null => "<null>".to_string(),
        other => plain(other),
    };
    let parsed = match v {
        Value::Text(t) if meta_of(rs, col).is_some_and(|m| m.json) => {
            serde_json::from_str::<serde_json::Value>(t).ok()
        }
        Value::Text(t) if t.trim_start().starts_with(['{', '[']) => {
            serde_json::from_str::<serde_json::Value>(t)
                .ok()
                .filter(|j| j.is_object() || j.is_array())
        }
        _ => None,
    };
    let pretty = parsed.and_then(|j| serde_json::to_string_pretty(&j).ok());
    Some(CellText { raw, pretty })
}

/// Row `i` as a pretty-printed JSON object.
pub fn row_json(rs: &ResultSet, i: usize) -> Option<String> {
    json::row_to_string(rs, i)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Text for a value in the delimited formats.
fn plain(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Integer(i) => i.to_string(),
        Value::Real(r) => format!("{r:?}"),
        Value::Numeric(n) => n.clone(),
        Value::Text(t) => t.clone(),
        Value::Blob(b) => format!("x'{}'", hex(b)),
    }
}

/// Metadata of column `i`, when the source gave it for every column.
fn meta_of(rs: &ResultSet, i: usize) -> Option<&ColumnMeta> {
    rs.meta.get(i).filter(|_| rs.meta.len() == rs.columns.len())
}

/// The document in a `JSON`/`JSONB` cell, when it parses.
fn json_of(v: &Value, meta: Option<&ColumnMeta>) -> Option<serde_json::Value> {
    match v {
        Value::Text(t) if meta.is_some_and(|m| m.json) => serde_json::from_str(t).ok(),
        _ => None,
    }
}

/// Text for a cell in the table and vertical formats: `JSON` columns show
/// their document on one line.
fn cell(rs: &ResultSet, i: usize, v: &Value) -> String {
    json_of(v, meta_of(rs, i))
        .and_then(|j| serde_json::to_string(&j).ok())
        .unwrap_or_else(|| display(v))
}

/// Text for a value in the table and vertical formats.
fn display(v: &Value) -> String {
    match v {
        Value::Null => "<null>".into(),
        Value::Blob(b) => format!("<blob {} bytes>", b.len()),
        other => plain(other),
    }
}

/// Every row of `rs` as `INSERT` statements into `table`, for `server`.
pub fn inserts_to_string(rs: &ResultSet, server: crate::server::Server, table: &str) -> String {
    use crate::import::data::{Cell, ColumnType, literal, quote_ident};
    let columns: Vec<String> = rs.columns.iter().map(|c| quote_ident(server, c)).collect();
    let mut out = String::new();
    for row in &rs.rows {
        let values: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(c, v)| {
                let boolean = meta_of(rs, c).is_some_and(|m| m.boolean);
                let cell = match v {
                    Value::Null => Cell::Null,
                    Value::Integer(i @ (0 | 1)) if boolean => Cell::Bool(*i == 1),
                    Value::Integer(i) => Cell::Number(i.to_string()),
                    Value::Real(r) if r.is_finite() => Cell::Number(format!("{r:?}")),
                    Value::Real(r) => Cell::Text(r.to_string()),
                    Value::Numeric(n) => Cell::Number(n.clone()),
                    Value::Text(t) => Cell::Text(t.clone()),
                    Value::Blob(b) => Cell::Bytes(b.clone()),
                };
                literal(server, ColumnType::Integer, &cell)
            })
            .collect();
        out.push_str(&format!(
            "INSERT INTO {table} ({}) VALUES ({});\n",
            columns.join(", "),
            values.join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> ResultSet {
        ResultSet {
            columns: vec!["n".into()],
            rows: vec![vec![Value::Integer(1)], vec![Value::Integer(22)]],
            ..Default::default()
        }
    }

    #[test]
    fn inserts_one_statement_per_row() {
        let rs = ResultSet {
            columns: vec!["id".into(), "name".into()],
            rows: vec![
                vec![Value::Integer(1), Value::Text("o'neil".into())],
                vec![Value::Integer(2), Value::Null],
            ],
            ..Default::default()
        };
        assert_eq!(
            inserts_to_string(&rs, crate::server::Server::Sqlite, "users"),
            "INSERT INTO users (\"id\", \"name\") VALUES (1, 'o''neil');\n\
             INSERT INTO users (\"id\", \"name\") VALUES (2, NULL);\n"
        );
    }

    #[test]
    fn format_parsing() {
        assert_eq!("Markdown".parse::<Format>().unwrap(), Format::Markdown);
        for n in Format::NAMES {
            assert_eq!(n.parse::<Format>().unwrap().to_string(), n);
        }
        let err = "bogus".parse::<Format>().unwrap_err();
        assert!(err.contains("ascii") && err.contains("vertical"));
    }

    #[test]
    fn value_display() {
        assert_eq!(display(&Value::Null), "<null>");
        assert_eq!(display(&Value::Blob(vec![1, 2, 3])), "<blob 3 bytes>");
        assert_eq!(display(&Value::Real(1.0)), "1.0");
        assert_eq!(plain(&Value::Null), "");
    }

    #[test]
    fn sample_renders_in_every_format() {
        for n in Format::NAMES {
            let s = render_to_string(&sample(), n.parse().unwrap());
            assert!(s.contains("22"), "{n}");
        }
    }
}
