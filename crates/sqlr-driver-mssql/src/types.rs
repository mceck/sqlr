//! SQL Server values: TDS data to sqlr cells, and bound parameters the other way.

use std::borrow::Cow;

use sqlr_core::{ColumnKind, ColumnMeta, DisplayHint, DriverError, ErrorKind, Value};
use tiberius::numeric::Numeric;
use tiberius::time::{Date, DateTime, DateTime2, DateTimeOffset, SmallDateTime, Time};
use tiberius::{Column, ColumnData, ColumnType};

/// The column a TDS result describes.
pub(crate) fn column_meta(column: &Column) -> ColumnMeta {
    let (type_name, kind, hint) = match column.column_type() {
        ColumnType::Bit | ColumnType::Bitn => ("bit", ColumnKind::Bool, DisplayHint::Plain),
        ColumnType::Int1 => ("tinyint", ColumnKind::Int, DisplayHint::Number),
        ColumnType::Int2 => ("smallint", ColumnKind::Int, DisplayHint::Number),
        ColumnType::Int4 => ("int", ColumnKind::Int, DisplayHint::Number),
        ColumnType::Int8 => ("bigint", ColumnKind::Int, DisplayHint::Number),
        ColumnType::Intn => ("int", ColumnKind::Int, DisplayHint::Number),
        ColumnType::Float4 => ("real", ColumnKind::Float, DisplayHint::Number),
        ColumnType::Float8 | ColumnType::Floatn => {
            ("float", ColumnKind::Float, DisplayHint::Number)
        }
        ColumnType::Money => ("money", ColumnKind::Text, DisplayHint::Decimal),
        ColumnType::Money4 => ("smallmoney", ColumnKind::Text, DisplayHint::Decimal),
        ColumnType::Decimaln => ("decimal", ColumnKind::Text, DisplayHint::Decimal),
        ColumnType::Numericn => ("numeric", ColumnKind::Text, DisplayHint::Decimal),
        ColumnType::Guid => ("uniqueidentifier", ColumnKind::Text, DisplayHint::Uuid),
        ColumnType::BigVarBin | ColumnType::BigBinary | ColumnType::Image => {
            ("varbinary", ColumnKind::Bytes, DisplayHint::Binary)
        }
        ColumnType::BigVarChar => ("varchar", ColumnKind::Text, DisplayHint::Plain),
        ColumnType::BigChar => ("char", ColumnKind::Text, DisplayHint::Plain),
        ColumnType::NVarchar => ("nvarchar", ColumnKind::Text, DisplayHint::Plain),
        ColumnType::NChar => ("nchar", ColumnKind::Text, DisplayHint::Plain),
        ColumnType::Text => ("text", ColumnKind::Text, DisplayHint::Plain),
        ColumnType::NText => ("ntext", ColumnKind::Text, DisplayHint::Plain),
        ColumnType::Xml => ("xml", ColumnKind::Text, DisplayHint::Xml),
        ColumnType::SSVariant => ("sql_variant", ColumnKind::Text, DisplayHint::Plain),
        ColumnType::Udt => ("udt", ColumnKind::Text, DisplayHint::Plain),
        ColumnType::Datetime => ("datetime", ColumnKind::Text, DisplayHint::Temporal),
        ColumnType::Datetime4 => ("smalldatetime", ColumnKind::Text, DisplayHint::Temporal),
        ColumnType::Datetimen => ("datetime", ColumnKind::Text, DisplayHint::Temporal),
        ColumnType::Datetime2 => ("datetime2", ColumnKind::Text, DisplayHint::Temporal),
        ColumnType::DatetimeOffsetn => ("datetimeoffset", ColumnKind::Text, DisplayHint::Temporal),
        ColumnType::Daten => ("date", ColumnKind::Text, DisplayHint::Temporal),
        ColumnType::Timen => ("time", ColumnKind::Text, DisplayHint::Temporal),
        ColumnType::Null => ("null", ColumnKind::Text, DisplayHint::Plain),
    };
    ColumnMeta::new(column.name(), type_name, kind, hint)
}

