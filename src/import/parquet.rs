//! Parquet files. Column types come from the file's schema.

use std::fs::File;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use parquet::basic::{ConvertedType, LogicalType, TimeUnit, Type as Physical};
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;
use parquet::schema::types::Type;

use super::ImportError;
use super::data::{Cell, ColumnType, Data};

/// How a column's values are read.
#[derive(Debug, Clone, Copy)]
enum Kind {
    /// The record reader's value says enough.
    Plain(ColumnType),
    /// A time of day or timestamp stored as a count of `unit`.
    Time(TimeUnit),
    Timestamp(TimeUnit, bool),
    Uuid,
}

impl Kind {
    fn column_type(self) -> ColumnType {
        match self {
            Kind::Plain(t) => t,
            Kind::Time(_) => ColumnType::Time,
            Kind::Timestamp(_, utc) => ColumnType::Timestamp { utc },
            Kind::Uuid => ColumnType::Text,
        }
    }
}

fn kind_of(field: &Type) -> Kind {
    use ColumnType as C;
    // Nested and repeated values are kept as JSON text.
    if !field.is_primitive()
        || field.get_basic_info().repetition() == parquet::basic::Repetition::REPEATED
    {
        return Kind::Plain(C::Text);
    }
    let info = field.get_basic_info();
    let converted = info.converted_type();
    match info.logical_type_ref() {
        Some(LogicalType::Time(t)) => return Kind::Time(t.unit),
        Some(LogicalType::Timestamp(t)) => {
            return Kind::Timestamp(t.unit, t.is_adjusted_to_u_t_c);
        }
        Some(LogicalType::Uuid) => return Kind::Uuid,
        _ => {}
    }
    match converted {
        ConvertedType::TIME_MILLIS => return Kind::Time(TimeUnit::MILLIS),
        ConvertedType::TIME_MICROS => return Kind::Time(TimeUnit::MICROS),
        ConvertedType::TIMESTAMP_MILLIS => return Kind::Timestamp(TimeUnit::MILLIS, true),
        ConvertedType::TIMESTAMP_MICROS => return Kind::Timestamp(TimeUnit::MICROS, true),
        ConvertedType::DATE => return Kind::Plain(C::Date),
        ConvertedType::UINT_64 => return Kind::Plain(C::UInt64),
        ConvertedType::DECIMAL => {
            let Type::PrimitiveType {
                precision, scale, ..
            } = field
            else {
                return Kind::Plain(C::Text);
            };
            return Kind::Plain(C::Decimal {
                precision: *precision,
                scale: *scale,
            });
        }
        ConvertedType::UTF8 | ConvertedType::ENUM | ConvertedType::JSON => {
            return Kind::Plain(C::Text);
        }
        _ => {}
    }
    Kind::Plain(match field.get_physical_type() {
        Physical::BOOLEAN => C::Boolean,
        Physical::INT32 | Physical::INT64 => C::Integer,
        // INT96 is the legacy timestamp.
        Physical::INT96 => C::Timestamp { utc: false },
        Physical::FLOAT | Physical::DOUBLE => C::Real,
        Physical::FIXED_LEN_BYTE_ARRAY
            if info.logical_type_ref() == Some(&LogicalType::Float16) =>
        {
            C::Real
        }
        Physical::BYTE_ARRAY | Physical::FIXED_LEN_BYTE_ARRAY => C::Binary,
    })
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

fn float(value: f64, text: String) -> Cell {
    // `NaN` and infinities have no number literal.
    if value.is_finite() {
        Cell::Number(text)
    } else {
        Cell::Text(text)
    }
}

fn cell(kind: Kind, field: &Field) -> Result<Cell, String> {
    // The unit comes from the schema: nanoseconds arrive as plain integers.
    let count = match field {
        Field::Long(v)
        | Field::TimeMicros(v)
        | Field::TimestampMicros(v)
        | Field::TimestampMillis(v) => Some(*v),
        Field::TimeMillis(v) => Some(i64::from(*v)),
        _ => None,
    };
    match (kind, count) {
        (Kind::Time(unit), Some(v)) => return Ok(Cell::Text(time_text(v, unit))),
        (Kind::Timestamp(unit, utc), Some(v)) => {
            return timestamp_text(v, unit, utc).map(Cell::Text);
        }
        _ => {}
    }
    Ok(match field {
        Field::Null => Cell::Null,
        Field::Bool(b) => Cell::Bool(*b),
        Field::Byte(n) => Cell::Number(n.to_string()),
        Field::Short(n) => Cell::Number(n.to_string()),
        Field::Int(n) => Cell::Number(n.to_string()),
        Field::Long(n) => Cell::Number(n.to_string()),
        Field::UByte(n) => Cell::Number(n.to_string()),
        Field::UShort(n) => Cell::Number(n.to_string()),
        Field::UInt(n) => Cell::Number(n.to_string()),
        // Quoted, so no server reads it as a float on the way in.
        Field::ULong(n) => Cell::Text(n.to_string()),
        Field::Float16(n) => float(f64::from(f32::from(*n)), f32::from(*n).to_string()),
        Field::Float(n) => float(f64::from(*n), n.to_string()),
        Field::Double(n) => float(*n, n.to_string()),
        Field::Decimal(_) => match field.to_json_value() {
            // A scale of 0 is written as `12.`.
            serde_json::Value::String(s) => Cell::Text(s.trim_end_matches('.').to_string()),
            other => Cell::Text(other.to_string()),
        },
        Field::Str(s) => Cell::Text(s.clone()),
        Field::Bytes(b) if matches!(kind, Kind::Uuid) => {
            let hex: String = b.data().iter().map(|b| format!("{b:02x}")).collect();
            if hex.len() != 32 {
                return Err("invalid UUID".into());
            }
            Cell::Text(format!(
                "{}-{}-{}-{}-{}",
                &hex[..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..]
            ))
        }
        Field::Bytes(b) => Cell::Bytes(b.data().to_vec()),
        Field::Date(days) => Cell::Text(date_text(i64::from(*days))?),
        // INT96, which the record reader gives in milliseconds.
        Field::TimestampMillis(v) => Cell::Text(timestamp_text(*v, TimeUnit::MILLIS, false)?),
        Field::TimestampMicros(v) => Cell::Text(timestamp_text(*v, TimeUnit::MICROS, false)?),
        Field::TimeMillis(v) => Cell::Text(time_text(i64::from(*v), TimeUnit::MILLIS)),
        Field::TimeMicros(v) => Cell::Text(time_text(*v, TimeUnit::MICROS)),
        Field::Group(_) | Field::ListInternal(_) | Field::MapInternal(_) => {
            Cell::Text(field.to_json_value().to_string())
        }
    })
}

fn decode(file: File) -> Result<Data, String> {
    let reader = SerializedFileReader::new(file).map_err(|e| e.to_string())?;
    let fields = reader
        .metadata()
        .file_metadata()
        .schema()
        .get_fields()
        .to_vec();
    let columns = fields.iter().map(|f| f.name().to_string()).collect();
    let kinds: Vec<Kind> = fields.iter().map(|f| kind_of(f)).collect();
    let types = kinds.iter().map(|k| k.column_type()).collect();
    let mut rows = Vec::new();
    for row in reader.get_row_iter(None).map_err(|e| e.to_string())? {
        let row = row.map_err(|e| e.to_string())?;
        let cells = row
            .get_column_iter()
            .zip(&kinds)
            .map(|((_, field), kind)| cell(*kind, field))
            .collect::<Result<Vec<_>, _>>()?;
        rows.push(cells);
    }
    Data::new(columns, types, rows)
}

pub(super) fn read(path: &Path) -> Result<Data, ImportError> {
    let file = File::open(path).map_err(|source| ImportError::Read {
        path: path.display().to_string(),
        source,
    })?;
    // The record reader panics on types it does not know; keep the shell alive.
    catch_unwind(AssertUnwindSafe(|| decode(file)))
        .unwrap_or_else(|_| Err("unsupported data type".into()))
        .map_err(|e| ImportError::Invalid(format!("cannot read Parquet file: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
