//! Display formats for cell values (§4.3): dates, numbers, booleans, NULL, binary and JSON.
//! The grid and the value panel apply them; exports do too when the user turned that on.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use jiff::fmt::strtime::BrokenDownTime;

use crate::chunk::{Cell, ColumnMeta, DisplayHint, FloatText, hex_bytes};
use crate::settings_model::{SettingValue, setting_defs};

/// Bytes a grid cell shows before "…"; exports are not bounded.
const GRID_BYTES: usize = 32;
/// JSON up to this size is re-serialized on one line.
const COMPACT_JSON_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boolean {
    TrueFalse,
    OneZero,
    Check,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Binary {
    Hex,
    Base64,
    Utf8,
}

/// The formats in force for one connection, built from the resolved settings.
#[derive(Clone, Debug, PartialEq)]
pub struct DataFormats {
    /// Text shown for NULL.
    pub null_text: String,
    /// Format pattern of dates.
    pub date: String,
    /// Format pattern of times.
    pub time: String,
    /// Format pattern of timestamps without a time zone.
    pub timestamp: String,
    /// Format pattern of timestamps with a time zone.
    pub timestamptz: String,
    /// The grouping separator of whole numbers; empty for none.
    grouping: &'static str,
    /// Decimals of floats; `None` shows the value as it is.
    decimals: Option<usize>,
    boolean: Boolean,
    binary: Binary,
    pretty_json: bool,
    /// Exports write the formatted text.
    pub use_for_export: bool,
}

impl Default for DataFormats {
    fn default() -> Self {
        Self::from_values(|_| None)
    }
}

impl DataFormats {
    /// The formats a settings lookup describes; ids it does not answer keep their defaults.
    pub fn from_values(get: impl Fn(&str) -> Option<SettingValue>) -> Self {
        let value = |id: &str| {
            get(id).or_else(|| {
                setting_defs()
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| d.default.clone())
            })
        };
        let text = |id: &str| {
            value(id)
                .map(|v| v.as_str().to_string())
                .unwrap_or_default()
        };
        let decimals = value("formats.decimals").map_or(-1, |v| v.as_i64());
        Self {
            null_text: text("grid.null_text"),
            date: text("formats.date"),
            time: text("formats.time"),
            timestamp: text("formats.timestamp"),
            timestamptz: text("formats.timestamptz"),
            grouping: match text("formats.number_grouping").as_str() {
                "comma" => ",",
                "space" => " ",
                "underscore" => "_",
                _ => "",
            },
            decimals: usize::try_from(decimals).ok(),
            boolean: match text("formats.boolean").as_str() {
                "one_zero" => Boolean::OneZero,
                "check" => Boolean::Check,
                _ => Boolean::TrueFalse,
            },
            binary: match text("formats.binary").as_str() {
                "base64" => Binary::Base64,
                "utf8" => Binary::Utf8,
                _ => Binary::Hex,
            },
            pretty_json: text("formats.json") == "pretty",
            use_for_export: value("formats.use_for_export").is_some_and(|v| v.as_bool()),
        }
    }

    /// `true` when every cell shows exactly as the server sent it (the grid then keeps its
    /// own fast path).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// A number that changes whenever the formats do, for caches keyed by the layout.
    pub fn revision(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{self:?}").hash(&mut h);
        h.finish()
    }

    /// The cell as the grid shows it. Long binary values are cut.
    pub fn format<'a>(&self, meta: &ColumnMeta, cell: Cell<'a>) -> Cow<'a, str> {
        self.format_with(meta, cell, Some(GRID_BYTES))
    }

    /// The cell as an export writes it when [`Self::use_for_export`] is on: no cuts.
    pub fn format_export<'a>(&self, meta: &ColumnMeta, cell: Cell<'a>) -> Cow<'a, str> {
        self.format_with(meta, cell, None)
    }

    fn format_with<'a>(
        &self,
        meta: &ColumnMeta,
        cell: Cell<'a>,
        max_bytes: Option<usize>,
    ) -> Cow<'a, str> {
        if let Some(text) = zero_filled(meta, cell) {
            return Cow::Owned(text);
        }
        match cell {
            Cell::Null => Cow::Owned(self.null_text.clone()),
            Cell::Bool(b) => Cow::Borrowed(match (self.boolean, b) {
                (Boolean::TrueFalse, true) => "true",
                (Boolean::TrueFalse, false) => "false",
                (Boolean::OneZero, true) => "1",
                (Boolean::OneZero, false) => "0",
                (Boolean::Check, true) => "✓",
                (Boolean::Check, false) => "✗",
            }),
            Cell::Int(i) => Cow::Owned(group(&i.to_string(), self.grouping)),
            Cell::Float(f) => {
                let raw = match self.decimals {
                    Some(n) if f.abs() < 1e15 => format!("{f:.n$}"),
                    _ => FloatText(f).to_string(),
                };
                Cow::Owned(group(&raw, self.grouping))
            }
            Cell::Bytes(b) => Cow::Owned(self.bytes(b, max_bytes)),
            Cell::Text(s) => match meta.hint {
                DisplayHint::Temporal => self.temporal(meta, s),
                DisplayHint::Number | DisplayHint::Decimal => Cow::Owned(group(s, self.grouping)),
                DisplayHint::Json if !self.pretty_json => match compact(s) {
                    Some(c) => Cow::Owned(c),
                    None => Cow::Borrowed(s),
                },
                _ => Cow::Borrowed(s),
            },
        }
    }

    fn bytes(&self, b: &[u8], max: Option<usize>) -> String {
        let shown = &b[..max.map_or(b.len(), |m| b.len().min(m))];
        let cut = shown.len() < b.len();
        let mut out = match self.binary {
            Binary::Hex => hex_bytes(shown),
            Binary::Base64 => base64(shown),
            Binary::Utf8 => match std::str::from_utf8(shown) {
                Ok(s) => s.to_string(),
                Err(_) => hex_bytes(shown),
            },
        };
        if cut {
            let unit = if b.len() == 1 { "byte" } else { "bytes" };
            out.push_str(&format!("… ({} {unit})", b.len()));
        }
        out
    }

    fn temporal<'a>(&self, meta: &ColumnMeta, s: &'a str) -> Cow<'a, str> {
        let t = meta.type_name.to_lowercase();
        let (pattern, kind) = if t.contains("timestamptz")
            || t.contains("with time zone")
            || t.contains("with local time zone")
        {
            (&self.timestamptz, Temporal::Zoned)
        } else if t.contains("timestamp") || t.contains("datetime") {
            (&self.timestamp, Temporal::DateTime)
        } else if t.contains("date") {
            (&self.date, Temporal::Date)
        } else if t.contains("time") {
            (&self.time, Temporal::Time)
        } else {
            return Cow::Borrowed(s);
        };
        if pattern.is_empty() {
            return Cow::Borrowed(s);
        }
        match kind.reformat(s.trim(), pattern) {
            Some(text) => Cow::Owned(text),
            None => Cow::Borrowed(s),
        }
    }
}