/// A TDS value as an owned sqlr value. Dates, decimals, UUIDs and XML travel as text.
pub(crate) fn decode(data: &ColumnData<'_>) -> Value {
    match data {
        ColumnData::U8(Some(v)) => Value::Int(i64::from(*v)),
        ColumnData::I16(Some(v)) => Value::Int(i64::from(*v)),
        ColumnData::I32(Some(v)) => Value::Int(i64::from(*v)),
        ColumnData::I64(Some(v)) => Value::Int(*v),
        ColumnData::F32(Some(v)) => Value::Float(f64::from(*v)),
        ColumnData::F64(Some(v)) => Value::Float(*v),
        ColumnData::Bit(Some(v)) => Value::Bool(*v),
        ColumnData::String(Some(v)) => Value::Text(v.to_string()),
        ColumnData::Guid(Some(v)) => Value::Text(v.to_string()),
        ColumnData::Binary(Some(v)) => Value::Bytes(v.to_vec()),
        ColumnData::Numeric(Some(v)) => Value::Text(numeric_text(*v)),
        ColumnData::Xml(Some(v)) => Value::Text(v.to_string()),
        ColumnData::DateTime(Some(v)) => Value::Text(datetime_text(*v)),
        ColumnData::SmallDateTime(Some(v)) => Value::Text(smalldatetime_text(*v)),
        ColumnData::Time(Some(v)) => Value::Text(time_text(*v)),
        ColumnData::Date(Some(v)) => Value::Text(date_text(*v)),
        ColumnData::DateTime2(Some(v)) => Value::Text(datetime2_text(*v)),
        ColumnData::DateTimeOffset(Some(v)) => Value::Text(datetimeoffset_text(*v)),
        _ => Value::Null,
    }
}

/// The first amount whose four decimals a float cannot all hold: 2^53 ten-thousandths.
const MONEY_LIMIT: f64 = 900_719_925_474.099_2;

/// The value of a column of this type. The client delivers `money` as a float: its four
/// decimals give the exact amount back below [`MONEY_LIMIT`]. From there on only the digits
/// the float holds are shown, since the others would be made up.
pub(crate) fn decode_column(data: &ColumnData<'_>, meta: &ColumnMeta) -> Value {
    match (decode(data), meta.type_name.as_str()) {
        (Value::Float(v), "money" | "smallmoney") if v.abs() < MONEY_LIMIT => {
            Value::Text(format!("{v:.4}"))
        }
        (value, _) => fit(value, meta.kind),
    }
}

/// A value in the column kind its metadata promised: a `sql_variant` column is text, but
/// carries whatever type each row holds.
fn fit(value: Value, kind: ColumnKind) -> Value {
    if kind != ColumnKind::Text {
        return value;
    }
    match value {
        Value::Int(v) => Value::Text(v.to_string()),
        Value::Float(v) => Value::Text(v.to_string()),
        Value::Bool(v) => Value::Text(v.to_string()),
        Value::Bytes(v) => Value::Text(sqlr_core::hex_bytes(&v)),
        other => other,
    }
}

/// A bound parameter as the TDS value the server gets.
pub(crate) fn encode(value: &Value) -> ColumnData<'static> {
    match value {
        Value::Null => ColumnData::String(None),
        Value::Bool(v) => ColumnData::Bit(Some(*v)),
        Value::Int(v) => ColumnData::I64(Some(*v)),
        Value::Float(v) => ColumnData::F64(Some(*v)),
        Value::Text(v) => ColumnData::String(Some(Cow::Owned(v.clone()))),
        Value::Bytes(v) => ColumnData::Binary(Some(Cow::Owned(v.clone()))),
    }
}

/// Refuses the floats the server has no value for; it would answer that the protocol stream
/// is incorrect.
pub(crate) fn check_params(params: &[Value]) -> Result<(), DriverError> {
    let name = params.iter().find_map(|p| match p {
        Value::Float(v) if v.is_nan() => Some("NaN"),
        Value::Float(v) if *v == f64::INFINITY => Some("Infinity"),
        Value::Float(v) if *v == f64::NEG_INFINITY => Some("-Infinity"),
        _ => None,
    });
    match name {
        Some(name) => Err(DriverError::new(
            ErrorKind::Other,
            format!("SQL Server has no float value {name}"),
        )),
        None => Ok(()),
    }
}

