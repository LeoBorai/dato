//! Maps BSON values and documents to the shared [`Value`] and [`ResultSet`].

use ::mongodb::bson::{Bson, Document, spec::BinarySubtype};

use crate::client::{ColumnMeta, ResultSet, Value};

/// The BSON type of `b`, as `$type` names it.
pub fn type_name(b: &Bson) -> &'static str {
    match b {
        Bson::Double(_) => "double",
        Bson::String(_) => "string",
        Bson::Array(_) => "array",
        Bson::Document(_) => "object",
        Bson::Boolean(_) => "bool",
        Bson::Null => "null",
        Bson::RegularExpression(_) => "regex",
        Bson::JavaScriptCode(_) | Bson::JavaScriptCodeWithScope(_) => "javascript",
        Bson::Int32(_) => "int",
        Bson::Int64(_) => "long",
        Bson::Timestamp(_) => "timestamp",
        Bson::Binary(_) => "binData",
        Bson::ObjectId(_) => "objectId",
        Bson::DateTime(_) => "date",
        Bson::Symbol(_) => "symbol",
        Bson::Decimal128(_) => "decimal",
        Bson::Undefined => "undefined",
        Bson::MaxKey => "maxKey",
        Bson::MinKey => "minKey",
        Bson::DbPointer(_) => "dbPointer",
    }
}

/// Compact relaxed Extended JSON of `b`.
pub fn json(b: &Bson) -> String {
    b.clone().into_relaxed_extjson().to_string()
}

/// A cell for `b`. Documents and arrays are kept as JSON text.
pub fn value_of(b: &Bson) -> Value {
    match b {
        Bson::Null | Bson::Undefined => Value::Null,
        Bson::Boolean(v) => Value::Text(v.to_string()),
        Bson::Int32(v) => Value::Integer(i64::from(*v)),
        Bson::Int64(v) => Value::Integer(*v),
        Bson::Double(v) => Value::Real(*v),
        Bson::Decimal128(v) => Value::Numeric(v.to_string()),
        Bson::String(v) | Bson::Symbol(v) => Value::Text(v.clone()),
        Bson::ObjectId(v) => Value::Text(v.to_hex()),
        Bson::DateTime(v) => {
            Value::Text(v.try_to_rfc3339_string().unwrap_or_else(|_| v.to_string()))
        }
        Bson::Binary(v) if v.subtype == BinarySubtype::Generic => Value::Blob(v.bytes.clone()),
        Bson::Document(_) | Bson::Array(_) => Value::Text(json(b)),
        // Extended JSON for the rest names the type: `{"$uuid": ...}`, `{"$regularExpression": ...}`.
        other => Value::Text(json(other)),
    }
}

/// A result set with one column per top-level field, in the order fields first
/// appear. Fields a document lacks are `NULL`.
pub fn result_set(docs: &[Document]) -> ResultSet {
    let mut columns: Vec<String> = Vec::new();
    for doc in docs {
        for key in doc.keys() {
            if !columns.iter().any(|c| c == key) {
                columns.push(key.clone());
            }
        }
    }
    let mut meta: Vec<ColumnMeta> = columns
        .iter()
        .map(|c| ColumnMeta {
            primary_key: c == "_id",
            ..Default::default()
        })
        .collect();
    let rows = docs
        .iter()
        .map(|doc| {
            columns
                .iter()
                .zip(meta.iter_mut())
                .map(|(c, m)| match doc.get(c) {
                    Some(b) => {
                        if matches!(b, Bson::Document(_) | Bson::Array(_)) {
                            m.json = true;
                        }
                        if m.type_name.is_none() && !matches!(b, Bson::Null) {
                            m.type_name = Some(type_name(b).into());
                        }
                        value_of(b)
                    }
                    None => Value::Null,
                })
                .collect()
        })
        .collect();
    ResultSet {
        columns,
        rows,
        meta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::mongodb::bson::{doc, oid::ObjectId};

    #[test]
    fn scalars_map_to_values() {
        assert_eq!(value_of(&Bson::Int32(3)), Value::Integer(3));
        assert_eq!(value_of(&Bson::Null), Value::Null);
        assert_eq!(value_of(&Bson::Boolean(true)), Value::Text("true".into()));
        let id = ObjectId::new();
        assert_eq!(value_of(&Bson::ObjectId(id)), Value::Text(id.to_hex()));
    }

    #[test]
    fn nested_values_are_json_text() {
        let v = value_of(&Bson::Document(doc! { "a": [1, 2] }));
        assert_eq!(v, Value::Text(r#"{"a":[1,2]}"#.into()));
    }

    #[test]
    fn columns_are_the_union_of_fields() {
        let rs = result_set(&[
            doc! { "_id": 1, "a": "x" },
            doc! { "_id": 2, "b": { "c": 1 } },
        ]);
        assert_eq!(rs.columns, ["_id", "a", "b"]);
        assert_eq!(rs.rows[0][2], Value::Null);
        assert_eq!(rs.rows[1][1], Value::Null);
        assert!(rs.meta[0].primary_key);
        assert_eq!(rs.meta[1].type_name.as_deref(), Some("string"));
        assert!(rs.meta[2].json);
    }
}