/// What is wrong with the pattern of the setting `id`: a code that a date (or a time) has no
/// value for is written as it is, which is seldom what was meant. `None` when it is right.
pub fn pattern_problem(id: &str, pattern: &str) -> Option<String> {
    let at = jiff::civil::date(2026, 10, 25).at(14, 35, 20, 0);
    let (value, noun) = match id {
        "formats.date" => (BrokenDownTime::from(at.date()), "a date"),
        "formats.time" => (BrokenDownTime::from(at.time()), "a time"),
        "formats.timestamp" => (BrokenDownTime::from(at), "a timestamp"),
        "formats.timestamptz" => {
            let zoned = at.to_zoned(jiff::tz::TimeZone::UTC).ok()?;
            (BrokenDownTime::from(&zoned), "a timestamp with a zone")
        }
        _ => return None,
    };
    let mut rest = pattern;
    while let Some(start) = rest.find('%') {
        // Flags, a width and colons come before the letter: `%-d`, `%3N`, `%:z`.
        let code = &rest[start..];
        let end = code[1..]
            .find(|c: char| !matches!(c, '-' | '_' | '^' | '#' | ':' | '.' | '0'..='9'))
            .and_then(|i| Some(1 + i + code[1 + i..].chars().next()?.len_utf8()));
        let Some(end) = end else {
            return Some(format!("\"{code}\" is not complete."));
        };
        let code = &code[..end];
        if value.to_string(code).is_err() {
            return Some(format!(
                "\"{code}\" means nothing in {noun}: it is shown as it is."
            ));
        }
        rest = &rest[start + end..];
    }
    None
}