/// `sql` with the placeholders of `NULL` parameters written as `NULL`. A bound one needs a
/// type, and no type converts to all the others: text does not convert to binary.
pub(crate) fn with_null_params<'a>(sql: &'a str, params: &[Value]) -> Cow<'a, str> {
    if !params.contains(&Value::Null) {
        return Cow::Borrowed(sql);
    }
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(c) = rest.chars().next() {
        let taken = match c {
            '\'' | '"' => quoted_len(rest, c),
            '[' => quoted_len(rest, ']'),
            '@' => {
                let len = 1 + rest[1..]
                    .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '@' | '$' | '#')))
                    .unwrap_or(rest.len() - 1);
                let index = rest[1..len]
                    .strip_prefix('P')
                    .and_then(|n| n.parse::<usize>().ok());
                if index.and_then(|i| params.get(i.checked_sub(1)?)) == Some(&Value::Null) {
                    out.push_str("NULL");
                    rest = &rest[len..];
                    continue;
                }
                len
            }
            c => c.len_utf8(),
        };
        out.push_str(&rest[..taken]);
        rest = &rest[taken..];
    }
    Cow::Owned(out)
}

/// The length of the quoted text `s` begins with; a doubled `close` is part of it.
fn quoted_len(s: &str, close: char) -> usize {
    let mut at = 1;
    while let Some(i) = s[at..].find(close) {
        at += i + 1;
        if !s[at..].starts_with(close) {
            return at;
        }
        at += 1;
    }
    s.len()
}

/// `numeric` with its exact scale: `12.340` keeps its trailing zero.
pub(crate) fn numeric_text(number: Numeric) -> String {
    let scale = number.scale() as usize;
    let value = number.value();
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if scale == 0 {
        out.push_str(&digits);
        return out;
    }
    if digits.len() <= scale {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', scale - digits.len()));
        out.push_str(&digits);
    } else {
        let point = digits.len() - scale;
        out.push_str(&digits[..point]);
        out.push('.');
        out.push_str(&digits[point..]);
    }
    out
}

fn date_parts(day: u32) -> (i64, u32, u32) {
    // `date` counts days from 0001-01-01; 1970-01-01 is 719162 days later.
    civil_from_days(i64::from(day) - 719_162)
}

fn date_text(date: Date) -> String {
    let (y, m, d) = date_parts(date.days());
    format!("{y:04}-{m:02}-{d:02}")
}

/// `datetime`/`smalldatetime` count days from 1900-01-01; 1970-01-01 is 25567 later.
fn date_from_1900(days: i64) -> (i64, u32, u32) {
    civil_from_days(days - 25_567)
}

fn datetime_text(datetime: DateTime) -> String {
    let (y, m, d) = date_from_1900(i64::from(datetime.days()));
    let fragments = u64::from(datetime.seconds_fragments());
    let seconds = fragments / 300;
    // Ticks are 1/300 s; SQL Server shows them rounded to the millisecond.
    let millis = ((fragments % 300) * 1000 + 150) / 300;
    format!(
        "{y:04}-{m:02}-{d:02} {}",
        clock_text(seconds, millis as u32, 3)
    )
}

fn smalldatetime_text(datetime: SmallDateTime) -> String {
    let (y, m, d) = date_from_1900(i64::from(datetime.days()));
    // Despite its name, the field counts minutes since midnight here.
    let seconds = u64::from(datetime.seconds_fragments()) * 60;
    format!("{y:04}-{m:02}-{d:02} {}", clock_text(seconds, 0, 0))
}

fn clock_text(seconds: u64, fraction: u32, fraction_digits: u32) -> String {
    let seconds = seconds % 86_400;
    let (h, min, sec) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    if fraction_digits == 0 {
        format!("{h:02}:{min:02}:{sec:02}")
    } else {
        format!(
            "{h:02}:{min:02}:{sec:02}.{fraction:0width$}",
            width = fraction_digits as usize
        )
    }
}

