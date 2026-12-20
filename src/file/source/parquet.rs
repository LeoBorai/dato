//! Reads `.parquet` files. Column types come from the file's schema: integers,
//! floats and booleans keep their type; everything else (text, dates, times,
//! timestamps, decimals, nested values as JSON) is text, and binary is hex.
//!
//! The file is read once at `open` and held in memory.

use std::path::Path;

use crate::file::catalog::MemTable;
use crate::file::types::{DataType, Field, FileError, Row, Schema, Value};
use crate::import::data::{Cell, ColumnType};

fn data_type(t: ColumnType) -> DataType {
    match t {
        ColumnType::Integer => DataType::Int64,
        ColumnType::Real => DataType::Float64,
        ColumnType::Boolean => DataType::Boolean,
        _ => DataType::Utf8,
    }
}

fn value(cell: Cell, data_type: DataType) -> Value {
    match (cell, data_type) {
        (Cell::Null, _) => Value::Null,
        (Cell::Bool(b), _) => Value::Boolean(b),
        (Cell::Number(n), DataType::Int64) => n.parse().map_or(Value::Null, Value::Int64),
        (Cell::Number(n), DataType::Float64) => n.parse().map_or(Value::Null, Value::Float64),
        (Cell::Number(t) | Cell::Text(t), _) => Value::utf8(t),
        (Cell::Bytes(b), _) => {
            Value::utf8(b.iter().map(|b| format!("{b:02x}")).collect::<String>())
        }
    }
}

/// Opens the Parquet file at `path` as a table.
///
/// # Errors
///
/// Returns an error if the file cannot be read or is not valid Parquet.
pub fn open(path: impl AsRef<Path>) -> Result<MemTable, FileError> {
    let path = path.as_ref();
    let data = crate::import::parquet::read(path)
        .map_err(|e| FileError::Source(format!("{}: {e}", path.display())))?;
    let (names, types, cells) = data.into_parts();
    let types: Vec<DataType> = types.into_iter().map(data_type).collect();
    let nullable = |col: usize| cells.iter().any(|r| r[col] == Cell::Null);
    let fields = names
        .into_iter()
        .zip(&types)
        .enumerate()
        .map(|(i, (name, t))| Field::new(name, *t, nullable(i)))
        .collect();
    let rows = cells
        .into_iter()
        .map(|r| {
            Row(r
                .into_iter()
                .zip(&types)
                .map(|(c, t)| value(c, *t))
                .collect())
        })
        .collect();
    Ok(MemTable::new(
        std::sync::Arc::new(Schema::new(fields)),
        rows,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::catalog::TableProvider;
    use parquet::data_type::{ByteArray, ByteArrayType, DoubleType, Int64Type};
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;
    use std::sync::Arc;

    fn write(path: &Path) {
        let schema = "message m { required int64 id; optional binary name (UTF8); \
                      required double score; required int32 day (DATE); }";
        let mut writer = SerializedFileWriter::new(
            std::fs::File::create(path).unwrap(),
            Arc::new(parse_message_type(schema).unwrap()),
            Default::default(),
        )
        .unwrap();
        let mut group = writer.next_row_group().unwrap();
        let mut index = 0;
        while let Some(mut column) = group.next_column().unwrap() {
            match index {
                0 => column.typed::<Int64Type>().write_batch(&[1, 2], None, None),
                1 => column.typed::<ByteArrayType>().write_batch(
                    &[ByteArray::from("Ann")],
                    Some(&[1, 0]),
                    None,
                ),
                2 => column
                    .typed::<DoubleType>()
                    .write_batch(&[1.5, 2.0], None, None),
                _ => column.typed::<parquet::data_type::Int32Type>().write_batch(
                    &[0, 11_016],
                    None,
                    None,
                ),
            }
            .unwrap();
            column.close().unwrap();
            index += 1;
        }
        group.close().unwrap();
        writer.close().unwrap();
    }

    #[test]
    fn rows_and_types_come_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.parquet");
        write(&path);
        let table = open(&path).unwrap();
        let schema = table.schema();
        let types: Vec<_> = schema.fields.iter().map(|f| f.data_type).collect();
        assert_eq!(
            types,
            [
                DataType::Int64,
                DataType::Utf8,
                DataType::Float64,
                DataType::Utf8
            ]
        );
        assert!(schema.fields[1].nullable && !schema.fields[0].nullable);
        let mut stream = table.scan(None, &[]).unwrap();
        let batch = stream.next_batch().unwrap().unwrap();
        assert_eq!(batch.rows.len(), 2);
        assert_eq!(batch.rows[0].0[0], Value::Int64(1));
        assert_eq!(batch.rows[1].0[1], Value::Null);
        assert_eq!(batch.rows[1].0[3], Value::utf8("2000-02-29"));
    }

    #[test]
    fn invalid_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.parquet");
        std::fs::write(&path, "nope").unwrap();
        assert!(open(&path).is_err());
    }
}
