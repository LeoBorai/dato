//! Reads `.parquet` files. Column types come from the file's schema: integers,
//! floats and booleans keep their type; everything else (text, dates, times,
//! timestamps, decimals, nested values as JSON) is text, and binary is hex.
//!
//! The file is read once at `open` and held in memory.

use std::fs::File;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;

use parquet::basic::{ConvertedType, LogicalType, Repetition, TimeUnit, Type as Physical};
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field as Cell;
use parquet::schema::types::Type;

use crate::catalog::MemTable;
use crate::types::{DataType, Field, FileError, Row, Schema, Value};

/// How a column's values are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Int,
    Real,
    Bool,
    /// Text, and everything written as text: dates, decimals, nested values.
    Text,
    Binary,
    /// A time of day or timestamp stored as a count of `unit`.
    Time(TimeUnit),
    Timestamp(TimeUnit, bool),
    Uuid,
}

impl Kind {
    fn data_type(self) -> DataType {
        match self {
            Kind::Int => DataType::Int64,
            Kind::Real => DataType::Float64,
            Kind::Bool => DataType::Boolean,
            _ => DataType::Utf8,
        }
    }
}

fn kind_of(field: &Type) -> Kind {
    // Nested and repeated values are kept as JSON text.
    if !field.is_primitive() || field.get_basic_info().repetition() == Repetition::REPEATED {
        return Kind::Text;
    }
    let info = field.get_basic_info();
    match info.logical_type_ref() {
        Some(LogicalType::Time(t)) => return Kind::Time(t.unit),
        Some(LogicalType::Timestamp(t)) => {
            return Kind::Timestamp(t.unit, t.is_adjusted_to_u_t_c);
        }
        Some(LogicalType::Uuid) => return Kind::Uuid,
        _ => {}
    }
    match info.converted_type() {
        ConvertedType::TIME_MILLIS => return Kind::Time(TimeUnit::MILLIS),
        ConvertedType::TIME_MICROS => return Kind::Time(TimeUnit::MICROS),
        ConvertedType::TIMESTAMP_MILLIS => return Kind::Timestamp(TimeUnit::MILLIS, true),
        ConvertedType::TIMESTAMP_MICROS => return Kind::Timestamp(TimeUnit::MICROS, true),
        ConvertedType::DATE
        | ConvertedType::UINT_64
        | ConvertedType::DECIMAL
        | ConvertedType::UTF8
        | ConvertedType::ENUM
        | ConvertedType::JSON => return Kind::Text,
        _ => {}
    }
    match field.get_physical_type() {
        Physical::BOOLEAN => Kind::Bool,
        Physical::INT32 | Physical::INT64 => Kind::Int,
        // INT96 is the legacy timestamp.
        Physical::INT96 => Kind::Timestamp(TimeUnit::MILLIS, false),
        Physical::FLOAT | Physical::DOUBLE => Kind::Real,
        Physical::FIXED_LEN_BYTE_ARRAY
            if info.logical_type_ref() == Some(&LogicalType::Float16) =>
        {
            Kind::Real
        }
        Physical::BYTE_ARRAY | Physical::FIXED_LEN_BYTE_ARRAY => Kind::Binary,
    }
}

/// Splits a count of `unit` into seconds and the fraction as written.
fn split_unit(value: i64, unit: TimeUnit) -> (i64, u32, usize) {
    let (per_second, digits) = match unit {
        TimeUnit::MILLIS => (1_000, 3),
        TimeUnit::MICROS => (1_000_000, 6),
        TimeUnit::NANOS => (1_000_000_000, 9),
    };
    let fraction = value.rem_euclid(per_second) as u32;
    (value.div_euclid(per_second), fraction, digits)
}