fn time_text(time: Time) -> String {
    let scale = time.scale().min(9) as u32;
    let increments = time.increments();
    let units_per_second = 10u64.pow(scale);
    let seconds = increments / units_per_second;
    let fraction = (increments % units_per_second) as u32;
    clock_text(seconds, fraction, scale)
}

fn datetime2_text(datetime: DateTime2) -> String {
    let (y, m, d) = date_parts(datetime.date().days());
    let time = time_text(datetime.time());
    format!("{y:04}-{m:02}-{d:02} {time}")
}

fn datetimeoffset_text(datetime: DateTimeOffset) -> String {
    let offset = i64::from(datetime.offset());
    let inner = datetime.datetime2();
    // The stored value is UTC; the text shows the local clock of the offset.
    let scale = inner.time().scale().min(9) as u32;
    let per_second = 10i64.pow(scale);
    let per_day = 86_400 * per_second;
    let local = inner.time().increments() as i64 + offset * 60 * per_second;
    let days = i64::from(inner.date().days()) + local.div_euclid(per_day);
    let local = local.rem_euclid(per_day) as u64;
    let (y, m, d) = date_parts(days as u32);
    let time = clock_text(
        local / per_second as u64,
        (local % per_second as u64) as u32,
        scale,
    );
    let sign = if offset < 0 { '-' } else { '+' };
    let offset = offset.abs();
    format!(
        "{y:04}-{m:02}-{d:02} {time}{sign}{:02}:{:02}",
        offset / 60,
        offset % 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to a proleptic Gregorian date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_null_parameter_is_written_in_the_statement() {
        let params = [Value::Null, Value::Int(1)];
        let written = |sql| with_null_params(sql, &params).into_owned();
        assert_eq!(
            written("UPDATE [a@P1] SET [v]]@P1] = @P1 WHERE id = @P2"),
            "UPDATE [a@P1] SET [v]]@P1] = NULL WHERE id = @P2"
        );
        assert_eq!(
            written("SELECT 'it''s @P1', @P10, @P1"),
            "SELECT 'it''s @P1', @P10, NULL"
        );
    }

    #[test]
    fn numeric_keeps_scale_and_sign() {
        assert_eq!(numeric_text(Numeric::new_with_scale(12340, 3)), "12.340");
        assert_eq!(numeric_text(Numeric::new_with_scale(-5, 2)), "-0.05");
        assert_eq!(numeric_text(Numeric::new_with_scale(7, 0)), "7");
    }

    #[test]
    fn money_is_an_exact_amount() {
        let meta = ColumnMeta::new("m", "money", ColumnKind::Text, DisplayHint::Decimal);
        let text = |v| decode_column(&ColumnData::F64(Some(v)), &meta);
        assert_eq!(text(1200.5), Value::Text("1200.5000".into()));
        assert_eq!(text(-214_748.364_8), Value::Text("-214748.3648".into()));
        assert_eq!(
            text(900_719_925_473.123_4),
            Value::Text("900719925473.1234".into())
        );
        // The server's 922337203685477.5807: no digit the client did not deliver.
        assert_eq!(
            text(922_337_203_685_477.6),
            Value::Text("922337203685477.6".into())
        );
        assert_eq!(decode_column(&ColumnData::F64(None), &meta), Value::Null);
    }

    #[test]
    fn dates_use_the_sql_server_epochs() {
        assert_eq!(date_text(Date::new(0)), "0001-01-01");
        assert_eq!(date_text(Date::new(719_162)), "1970-01-01");
        assert_eq!(date_text(Date::new(738_885)), "2024-01-01");
        assert_eq!(
            datetime_text(DateTime::new(0, 0)),
            "1900-01-01 00:00:00.000"
        );
        assert_eq!(
            datetime_text(DateTime::new(45_290, 300)),
            "2024-01-01 00:00:01.000"
        );
        assert_eq!(time_text(Time::new(36_615_000_000, 7)), "01:01:01.5000000");
    }
}