#[derive(Clone, Copy)]
enum Temporal {
    Date,
    Time,
    DateTime,
    Zoned,
}

impl Temporal {
    /// `None` when `s` does not parse or the pattern is invalid: the caller shows `s`.
    fn reformat(self, s: &str, pattern: &str) -> Option<String> {
        use std::fmt::Write;
        let mut out = String::new();
        match self {
            Self::Date => write!(
                out,
                "{}",
                jiff::civil::Date::from_str(s).ok()?.strftime(pattern)
            ),
            Self::Time => write!(
                out,
                "{}",
                jiff::civil::Time::from_str(s).ok()?.strftime(pattern)
            ),
            Self::DateTime => {
                write!(
                    out,
                    "{}",
                    jiff::civil::DateTime::from_str(s).ok()?.strftime(pattern)
                )
            }
            Self::Zoned => {
                write!(
                    out,
                    "{}",
                    jiff::Timestamp::from_str(s).ok()?.strftime(pattern)
                )
            }
        }
        .ok()?;
        Some(out)
    }
}

fn compact(s: &str) -> Option<String> {
    (s.len() <= COMPACT_JSON_BYTES && s.contains(['\n', '\r']))
        .then(|| crate::encode::compact_json(s))
        .flatten()
}

/// A whole number of a type whose zeros count (MySQL's `int(6) unsigned zerofill` and
/// `year`), with all its digits: it is a code, so it is not grouped. `None` for the others.
pub fn zero_filled(meta: &ColumnMeta, cell: Cell<'_>) -> Option<String> {
    let digits = if meta.type_name == "year" {
        4
    } else {
        let width = meta.type_name.strip_suffix(" zerofill")?;
        width.split_once('(')?.1.split_once(')')?.0.parse().ok()?
    };
    match cell {
        Cell::Int(i) => Some(format!("{i:0digits$}")),
        Cell::Text(s) => Some(format!("{s:0>digits$}")),
        _ => None,
    }
}