fn time_text(value: i64, unit: TimeUnit) -> String {
    let (s, fraction, digits) = split_unit(value, unit);
    format!(
        "{:02}:{:02}:{:02}.{fraction:0digits$}",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// The `YYYY-MM-DD` that is `days` after 1970-01-01, in the Gregorian calendar
/// (Howard Hinnant's `civil_from_days`). SQL dates end at the year 9999.
fn date_text(days: i64) -> Result<String, String> {
    // 0001-01-01 to 9999-12-31.
    if !(-719_162..=2_932_896).contains(&days) {
        return Err("date out of range".into());
    }
    // Count from 0000-03-01, so a leap day ends its year.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

/// `YYYY-MM-DD HH:MM:SS.f`, with `+00:00` when the value is an instant in UTC.
fn timestamp_text(value: i64, unit: TimeUnit, utc: bool) -> Result<String, String> {
    let (seconds, fraction, digits) = split_unit(value, unit);
    let date = date_text(seconds.div_euclid(86_400))?;
    let s = seconds.rem_euclid(86_400);
    let zone = if utc { "+00:00" } else { "" };
    Ok(format!(
        "{date} {:02}:{:02}:{:02}.{fraction:0digits$}{zone}",
        s / 3600,
        s / 60 % 60,
        s % 60
    ))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn float(text: &str) -> Value {
    text.parse().map_or(Value::Null, Value::Float64)
}

fn value(kind: Kind, field: &Cell) -> Result<Value, String> {
    // The unit comes from the schema: nanoseconds arrive as plain integers.
    let count = match field {
        Cell::Long(v)
        | Cell::TimeMicros(v)
        | Cell::TimestampMicros(v)
        | Cell::TimestampMillis(v) => Some(*v),
        Cell::TimeMillis(v) => Some(i64::from(*v)),
        _ => None,
    };
    match (kind, count) {
        (Kind::Time(unit), Some(v)) => return Ok(Value::utf8(time_text(v, unit))),
        (Kind::Timestamp(unit, utc), Some(v)) => {
            return timestamp_text(v, unit, utc).map(Value::utf8);
        }
        _ => {}
    }
    Ok(match field {
        Cell::Null => Value::Null,
        Cell::Bool(b) => Value::Boolean(*b),
        Cell::Byte(n) => Value::Int64(i64::from(*n)),
        Cell::Short(n) => Value::Int64(i64::from(*n)),
        Cell::Int(n) => Value::Int64(i64::from(*n)),
        Cell::Long(n) => Value::Int64(*n),
        Cell::UByte(n) => Value::Int64(i64::from(*n)),
        Cell::UShort(n) => Value::Int64(i64::from(*n)),
        Cell::UInt(n) => Value::Int64(i64::from(*n)),
        // Beyond what a signed 64-bit integer holds: kept as text.
        Cell::ULong(n) => Value::utf8(n.to_string()),
        Cell::Float16(n) => float(&f32::from(*n).to_string()),
        Cell::Float(n) => float(&n.to_string()),
        Cell::Double(n) => Value::Float64(*n),
        Cell::Decimal(_) => match field.to_json_value() {
            // A scale of 0 is written as `12.`.
            serde_json::Value::String(s) => Value::utf8(s.trim_end_matches('.')),
            other => Value::utf8(other.to_string()),
        },
        Cell::Str(s) => Value::utf8(s.as_str()),
        Cell::Bytes(b) if kind == Kind::Uuid => {
            let hex = hex(b.data());
            if hex.len() != 32 {
                return Err("invalid UUID".into());
            }
            Value::utf8(format!(
                "{}-{}-{}-{}-{}",
                &hex[..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..]
            ))
        }
        Cell::Bytes(b) => Value::utf8(hex(b.data())),
        Cell::Date(days) => Value::utf8(date_text(i64::from(*days))?),
        // INT96, which the record reader gives in milliseconds.
        Cell::TimestampMillis(v) => Value::utf8(timestamp_text(*v, TimeUnit::MILLIS, false)?),
        Cell::TimestampMicros(v) => Value::utf8(timestamp_text(*v, TimeUnit::MICROS, false)?),
        Cell::TimeMillis(v) => Value::utf8(time_text(i64::from(*v), TimeUnit::MILLIS)),
        Cell::TimeMicros(v) => Value::utf8(time_text(*v, TimeUnit::MICROS)),
        Cell::Group(_) | Cell::ListInternal(_) | Cell::MapInternal(_) => {
            Value::utf8(field.to_json_value().to_string())
        }
    })
}

fn decode(file: File) -> Result<MemTable, String> {
    let reader = SerializedFileReader::new(file).map_err(|e| e.to_string())?;
    let columns = reader
        .metadata()
        .file_metadata()
        .schema()
        .get_fields()
        .to_vec();
    if columns.is_empty() {
        return Err("the file has no columns".into());
    }
    let kinds: Vec<Kind> = columns.iter().map(|f| kind_of(f)).collect();
    let mut rows = Vec::new();
    for row in reader.get_row_iter(None).map_err(|e| e.to_string())? {
        let row = row.map_err(|e| e.to_string())?;
        let values = row
            .get_column_iter()
            .zip(&kinds)
            .map(|((_, field), kind)| value(*kind, field))
            .collect::<Result<Vec<_>, _>>()?;
        rows.push(Row(values));
    }
    let fields = columns
        .iter()
        .zip(&kinds)
        .enumerate()
        .map(|(i, (f, k))| {
            let nullable = rows.iter().any(|r| r.0[i] == Value::Null);
            Field::new(f.name(), k.data_type(), nullable)
        })
        .collect();
    Ok(MemTable::new(Arc::new(Schema::new(fields)), rows))
}

/// Opens the Parquet file at `path` as a table.
///
/// # Errors
///
/// Returns an error if the file cannot be read or is not valid Parquet.
pub fn open(path: impl AsRef<Path>) -> Result<MemTable, FileError> {
    let path = path.as_ref();
    let source = |e: &dyn std::fmt::Display| FileError::Source(format!("{}: {e}", path.display()));
    let file = File::open(path)?;
    // The record reader panics on types it does not know.
    catch_unwind(AssertUnwindSafe(|| decode(file)))
        .unwrap_or_else(|_| Err("unsupported data type".into()))
        .map_err(|e| source(&format!("cannot read Parquet file: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::TableProvider;
    use parquet::data_type::{ByteArray, ByteArrayType, DoubleType, Int64Type};
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;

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
    fn times_are_written_in_their_unit() {
        assert_eq!(time_text(3_723_004, TimeUnit::MILLIS), "01:02:03.004");
        assert_eq!(
            timestamp_text(-1, TimeUnit::NANOS, false).unwrap(),
            "1969-12-31 23:59:59.999999999"
        );
        assert_eq!(
            timestamp_text(1_000_001, TimeUnit::MICROS, true).unwrap(),
            "1970-01-01 00:00:01.000001+00:00"
        );
        for (days, date) in [
            (1, "1970-01-02"),
            (-1, "1969-12-31"),
            (11_016, "2000-02-29"),
            (-719_162, "0001-01-01"),
            (2_932_896, "9999-12-31"),
        ] {
            assert_eq!(date_text(days).unwrap(), date);
        }
        assert!(date_text(2_932_897).is_err());
    }

    #[test]
    fn invalid_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.parquet");
        std::fs::write(&path, "nope").unwrap();
        assert!(open(&path).is_err());
    }
}
