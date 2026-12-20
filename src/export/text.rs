//! CSV and JSON files as `\import` reads them.

use std::io::Write;

use serde_json::{Map, Number, Value as Json};

use crate::client::{ResultSet, Value};

use super::{as_bool, is_boolean};

const BINARY: &str = "binary data cannot be written; export to .parquet or .sql";

/// An empty field is `NULL` and `""` is an empty string.
fn csv_field(v: &Value) -> Result<String, String> {
    let text = match v {
        Value::Null => return Ok(String::new()),
        Value::Integer(i) => i.to_string(),
        Value::Real(r) => format!("{r:?}"),
        Value::Numeric(n) => n.clone(),
        Value::Text(t) => t.clone(),
        Value::Blob(_) => return Err(BINARY.into()),
    };
    Ok(quote(&text))
}

fn quote(text: &str) -> String {
    // A leading byte order mark would be dropped on the way back.
    if text.is_empty() || text.contains([',', '"', '\n', '\r', '\u{feff}']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

pub(super) fn csv(rs: &ResultSet, out: &mut dyn Write) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let header: Vec<String> = rs.columns.iter().map(|c| quote(c)).collect();
    writeln!(out, "{}", header.join(",")).map_err(io)?;
    for row in &rs.rows {
        let fields = row.iter().map(csv_field).collect::<Result<Vec<_>, _>>()?;
        let line = fields.join(",");
        // Import skips blank lines.
        if line.is_empty() {
            return Err("CSV cannot hold a NULL in a single column; use another format".into());
        }
        writeln!(out, "{line}").map_err(io)?;
    }
    Ok(())
}

fn json_value(v: &Value, boolean: bool) -> Result<Json, String> {
    if boolean && let Some(b) = as_bool(v) {
        return Ok(Json::Bool(b));
    }
    Ok(match v {
        Value::Null => Json::Null,
        Value::Integer(i) => Json::from(*i),
        // `NaN` and infinities have no JSON number.
        Value::Real(r) => {
            Number::from_f64(*r).map_or_else(|| Json::String(r.to_string()), Json::Number)
        }
        Value::Numeric(n) => n
            .parse::<Number>()
            .map_or_else(|_| Json::String(n.clone()), Json::Number),
        Value::Text(t) => Json::String(t.clone()),
        Value::Blob(_) => return Err(BINARY.into()),
    })
}

/// An array with one object per line.
pub(super) fn json(rs: &ResultSet, out: &mut dyn Write) -> Result<(), String> {
    // Import finds no columns in `[]`.
    if rs.rows.is_empty() {
        return Err("JSON cannot hold an empty table; use another format".into());
    }
    let io = |e: std::io::Error| e.to_string();
    out.write_all(b"[\n").map_err(io)?;
    for (i, row) in rs.rows.iter().enumerate() {
        let mut object = Map::new();
        for (c, (name, v)) in rs.columns.iter().zip(row).enumerate() {
            object.insert(name.clone(), json_value(v, is_boolean(rs, c))?);
        }
        let comma = if i + 1 == rs.rows.len() { "" } else { "," };
        writeln!(out, "{}{comma}", Json::Object(object)).map_err(io)?;
    }
    out.write_all(b"]\n").map_err(io)
}
