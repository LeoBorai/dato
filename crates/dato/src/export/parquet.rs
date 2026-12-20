//! Parquet files. A column's type is the narrowest that holds all its values.

use std::io::Write;
use std::sync::Arc;

use parquet::basic::{LogicalType, Repetition, Type as Physical};
use parquet::data_type::{BoolType, ByteArray, ByteArrayType, DataType, DoubleType, Int64Type};
use parquet::errors::ParquetError;
use parquet::file::writer::{SerializedFileWriter, SerializedRowGroupWriter};
use parquet::schema::types::Type;

use super::{as_bool, is_boolean};
use crate::client::{ResultSet, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Boolean,
    Integer,
    Real,
    Binary,
    Text,
}

/// Integers a double holds exactly.
const EXACT: u64 = 1 << 53;

fn kind_of(rs: &ResultSet, column: usize) -> Result<Kind, String> {
    let values = || {
        rs.rows
            .iter()
            .map(|r| &r[column])
            .filter(|v| **v != Value::Null)
    };
    if is_boolean(rs, column) && values().all(|v| as_bool(v).is_some()) {
        return Ok(Kind::Boolean);
    }
    let blobs = values().filter(|v| matches!(v, Value::Blob(_))).count();
    Ok(if values().next().is_none() {
        Kind::Text
    } else if blobs > 0 {
        if blobs != values().count() {
            return Err(format!(
                "column {} mixes binary and other values",
                rs.columns[column]
            ));
        }
        Kind::Binary
    } else if values().all(|v| matches!(v, Value::Integer(_))) {
        Kind::Integer
    } else if values().all(|v| match v {
        Value::Real(_) => true,
        Value::Integer(i) => i.unsigned_abs() <= EXACT,
        _ => false,
    }) {
        Kind::Real
    } else {
        Kind::Text
    })
}

fn field(name: &str, kind: Kind) -> Result<Type, ParquetError> {
    let (physical, logical) = match kind {
        Kind::Boolean => (Physical::BOOLEAN, None),
        Kind::Integer => (Physical::INT64, None),
        Kind::Real => (Physical::DOUBLE, None),
        Kind::Binary => (Physical::BYTE_ARRAY, None),
        Kind::Text => (Physical::BYTE_ARRAY, Some(LogicalType::String)),
    };
    Type::primitive_type_builder(name, physical)
        .with_repetition(Repetition::OPTIONAL)
        .with_logical_type(logical)
        .build()
}

fn column<T: DataType>(
    group: &mut SerializedRowGroupWriter<'_, impl Write + Send>,
    values: Vec<Option<T::T>>,
) -> Result<(), ParquetError> {
    // 1 marks a value, 0 a `NULL`.
    let levels: Vec<i16> = values.iter().map(|v| i16::from(v.is_some())).collect();
    let present: Vec<T::T> = values.into_iter().flatten().collect();
    if let Some(mut writer) = group.next_column()? {
        writer
            .typed::<T>()
            .write_batch(&present, Some(&levels), None)?;
        writer.close()?;
    }
    Ok(())
}

fn text(v: &Value) -> Option<ByteArray> {
    let text = match v {
        Value::Null => return None,
        Value::Integer(i) => i.to_string(),
        Value::Real(r) => format!("{r:?}"),
        Value::Numeric(t) | Value::Text(t) => t.clone(),
        Value::Blob(b) => return Some(b.clone().into()),
    };
    Some(text.into_bytes().into())
}

fn encode(rs: &ResultSet, kinds: &[Kind], out: &mut Vec<u8>) -> Result<(), ParquetError> {
    let fields = rs
        .columns
        .iter()
        .zip(kinds)
        .map(|(name, kind)| field(name, *kind).map(Arc::new))
        .collect::<Result<Vec<_>, _>>()?;
    let schema = Type::group_type_builder("table")
        .with_fields(fields)
        .build()?;
    let mut writer = SerializedFileWriter::new(out, Arc::new(schema), Default::default())?;
    let mut group = writer.next_row_group()?;
    for (i, kind) in kinds.iter().enumerate() {
        let values = rs.rows.iter().map(|r| &r[i]);
        match kind {
            Kind::Boolean => column::<BoolType>(&mut group, values.map(as_bool).collect())?,
            Kind::Integer => column::<Int64Type>(
                &mut group,
                values
                    .map(|v| match v {
                        Value::Integer(i) => Some(*i),
                        _ => None,
                    })
                    .collect(),
            )?,
            Kind::Real => column::<DoubleType>(
                &mut group,
                values
                    .map(|v| match v {
                        Value::Real(r) => Some(*r),
                        Value::Integer(i) => Some(*i as f64),
                        _ => None,
                    })
                    .collect(),
            )?,
            Kind::Binary | Kind::Text => {
                column::<ByteArrayType>(&mut group, values.map(text).collect())?
            }
        }
    }
    group.close()?;
    writer.close()?;
    Ok(())
}

pub(super) fn write(rs: &ResultSet, out: &mut dyn Write) -> Result<(), String> {
    let kinds = (0..rs.columns.len())
        .map(|i| kind_of(rs, i))
        .collect::<Result<Vec<_>, _>>()?;
    let mut bytes = Vec::new();
    encode(rs, &kinds, &mut bytes).map_err(|e| e.to_string())?;
    out.write_all(&bytes).map_err(|e| e.to_string())
}