/// Inserts `sep` between the thousands of the integer part of `s` (`-1234.50` → `-1,234.50`).
/// Text that is not a plain number is returned as it is.
pub(crate) fn group(s: &str, sep: &str) -> String {
    if sep.is_empty() {
        return s.to_string();
    }
    let (sign, rest) = match s.strip_prefix('-') {
        Some(r) => ("-", r),
        None => ("", s),
    };
    let (int, frac) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if int.is_empty()
        || !int.bytes().all(|b| b.is_ascii_digit())
        || frac.is_some_and(|f| !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + int.len() / 3 * sep.len());
    out.push_str(sign);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push_str(sep);
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    out
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::ColumnKind;

    fn meta(type_name: &str, kind: ColumnKind, hint: DisplayHint) -> ColumnMeta {
        ColumnMeta::new("c", type_name, kind, hint)
    }

    fn formats(pairs: &[(&str, SettingValue)]) -> DataFormats {
        DataFormats::from_values(|id| pairs.iter().find(|(k, _)| *k == id).map(|(_, v)| v.clone()))
    }

    #[test]
    fn a_wrong_pattern_is_explained() {
        for (id, right) in [
            ("formats.date", "%d/%m/%Y, %A %-d %b '%y 100%%"),
            ("formats.time", "%H:%M:%S.%3f %I %p"),
            ("formats.timestamp", "%Y-%m-%d %H:%M:%S%.f"),
            ("formats.timestamptz", "%Y-%m-%d %H:%M:%S %:z %Z"),
            ("formats.date", ""),
            ("grid.null_text", "%Q"),
        ] {
            assert_eq!(pattern_problem(id, right), None, "{id} {right}");
        }
        for (id, wrong, code) in [
            ("formats.date", "%d %Q", "%Q"),
            ("formats.date", "%d %H", "%H"),
            ("formats.time", "%Y", "%Y"),
            ("formats.timestamp", "%H%", "%"),
        ] {
            let said = pattern_problem(id, wrong).unwrap_or_default();
            assert!(
                said.starts_with(&format!("\"{code}\"")),
                "{id} {wrong}: {said}"
            );
        }
    }

    fn text(s: &str) -> SettingValue {
        SettingValue::Text(s.into())
    }

    fn choice(s: &str) -> SettingValue {
        SettingValue::Choice(s.into())
    }

    #[test]
    fn defaults_change_nothing() {
        let f = DataFormats::default();
        assert!(f.is_default());
        let ts = meta("timestamp", ColumnKind::Text, DisplayHint::Temporal);
        assert_eq!(
            f.format(&ts, Cell::Text("2024-03-05 10:11:12")),
            "2024-03-05 10:11:12"
        );
        let int = meta("int", ColumnKind::Int, DisplayHint::Number);
        assert_eq!(f.format(&int, Cell::Int(1234567)), "1234567");
        assert_eq!(f.format(&int, Cell::Null), "NULL");
        assert_eq!(f.format(&int, Cell::Float(1.5)), "1.5");
        let b = meta("bytea", ColumnKind::Bytes, DisplayHint::Binary);
        assert_eq!(f.format(&b, Cell::Bytes(&[1, 2])), "0x0102");
    }

    #[test]
    fn formats_per_type() {
        let f = formats(&[
            ("formats.timestamp", text("%d/%m/%Y %H:%M")),
            ("formats.date", text("%d.%m.%Y")),
            ("formats.time", text("%H:%M")),
            ("formats.timestamptz", text("%Y-%m-%d %H:%M %:z")),
            ("formats.number_grouping", choice("comma")),
            ("formats.decimals", SettingValue::Int(2)),
            ("formats.boolean", choice("check")),
            ("formats.binary", choice("base64")),
            ("grid.null_text", text("∅")),
        ]);
        let temporal = |t: &str| meta(t, ColumnKind::Text, DisplayHint::Temporal);
        assert_eq!(
            f.format(&temporal("timestamp"), Cell::Text("2024-03-05 10:11:12")),
            "05/03/2024 10:11"
        );
        assert_eq!(
            f.format(&temporal("datetime"), Cell::Text("2024-03-05T10:11:12.5")),
            "05/03/2024 10:11"
        );
        assert_eq!(
            f.format(&temporal("date"), Cell::Text("2024-03-05")),
            "05.03.2024"
        );
        assert_eq!(f.format(&temporal("time"), Cell::Text("10:11:12")), "10:11");
        assert_eq!(
            f.format(
                &temporal("timestamptz"),
                Cell::Text("2024-03-05 10:11:12+02")
            ),
            "2024-03-05 08:11 +00:00"
        );
        // A value that does not parse, or a type the formats do not know, stays as it is.
        assert_eq!(
            f.format(&temporal("date"), Cell::Text("infinity")),
            "infinity"
        );
        assert_eq!(
            f.format(&temporal("interval"), Cell::Text("1 day")),
            "1 day"
        );

        let int = meta("int", ColumnKind::Int, DisplayHint::Number);
        assert_eq!(f.format(&int, Cell::Int(1234567)), "1,234,567");
        assert_eq!(f.format(&int, Cell::Int(-999)), "-999");
        assert_eq!(f.format(&int, Cell::Int(-1000)), "-1,000");
        assert_eq!(f.format(&int, Cell::Float(1234.5)), "1,234.50");
        let dec = meta("numeric", ColumnKind::Text, DisplayHint::Decimal);
        assert_eq!(f.format(&dec, Cell::Text("1234567.8900")), "1,234,567.8900");
        assert_eq!(f.format(&dec, Cell::Text("NaN")), "NaN");
        // Large integers carried as text (DuckDB HUGEINT) are numbers too.
        let huge = meta("hugeint", ColumnKind::Text, DisplayHint::Number);
        assert_eq!(f.format(&huge, Cell::Text("1234567")), "1,234,567");
        assert_eq!(f.format(&huge, Cell::Text("-1234")), "-1,234");
        assert_eq!(f.format(&huge, Cell::Text("not a number")), "not a number");
        let boolean = meta("bool", ColumnKind::Bool, DisplayHint::Plain);
        assert_eq!(f.format(&boolean, Cell::Bool(true)), "✓");
        assert_eq!(f.format(&boolean, Cell::Bool(false)), "✗");
        assert_eq!(f.format(&boolean, Cell::Null), "∅");
        let bytes = meta("bytea", ColumnKind::Bytes, DisplayHint::Binary);
        assert_eq!(f.format(&bytes, Cell::Bytes(b"Man")), "TWFu");
        assert_eq!(f.format(&bytes, Cell::Bytes(b"Ma")), "TWE=");
        assert_eq!(f.format(&bytes, Cell::Bytes(b"M")), "TQ==");
        assert_eq!(f.format(&bytes, Cell::Bytes(b"")), "");
    }

    #[test]
    fn timestamps_without_a_time_zone_use_the_timestamp_format() {
        // PostgreSQL names the type "timestamp without time zone": the "timestamp with"
        // substring must not route it to the zoned formatter, which cannot parse a naive
        // value and would leave the configured format unused.
        let f = formats(&[
            ("formats.timestamp", text("%d/%m/%Y %H:%M")),
            ("formats.timestamptz", text("%Y-%m-%d %H:%M %:z")),
        ]);
        let naive = meta(
            "timestamp without time zone",
            ColumnKind::Text,
            DisplayHint::Temporal,
        );
        assert_eq!(
            f.format(&naive, Cell::Text("2024-03-05 10:11:12")),
            "05/03/2024 10:11"
        );
    }

    #[test]
    fn boolean_and_binary_variants() {
        let b = meta("bool", ColumnKind::Bool, DisplayHint::Plain);
        let one = formats(&[("formats.boolean", choice("one_zero"))]);
        assert_eq!(one.format(&b, Cell::Bool(true)), "1");
        assert_eq!(one.format(&b, Cell::Bool(false)), "0");
        let bytes = meta("bytea", ColumnKind::Bytes, DisplayHint::Binary);
        let utf8 = formats(&[("formats.binary", choice("utf8"))]);
        assert_eq!(
            utf8.format(&bytes, Cell::Bytes("héllo".as_bytes())),
            "héllo"
        );
        assert_eq!(utf8.format(&bytes, Cell::Bytes(&[0xff, 0xfe])), "0xfffe");
    }

    #[test]
    fn long_binary_is_cut_in_the_grid_but_not_in_exports() {
        let f = DataFormats::default();
        let bytes = meta("bytea", ColumnKind::Bytes, DisplayHint::Binary);
        let blob = vec![7u8; 100];
        let grid = f.format(&bytes, Cell::Bytes(&blob));
        assert!(grid.ends_with("… (100 bytes)"), "{grid}");
        assert_eq!(f.format_export(&bytes, Cell::Bytes(&blob)).len(), 2 + 200);
    }

    #[test]
    fn json_compacts_unless_pretty() {
        let json = meta("jsonb", ColumnKind::Text, DisplayHint::Json);
        let raw = "{\n  \"a\": 1\n}";
        assert_eq!(
            DataFormats::default().format(&json, Cell::Text(raw)),
            "{\"a\":1}"
        );
        let pretty = formats(&[("formats.json", choice("pretty"))]);
        assert_eq!(pretty.format(&json, Cell::Text(raw)), raw);
    }

    #[test]
    fn revision_follows_the_formats() {
        let a = DataFormats::default();
        let b = formats(&[("formats.boolean", choice("check"))]);
        assert_ne!(a.revision(), b.revision());
        assert_eq!(a.revision(), DataFormats::default().revision());
        assert!(!b.is_default());
    }

    #[test]
    fn a_zero_filled_number_keeps_its_zeros() {
        let f = DataFormats {
            grouping: ",",
            ..Default::default()
        };
        let show = |type_name: &str, kind, cell| {
            f.format(&meta(type_name, kind, DisplayHint::Plain), cell)
                .into_owned()
        };
        let int = |type_name, n| show(type_name, ColumnKind::Int, Cell::Int(n));
        assert_eq!(int("int(8) unsigned zerofill", 1234), "00001234");
        assert_eq!(int("int(3) unsigned zerofill", 12345), "12345");
        assert_eq!(int("year", 0), "0000");
        assert_eq!(int("year", 2024), "2024");
        assert_eq!(int("int unsigned", 1234), "1,234");
        let big = meta(
            "bigint(20) unsigned zerofill",
            ColumnKind::Text,
            DisplayHint::Decimal,
        );
        assert_eq!(f.format(&big, Cell::Text("7")), format!("{:020}", 7));
        assert_eq!(f.format(&big, Cell::Null), "NULL");
    }
}
