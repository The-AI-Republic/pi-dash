//! Shared scalar field parsing kernel: DRF field rules and messages.
//!
//! One home for the scalar parsing the frontend field passes share:
//! Python number rendering, DRF `CharField` / `IntegerField` /
//! `FloatField` / `BooleanField` / `DateField` / `DateTimeField` /
//! `ChoiceField` conversion, UUID PK parsing, and the per-field patch
//! wrapper. Frontend adapters keep their own wire shapes and error
//! rendering; this module owns only scalar rules and message texts.

use chrono::{DateTime, NaiveDate, TimeZone as _, Utc};
use chrono_tz::Tz;
use serde_json::Value;
use uuid::Uuid;

use pidash_compat::py::py_strip;

/// CPython `type(data).__name__` for the non-dict / non-list messages.
pub fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "int"
            } else if number.is_f64() {
                "float"
            } else {
                // Arbitrary-precision integers past `u64` (the `preserve_order`
                // + `arbitrary_precision` build): still Python `int`s.
                "int"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Minimal CPython `str()` for error interpolation (`ChoiceField` misses,
/// UUID `"..." is not a valid UUID`): strings verbatim, numbers via
/// [`python_number_str`], `True`/`False`/`None`, composites via CPython
/// `repr` (single quotes, `True`/`False`/`None`, insertion order).
pub fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(number) => python_number_str(number),
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(py_repr_quoted).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(key, item)| {
                    format!(
                        "{}: {}",
                        py_repr_quoted(&Value::String(key.clone())),
                        py_repr_quoted(item)
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

/// CPython `repr()` of one value (see [`py_repr`]): strings single-quoted
/// with backslash/`'` escapes, everything else like [`py_repr`].
pub fn py_repr_quoted(value: &Value) -> String {
    match value {
        Value::String(text) => {
            // CPython picks single quotes unless the string holds one (then
            // double, escaping embedded doubles). Non-printables escape as
            // `\x..`/`\u....`; keep the common arms exact.
            let mut escaped = String::with_capacity(text.len() + 2);
            for ch in text.chars() {
                match ch {
                    '\\' => escaped.push_str("\\\\"),
                    '\n' => escaped.push_str("\\n"),
                    '\r' => escaped.push_str("\\r"),
                    '\t' => escaped.push_str("\\t"),
                    c if c.is_control() => {
                        let code = c as u32;
                        if code <= 0xff {
                            escaped.push_str(&format!("\\x{code:02x}"));
                        } else if code <= 0xffff {
                            escaped.push_str(&format!("\\u{code:04x}"));
                        } else {
                            escaped.push_str(&format!("\\U{code:08x}"));
                        }
                    }
                    c => escaped.push(c),
                }
            }
            if !text.contains('\'') || text.contains('"') && !text.contains('\'') {
                format!("'{escaped}'")
            } else if !text.contains('"') {
                format!("\"{}\"", escaped.replace('"', "\\\""))
            } else {
                format!("'{}'", escaped.replace('\'', "\\'"))
            }
        }
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(py_repr_quoted).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(key, item)| {
                    format!(
                        "{}: {}",
                        py_repr_quoted(&Value::String(key.clone())),
                        py_repr_quoted(item)
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        _ => py_repr(value),
    }
}

/// DRF `CharField` failure messages, in check order: blank → null →
/// invalid → max_length → null-characters (`fields.py` `CharField`,
/// `ProhibitNullCharactersValidator`). `stripped` reports whether the blank
/// arm trims (every model `CharField`/`TextField` here trims).
pub fn char_field_errors(
    value: &Value,
    allow_blank: bool,
    allow_null: bool,
    max_length: Option<usize>,
) -> Vec<String> {
    // `run_validation` tests blank before the null arm
    // (`data == '' or (trim_whitespace and str(data).strip() == '')`).
    if let Value::String(text) = value {
        if (text.is_empty() || py_strip(text).is_empty()) && !allow_blank {
            return vec!["This field may not be blank.".to_owned()];
        }
    } else if value.is_null() {
        if !allow_null {
            return vec!["This field may not be null.".to_owned()];
        }
        return Vec::new();
    }
    match value {
        Value::String(text) => {
            let stripped = py_strip(text);
            // `run_validators` extends ONE list across all validators, in
            // append order: `MaxLengthValidator` before
            // `ProhibitNullCharactersValidator`.
            let mut out = Vec::new();
            if let Some(max) = max_length {
                // `MaxLengthValidator`: `len()` counts code points.
                if stripped.chars().count() > max {
                    out.push(format!(
                        "Ensure this field has no more than {max} characters."
                    ));
                }
            }
            if stripped.contains('\0') {
                out.push("Null characters are not allowed.".to_owned());
            }
            out
        }
        Value::Bool(_) => vec!["Not a valid string.".to_owned()],
        Value::Number(number) => {
            let text = python_number_str(number);
            if let Some(max) = max_length {
                if text.chars().count() > max {
                    return vec![format!(
                        "Ensure this field has no more than {max} characters."
                    )];
                }
            }
            Vec::new()
        }
        _ => vec!["Not a valid string.".to_owned()],
    }
}

/// The `CharField` blank/null/invalid arms only (no validators): for
/// fields with model validators, which run before `MaxLengthValidator`.
pub fn char_shape_errors(value: &Value, allow_blank: bool, allow_null: bool) -> Vec<String> {
    if let Value::String(text) = value {
        if (text.is_empty() || py_strip(text).is_empty()) && !allow_blank {
            return vec!["This field may not be blank.".to_owned()];
        }
        return Vec::new();
    }
    if value.is_null() {
        if !allow_null {
            return vec!["This field may not be null.".to_owned()];
        }
        return Vec::new();
    }
    match value {
        Value::Number(_) => Vec::new(),
        _ => vec!["Not a valid string.".to_owned()],
    }
}

/// Coerce a validated string input (`str(data)` + strip; numbers stringify).
pub fn char_field_value(value: &Value) -> String {
    match value {
        Value::String(text) => py_strip(text).to_owned(),
        Value::Number(number) => python_number_str(number),
        _ => String::new(),
    }
}

/// Parse a JSON value the way `int(re_decimal.sub('', str(data)))` does
/// (`IntegerField.to_internal_value`, `fields.py:910-918`): an optional
/// `.0*` + whitespace suffix is stripped, then Python `int()` runs
/// (whitespace, sign, digits with single underscores between digits).
/// Returns the unbounded value; out-of-`i64` magnitudes saturate (the
/// min/max arms keep their verdicts; `sequence_id` carries its own
/// overflow flag for the save-time 500).
pub fn parse_drf_int(value: &Value) -> Result<i64, &'static str> {
    parse_drf_int_full(value).map(|(number, _)| number)
}

/// [`parse_drf_int`] plus the save-time overflow flag: true when the
/// validated magnitude exceeds `i64` (Python validates it fine; the
/// `int4` column raises at save → 500).
pub fn parse_drf_int_full(value: &Value) -> Result<(i64, bool), &'static str> {
    const MAX_STRING_LENGTH: usize = 1000;
    if let Value::String(text) = value {
        if text.len() > MAX_STRING_LENGTH {
            return Err("String value too large.");
        }
    }
    let text: String = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => python_number_str(number),
        _ => return Err("A valid integer is required."),
    };
    // `re_decimal = re.compile(r'\.0*\s*$')`: only a trailing `.0*`
    // suffix strips (the `$` anchors; `re.sub` scans but only the last
    // dot can match to the end).
    let mut core = text.as_str();
    if let Some(dot) = core.rfind('.') {
        let (head, tail) = core.split_at(dot);
        let tail = &tail[1..];
        let mut zeros = tail;
        while zeros.starts_with('0') {
            zeros = &zeros[1..];
        }
        if py_strip(zeros).is_empty() {
            core = head;
        }
    }
    let number = parse_python_int(core).ok_or("A valid integer is required.")?;
    Ok((number, python_int_overflows_i64(core)))
}

/// Python `int(text, 10)`: surrounding whitespace, an optional sign, then
/// digits with single `_` separators between digits only. Saturates past
/// `i64` (see [`parse_drf_int`]).
pub fn parse_python_int(text: &str) -> Option<i64> {
    // `int()` strips exactly `str.strip()`.
    let text = py_strip(text);
    let (negative, digits) = match text.strip_prefix(['+', '-']) {
        Some(rest) => (text.starts_with('-'), rest),
        None => (false, text),
    };
    if digits.is_empty() {
        return None;
    }
    // Single underscores between digits only (`int('1__0')` fails).
    let mut cleaned = String::with_capacity(digits.len());
    let mut prev_underscore = true;
    for ch in digits.chars() {
        if ch == '_' {
            if prev_underscore {
                return None;
            }
            prev_underscore = true;
            continue;
        }
        if !ch.is_ascii_digit() {
            return None;
        }
        prev_underscore = false;
        cleaned.push(ch);
    }
    if prev_underscore {
        return None;
    }
    let magnitude: i128 = cleaned.parse().ok()?;
    let signed = if negative { -magnitude } else { magnitude };
    Some(signed.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

/// Whether `parse_python_int` saturated (the magnitude exceeds `i64`):
/// the save-time overflow arm for `sequence_id`.
pub fn python_int_overflows_i64(text: &str) -> bool {
    let text = py_strip(text);
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let cleaned: String = digits.chars().filter(|ch| *ch != '_').collect();
    let trimmed = cleaned.trim_start_matches('0');
    if trimmed.len() > 19 {
        return true;
    }
    if trimmed.len() < 19 {
        return false;
    }
    if text.starts_with('-') {
        trimmed > "9223372036854775808"
    } else {
        trimmed > "9223372036854775807"
    }
}

/// Parse a JSON value the way `float(data)` does
/// (`FloatField.to_internal_value`, `fields.py:947-957`). Gigantic ints
/// overflow (`OverflowError`); `inf`/`nan` spellings are valid (the render
/// layer 500s them, per the S1 contract).
pub fn parse_drf_float(value: &Value) -> Result<f64, &'static str> {
    const MAX_STRING_LENGTH: usize = 1000;
    match value {
        Value::Bool(true) => Ok(1.0),
        Value::Bool(false) => Ok(0.0),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Ok(int as f64);
            }
            if let Some(uint) = number.as_u64() {
                return Ok(uint as f64);
            }
            if number.is_f64() {
                // JSON `1e999` parses to inf in Python too — valid here.
                return Ok(number.as_f64().unwrap_or(f64::NAN));
            }
            // Arbitrary-precision integers past `u64`: `float()` overflows
            // past `f64::MAX`, else converts.
            let raw = number.to_string();
            match raw.parse::<f64>() {
                Ok(finite) if finite.is_finite() => Ok(finite),
                _ => Err("Integer value too large to convert to float"),
            }
        }
        Value::String(text) => {
            if text.len() > MAX_STRING_LENGTH {
                return Err("String value too large.");
            }
            parse_python_float(text).ok_or("A valid number is required.")
        }
        _ => Err("A valid number is required."),
    }
}

/// Python `float(text)`: whitespace, sign, digits with underscores,
/// fractions, exponents, `inf`/`infinity`/`nan` in any case.
pub fn parse_python_float(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let lowered = text.to_ascii_lowercase();
    for special in ["inf", "infinity", "nan"] {
        if lowered == special
            || lowered == format!("+{special}")
            || lowered == format!("-{special}")
        {
            let negative = lowered.starts_with('-');
            return Some(match special {
                "nan" => f64::NAN,
                _ if negative => f64::NEG_INFINITY,
                _ => f64::INFINITY,
            });
        }
    }
    // Underscores between digits/around the point only; Rust parses the rest.
    let mut cleaned = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let ch = bytes[index] as char;
        if ch == '_' {
            let prev = index.checked_sub(1).map(|i| bytes[i] as char);
            let next = bytes.get(index + 1).map(|b| *b as char);
            let ok_prev = matches!(prev, Some(c) if c.is_ascii_digit() || c == '.');
            let ok_next = matches!(next, Some(c) if c.is_ascii_digit() || c == '.');
            if !(ok_prev && ok_next) {
                return None;
            }
            index += 1;
            continue;
        }
        cleaned.push(ch);
        index += 1;
    }
    cleaned.parse::<f64>().ok()
}

/// Parse a JSON value the way `BooleanField.to_internal_value` does
/// (`fields.py:700-707`): the exact `TRUE_VALUES` / `FALSE_VALUES` sets
/// (note `0.0` is false but `1.0` is invalid, and `1`/`0` are ints only).
pub fn parse_drf_bool(value: &Value) -> Result<bool, &'static str> {
    const INVALID: &str = "Must be a valid boolean.";
    match value {
        Value::Bool(flag) => Ok(*flag),
        Value::Number(number) => {
            if number.as_i64() == Some(1) {
                return Ok(true);
            }
            if number.as_i64() == Some(0) {
                return Ok(false);
            }
            if number.as_f64() == Some(0.0) {
                return Ok(false);
            }
            Err(INVALID)
        }
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "t" | "y" | "yes" | "true" | "on" | "1" => Ok(true),
            "f" | "n" | "no" | "false" | "off" | "0" => Ok(false),
            _ => Err(INVALID),
        },
        _ => Err(INVALID),
    }
}

// ---------------------------------------------------------------------------
// DRF date / datetime / choice / pk fields
// ---------------------------------------------------------------------------

/// `DateField` invalid message (`fields.py:1219` over
/// `DATE_INPUT_FORMATS = [iso-8601]`).
pub const DATE_INVALID_MESSAGE: &str =
    "Date has wrong format. Use one of these formats instead: YYYY-MM-DD.";
/// `DateTimeField` invalid message (`fields.py:1129` over
/// `DATETIME_INPUT_FORMATS = [iso-8601]`).
pub const DATETIME_INVALID_MESSAGE: &str =
    "Datetime has wrong format. Use one of these formats instead: YYYY-MM-DDThh:mm[:ss[.uuuuuu]][+HH:MM|-HH:MM|Z].";

/// Parse a JSON value the way `DateField.to_internal_value` does
/// (`fields.py:1231-1258`): `parse_date` (fromisoformat, then the
/// `date_re` fallback) or the invalid message. Non-strings always miss
/// (`TypeError` suppressed).
pub fn parse_drf_date(value: &Value) -> Result<NaiveDate, &'static str> {
    match value {
        Value::String(text) => parse_django_date(text).ok_or(DATE_INVALID_MESSAGE),
        _ => Err(DATE_INVALID_MESSAGE),
    }
}

/// `django.utils.dateparse.parse_date` (Django 4.2.30, `dateparse.py:67-78`):
/// `date.fromisoformat` first (extended, basic, ordinal and week dates),
/// then the `date_re` fallback (`YYYY-M-D`, 1-2 digit month/day). Well
/// formatted but impossible (month 13, Feb 30, year 0) is `None` too.
pub fn parse_django_date(text: &str) -> Option<NaiveDate> {
    fromisodate(text).or_else(|| date_re_fallback(text))
}

/// Python 3.12 `date.fromisoformat`: the four spellings, strictly.
pub fn fromisodate(text: &str) -> Option<NaiveDate> {
    let bytes = text.as_bytes();
    // Extended `YYYY-MM-DD`.
    if bytes.len() == 10 && bytes[4] == b'-' && bytes[7] == b'-' {
        let year: i32 = text[0..4].parse().ok()?;
        let month: u32 = text[5..7].parse().ok()?;
        let day: u32 = text[8..10].parse().ok()?;
        return NaiveDate::from_ymd_opt(year, month, day);
    }
    // Basic `YYYYMMDD`.
    if bytes.len() == 8 && bytes.iter().all(|b| b.is_ascii_digit()) {
        let year: i32 = text[0..4].parse().ok()?;
        let month: u32 = text[4..6].parse().ok()?;
        let day: u32 = text[6..8].parse().ok()?;
        return NaiveDate::from_ymd_opt(year, month, day);
    }
    // Ordinal `YYYY-DDD` / `YYYYDDD`.
    if bytes.len() >= 7 && bytes[0..4].iter().all(|b| b.is_ascii_digit()) && bytes[4] != b'W' {
        let rest = &text[4..];
        if let Some(ordinal) = ordinal_day(rest) {
            let year: i32 = text[0..4].parse().ok()?;
            return NaiveDate::from_yo_opt(year, ordinal);
        }
    }
    // Week `YYYY-Www-D` / `YYYYWwwD` (dash-consistent spellings only).
    isoweek_date(text)
}

/// The ordinal day of a `YYYY-DDD` / `YYYYDDD` tail, if well formed.
pub fn ordinal_day(rest: &str) -> Option<u32> {
    if let Some(day) = rest.strip_prefix('-') {
        if day.len() == 3 && day.bytes().all(|b| b.is_ascii_digit()) {
            return day.parse().ok();
        }
        return None;
    }
    if rest.len() == 3 && rest.bytes().all(|b| b.is_ascii_digit()) {
        return rest.parse().ok();
    }
    None
}

/// Python 3.12 week-date `fromisoformat`: `YYYY-Www-D` or `YYYYWwwD`.
pub fn isoweek_date(text: &str) -> Option<NaiveDate> {
    let bytes = text.as_bytes();
    let (year, week, weekday) =
        if bytes.len() == 10 && bytes[4] == b'-' && bytes[5] == b'W' && bytes[8] == b'-' {
            (
                text[0..4].parse::<i32>().ok()?,
                text[6..8].parse::<u32>().ok()?,
                text[9..10].parse::<u32>().ok()?,
            )
        } else if bytes.len() == 8
            && bytes[0..4].iter().all(|b| b.is_ascii_digit())
            && bytes[4] == b'W'
        {
            (
                text[0..4].parse::<i32>().ok()?,
                text[5..7].parse::<u32>().ok()?,
                text[7..8].parse::<u32>().ok()?,
            )
        } else {
            return None;
        };
    let weekday = chrono::Weekday::try_from(u8::try_from(weekday.saturating_sub(1)).ok()?).ok()?;
    NaiveDate::from_isoywd_opt(year, week, weekday)
}

/// The `date_re` fallback (`dateparse.py:13,76-78`):
/// `^\d{4}-\d{1,2}-\d{1,2}$` then the constructor (which rejects
/// impossible dates and year 0).
pub fn date_re_fallback(text: &str) -> Option<NaiveDate> {
    let mut parts = text.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !(1..=2).contains(&month.len()) || !month.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !(1..=2).contains(&day.len()) || !day.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    NaiveDate::from_ymd_opt(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)
}

/// Parse a JSON value the way `DateTimeField.to_internal_value` +
/// `enforce_timezone` do (`fields.py:1145-1190`): `parse_datetime`, then
/// naive inputs take the request timezone (`USE_TZ`, the activated user
/// zone) and aware inputs keep their instant. Returns the UTC instant.
pub fn parse_drf_datetime(value: &Value, tz: &Tz, tz_name: &str) -> Result<DateTime<Utc>, String> {
    let text = match value {
        Value::String(text) => text.as_str(),
        _ => return Err(DATETIME_INVALID_MESSAGE.to_owned()),
    };
    let parsed = pidash_compat::datetime::parse_django_datetime(text)
        .ok_or_else(|| DATETIME_INVALID_MESSAGE.to_owned())?;
    if let Some(offset_micros) = parsed.offset_micros {
        let utc = parsed.naive - chrono::Duration::microseconds(offset_micros);
        return Ok(chrono::DateTime::<Utc>::from_naive_utc_and_offset(utc, Utc));
    }
    // Naive: `make_aware` in the request zone. Gaps answer the
    // `make_aware` message; folds take the earlier side (fold=0).
    match tz.from_local_datetime(&parsed.naive) {
        chrono::LocalResult::Single(aware) => Ok(aware.with_timezone(&Utc)),
        chrono::LocalResult::Ambiguous(first, _) => Ok(first.with_timezone(&Utc)),
        chrono::LocalResult::None => {
            Err(format!("Invalid datetime for the timezone \"{tz_name}\"."))
        }
    }
}

/// Parse a JSON value the way `ChoiceField.to_internal_value` does
/// (`fields.py:1400-1408`): `str(data)` must be a choice key. The caller
/// handles `""` first (`allow_blank` returns it verbatim). The miss
/// message echoes the raw input (`"{input}" is not a valid choice.`).
pub fn parse_drf_choice<'a>(value: &Value, choices: &[&'a str]) -> Result<&'a str, String> {
    let key = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => python_number_str(number),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Null => "None".to_owned(),
        Value::Array(_) | Value::Object(_) => py_repr(value),
    };
    match choices.iter().find(|choice| **choice == key) {
        Some(choice) => Ok(*choice),
        None => Err(format!("\"{key}\" is not a valid choice.")),
    }
}

/// `uuid.UUID(value)` for the `hex`/`int` input forms
/// (`django/db/models/fields/__init__.py:2684-2691`): braces, `urn:uuid:`
/// prefixes and hyphens-anywhere strip, then 32 hex chars; ints take the
/// `int=` form (negative or >2¹²⁸ fails). Anything else fails exactly like
/// Django's `ValidationError` arm.
#[allow(clippy::result_unit_err)] // legacy callers only test success/failure
pub fn parse_uuid_input(value: &Value) -> Result<Uuid, ()> {
    match value {
        Value::String(text) => parse_uuid_hex(text).ok_or(()),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                if int < 0 {
                    return Err(());
                }
                return Ok(Uuid::from_u128(int as u128));
            }
            if let Some(uint) = number.as_u64() {
                return Ok(Uuid::from_u128(u128::from(uint)));
            }
            // Arbitrary-precision integers: the `int=` form up to 2¹²⁸-1.
            if !number.is_f64() {
                if let Ok(big) = number.to_string().parse::<u128>() {
                    return Ok(Uuid::from_u128(big));
                }
            }
            Err(())
        }
        _ => Err(()),
    }
}

/// The `hex` form of `uuid.UUID` (CPython 3.12 `uuid.py`): every `urn:`
/// and `uuid:` substring is removed (case-sensitive), brace characters
/// strip from both ends, hyphens strip anywhere, then exactly 32 hex
/// digits (case-insensitive) must remain. No whitespace stripping.
pub fn parse_uuid_hex(text: &str) -> Option<Uuid> {
    let mut hex = text.replace("urn:", "").replace("uuid:", "");
    hex = hex
        .trim_matches(|ch| ch == '{' || ch == '}')
        .replace('-', "");
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Uuid::parse_str(&hex).ok()
}

/// Django's `“%(value)s” is not a valid UUID.` field message for a PK
/// input that fails `to_python` (fancy quotes verbatim).
pub fn invalid_uuid_message(value: &Value) -> String {
    match value {
        Value::String(text) => format!("\u{201c}{text}\u{201d} is not a valid UUID."),
        _ => format!("\u{201c}{}\u{201d} is not a valid UUID.", py_repr(value)),
    }
}

/// The parsed shape of one field before existence probing: either a value
/// (possibly with queued probes) or immediate messages.
#[derive(Debug)]
pub enum FieldParse<T> {
    Absent,
    Value(T),
    Errors(Vec<String>),
}

/// Parse an optional integer with optional min/max validators
/// (`point`: nullable; `complexity_score`: non-nullable). Form `''` on
/// the nullable field coerces to the null arm; non-nullables never see
/// `''` (`skip_blank_fields` drops it first).
pub fn parse_optional_int(
    value: Option<&Value>,
    from_form: bool,
    allow_null: bool,
    min_max: Option<(i64, i64)>,
) -> FieldParse<Option<i64>> {
    match value {
        None => FieldParse::Absent,
        Some(value) => {
            if value.is_null() {
                if !allow_null {
                    return FieldParse::Errors(vec!["This field may not be null.".to_owned()]);
                }
                return FieldParse::Value(None);
            }
            if from_form && value == &Value::String(String::new()) {
                debug_assert!(allow_null);
                return FieldParse::Value(None);
            }
            match parse_drf_int(value) {
                Ok(number) => {
                    if let Some((min, max)) = min_max {
                        if number < min {
                            return FieldParse::Errors(vec![format!(
                                "Ensure this value is greater than or equal to {min}."
                            )]);
                        }
                        if number > max {
                            return FieldParse::Errors(vec![format!(
                                "Ensure this value is less than or equal to {max}."
                            )]);
                        }
                    }
                    FieldParse::Value(Some(number))
                }
                Err(message) => FieldParse::Errors(vec![message.to_owned()]),
            }
        }
    }
}

/// Parse the optional `sequence_id` (non-nullable, no min/max): null
/// errors; the overflow flag rides along for the save-time 500.
pub fn parse_optional_int_full(value: Option<&Value>, from_form: bool) -> FieldParse<(i64, bool)> {
    match value {
        None => FieldParse::Absent,
        Some(value) => {
            if value.is_null() {
                return FieldParse::Errors(vec!["This field may not be null.".to_owned()]);
            }
            debug_assert!(!(from_form && value == &Value::String(String::new())));
            match parse_drf_int_full(value) {
                Ok(pair) => FieldParse::Value(pair),
                Err(message) => FieldParse::Errors(vec![message.to_owned()]),
            }
        }
    }
}

/// Parse an optional nullable date: absent → `Absent`, null → `None`,
/// form `''` → `None`, else the date (or its message).
pub fn parse_optional_date(
    value: Option<&Value>,
    from_form: bool,
) -> FieldParse<Option<NaiveDate>> {
    match value {
        None => FieldParse::Absent,
        Some(value) => {
            if value.is_null() {
                return FieldParse::Value(None);
            }
            if from_form && value == &Value::String(String::new()) {
                return FieldParse::Value(None);
            }
            match parse_drf_date(value) {
                Ok(day) => FieldParse::Value(Some(day)),
                Err(message) => FieldParse::Errors(vec![message.to_owned()]),
            }
        }
    }
}

/// Parse an optional nullable datetime (naive → request zone).
pub fn parse_optional_datetime(
    value: Option<&Value>,
    from_form: bool,
    tz: &Tz,
    tz_name: &str,
) -> FieldParse<Option<DateTime<Utc>>> {
    match value {
        None => FieldParse::Absent,
        Some(value) => {
            if value.is_null() {
                return FieldParse::Value(None);
            }
            if from_form && value == &Value::String(String::new()) {
                return FieldParse::Value(None);
            }
            match parse_drf_datetime(value, tz, tz_name) {
                Ok(instant) => FieldParse::Value(Some(instant)),
                Err(message) => FieldParse::Errors(vec![message]),
            }
        }
    }
}

/// Parse an optional `allow_blank` + `allow_null` char (`external_source`,
/// `external_id`, `created_via`): absent → `Absent`, null → `None`,
/// else the coerced string (or its messages).
pub fn parse_optional_char(
    value: Option<&Value>,
    max_length: Option<usize>,
) -> FieldParse<Option<String>> {
    match value {
        None => FieldParse::Absent,
        Some(value) => {
            if value.is_null() {
                return FieldParse::Value(None);
            }
            let errors = char_field_errors(value, true, true, max_length);
            if errors.is_empty() {
                FieldParse::Value(Some(char_field_value(value)))
            } else {
                FieldParse::Errors(errors)
            }
        }
    }
}

/// The `git_work_branch` validators in run order: the model's
/// `RegexValidator` first, then `MaxLengthValidator`, then the
/// null-characters check (`fields.py:run_validators` collects all).
pub fn branch_errors(coerced: &str) -> Vec<String> {
    let mut errors = Vec::new();
    // `RegexValidator(regex=r"^[A-Za-z0-9._/-]*$")` — `[^...]` scan
    // avoids the `regex` crate for a single class.
    if !coerced
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
    {
        errors.push("Branch name may contain only letters, numbers, and . _ / -".to_owned());
    }
    if coerced.chars().count() > 128 {
        errors.push("Ensure this field has no more than 128 characters.".to_owned());
    }
    if coerced.contains('\0') {
        errors.push("Null characters are not allowed.".to_owned());
    }
    errors
}

/// Python `str()` of a JSON number, shared by every `CharField` `str()`
/// coercion and the `IntegerField` number arm in this domain
/// (PIDASHCONV-758, PIDASHCONV-766): ints render decimally
/// (arbitrary precision kept), floats via [`python_float_repr`].
/// `Number::to_string` is not enough: under `arbitrary_precision` it
/// echoes the literal's layout (`1.5e+3`, `1e-7`, `0.00001`), and without
/// it `zmij` `Display` pads no 1-digit exponent and fixes `1e-5`.
/// Overflow float literals (`1e999`) spell `inf` like Python's `float()`.
pub fn python_number_str(number: &serde_json::Number) -> String {
    if let Some(int) = number.as_i64() {
        return int.to_string();
    }
    if let Some(int) = number.as_u64() {
        return int.to_string();
    }
    if let Some(float) = number.as_f64() {
        if number.is_f64() {
            return python_float_repr(float);
        }
    }
    // Past-`u64` ints and overflow floats only survive parsing under
    // `arbitrary_precision`, which preserves the literal.
    python_literal_str(&number.to_string())
}

/// Python `str()` of a preserved number literal (see [`python_number_str`]):
/// int grammar normalizes to digits (`-0…0` is `0`), float grammar
/// overflowed to `inf` like Python's `float()`.
fn python_literal_str(text: &str) -> String {
    if text.bytes().any(|b| matches!(b, b'.' | b'e' | b'E')) {
        return if text.starts_with('-') { "-inf" } else { "inf" }.to_owned();
    }
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return "0".to_owned();
    }
    if negative {
        return format!("-{digits}");
    }
    digits.to_owned()
}

/// Python `repr(float)` spelling for an `f64` (== `str(float)`):
/// shortest roundtrip digits (via serde), then CPython's layout rule —
/// scientific `d[.ddd]e±XX` (two-digit minimum exponent) when the
/// normalized decimal exponent is `< -4` or `>= 16`, else fixed with a
/// forced `.0` (`float_repr_style short`, `PyOS_double_to_string 'r'`).
/// `nan` is unreachable from parsed JSON but renders exactly anyway.
fn python_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    let text = serde_json::to_string(&value).expect("finite float");
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.as_str()),
    };
    let (mantissa, exponent): (&str, i32) = match text.split_once('e') {
        Some((mantissa, exponent)) => (mantissa, exponent.parse().expect("serde exponent")),
        None => (text, 0),
    };
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((int, frac)) => (int, frac),
        None => (mantissa, ""),
    };
    let digits: String = format!("{int_part}{frac_part}");
    let point = int_part.len() as i32;
    let Some(first) = digits.find(|c| c != '0') else {
        return if negative { "-0.0" } else { "0.0" }.to_owned();
    };
    // Normalized exponent: d.ddd × 10^power.
    let power = point - first as i32 - 1 + exponent;
    let significant = &digits[first..];
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if !(-4..16).contains(&power) {
        out.push_str(&significant[..1]);
        let rest = significant[1..].trim_end_matches('0');
        if !rest.is_empty() {
            out.push('.');
            out.push_str(rest);
        }
        out.push('e');
        if power < 0 {
            out.push('-');
            let digits = (-power).to_string();
            if digits.len() < 2 {
                out.push('0');
            }
            out.push_str(&digits);
        } else {
            out.push('+');
            let digits = power.to_string();
            if digits.len() < 2 {
                out.push('0');
            }
            out.push_str(&digits);
        }
        return out;
    }
    if power >= 0 {
        let int_len = power as usize + 1;
        if significant.len() >= int_len {
            out.push_str(&significant[..int_len]);
            let rest = significant[int_len..].trim_end_matches('0');
            out.push('.');
            if rest.is_empty() {
                out.push('0');
            } else {
                out.push_str(rest);
            }
        } else {
            out.push_str(significant);
            out.push_str(&"0".repeat(int_len - significant.len()));
            out.push_str(".0");
        }
        return out;
    }
    out.push_str("0.");
    out.push_str(&"0".repeat((-power - 1) as usize));
    out.push_str(significant.trim_end_matches('0'));
    out
}

/// Web issue field pass (`app_issues/handlers_core.rs`): the DRF
/// `is_valid()` scalar conversion and message rules used by the web
/// create/update handlers. Kept separate from the legacy/v1 kernel above
/// until the frontends share one adapter; both modules are pure parsing.
pub mod web {
    use std::collections::BTreeMap;

    use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone as _, Utc};
    use chrono_tz::Tz;
    use serde_json::Value;
    use uuid::Uuid;

    use pidash_compat::datetime::{
        parse_digits, parse_iso_date_part, parse_iso_datetime, split_tz_suffix,
    };

    // ---------------------------------------------------------------------------
    // DRF field validation (`is_valid()` before `validate()`)
    // ---------------------------------------------------------------------------

    /// DRF 3.15.2 message texts (`fields.py`, verified live).
    pub const MSG_REQUIRED: &str = "This field is required.";
    pub const MSG_NULL: &str = "This field may not be null.";
    pub const MSG_BLANK: &str = "This field may not be blank.";
    pub const MSG_INVALID_STR: &str = "Not a valid string.";
    pub const MSG_NULL_CHARACTERS: &str = "Null characters are not allowed.";
    pub const MSG_INVALID_INT: &str = "A valid integer is required.";
    pub const MSG_INVALID_FLOAT: &str = "A valid number is required.";
    pub const MSG_INVALID_BOOL: &str = "Must be a valid boolean.";
    pub const MSG_STRING_TOO_LARGE: &str = "String value too large.";
    pub const MSG_DATE_INVALID: &str =
        "Date has wrong format. Use one of these formats instead: YYYY-MM-DD.";
    pub const MSG_DATETIME_INVALID: &str = "Datetime has wrong format. Use one of these formats instead: YYYY-MM-DDThh:mm[:ss[.uuuuuu]][+HH:MM|-HH:MM|Z].";
    pub const MSG_DATETIME_OVERFLOW: &str = "Datetime value out of range.";
    pub const MSG_JSON_INVALID: &str = "Value must be valid JSON.";
    /// DRF `IntegerField`/`FloatField.MAX_STRING_LENGTH` (chars, not bytes).
    pub const MAX_STRING_LENGTH: usize = 1000;

    /// `CharField.to_internal_value` (`fields.py`): bools and composites fail;
    /// str/int/float coerce via `str()` (ints/floats stringify — `name=123`
    /// stores `"123"`, verified live), then whitespace-trimmed.
    pub fn parse_char(value: &Value, max_length: Option<usize>) -> Result<String, Vec<String>> {
        let text = match value {
            Value::Bool(_) => return Err(vec![MSG_INVALID_STR.to_owned()]),
            Value::String(text) => text.clone(),
            Value::Number(number) => json_number_str(number),
            Value::Null | Value::Array(_) | Value::Object(_) => {
                return Err(vec![MSG_INVALID_STR.to_owned()])
            }
        };
        let trimmed = text.trim().to_owned();
        if let Some(max) = max_length {
            if trimmed.chars().count() > max {
                return Err(vec![format!(
                    "Ensure this field has no more than {max} characters."
                )]);
            }
        }
        // `ProhibitNullCharactersValidator` (runs after `MaxLengthValidator`,
        // before model validators): without it a NUL would reach Postgres,
        // which rejects it with a 500 instead of Django's 400.
        if trimmed.contains('\0') {
            return Err(vec![MSG_NULL_CHARACTERS.to_owned()]);
        }
        Ok(trimmed)
    }

    /// `ChoiceField.to_internal_value`: `""` passes only with `allow_blank`;
    /// lookup is over `str(data)`; failures echo the raw input.
    pub fn parse_choice(
        value: &Value,
        choices: &[&str],
        allow_blank: bool,
    ) -> Result<String, Vec<String>> {
        if let Value::String(text) = value {
            if text.is_empty() && allow_blank {
                return Ok(String::new());
            }
        }
        // `str(data)` for the lookup and the echo: JSON scalars stringify;
        // composites use the CPython `repr` (a dict input echoes as
        // `"{'a': 1}"`).
        let key = choice_stringify(value);
        if choices.contains(&key.as_str()) {
            return Ok(key);
        }
        Err(vec![format!("\"{key}\" is not a valid choice.")])
    }

    /// `int(re_decimal.sub('', str(data)))` with `re_decimal = /\.0*\s*$/`
    /// (`fields.py:592`): `"5.0"`/`5.0` → 5 (via the `str()` round-trip —
    /// exponent-spelled floats like `1e16` stringify to `"1e+16"` and fail,
    /// exactly like CPython); `"5.5"`/bools/composites → invalid. Out-of-`i64`
    /// magnitudes are NOT invalid: Python ints are unbounded, so they flow to
    /// the field's `min_value`/`max_value` validators.
    pub fn parse_integer(value: &Value) -> Result<IntegerValue, Vec<String>> {
        match value {
            Value::Bool(_) => Err(vec![MSG_INVALID_INT.to_owned()]),
            Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    return Ok(IntegerValue::Int(int));
                }
                if let Some(uint) = number.as_u64() {
                    if let Ok(int) = i64::try_from(uint) {
                        return Ok(IntegerValue::Int(int));
                    }
                    return Ok(IntegerValue::TooBig);
                }
                // Int-shaped literals past `u64`/`i64` are out of range (never
                // `invalid` — CPython ints are unbounded, so DRF reports
                // min/max); only float shapes fall through to `repr`.
                if let Some(literal) = int_literal(number) {
                    return Ok(if literal.starts_with('-') {
                        IntegerValue::TooSmall
                    } else {
                        IntegerValue::TooBig
                    });
                }
                match number.as_f64() {
                    Some(float) => {
                        let text = strip_decimal_zeros(&py_float_str(float));
                        match parse_python_int(&text) {
                            Some(int) => Ok(IntegerValue::Int(int)),
                            None if is_big_int_spelling(&text) => Ok(IntegerValue::TooBig),
                            None if is_small_int_spelling(&text) => Ok(IntegerValue::TooSmall),
                            None => Err(vec![MSG_INVALID_INT.to_owned()]),
                        }
                    }
                    None => Err(vec![MSG_INVALID_INT.to_owned()]),
                }
            }
            Value::String(text) => {
                if text.chars().count() > MAX_STRING_LENGTH {
                    return Err(vec![MSG_STRING_TOO_LARGE.to_owned()]);
                }
                let stripped = strip_decimal_zeros(text);
                match parse_python_int(&stripped) {
                    Some(int) => Ok(IntegerValue::Int(int)),
                    None if is_big_int_spelling(&stripped) => Ok(IntegerValue::TooBig),
                    None if is_small_int_spelling(&stripped) => Ok(IntegerValue::TooSmall),
                    None => Err(vec![MSG_INVALID_INT.to_owned()]),
                }
            }
            Value::Null | Value::Array(_) | Value::Object(_) => {
                Err(vec![MSG_INVALID_INT.to_owned()])
            }
        }
    }

    /// An integer input: in-range, or out-of-`i64` (the driver's range check
    /// turns these into the field's `min_value`/`max_value` messages).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum IntegerValue {
        Int(i64),
        TooBig,
        TooSmall,
    }

    /// CPython `int(str)`: surrounding whitespace, one sign, digits with
    /// single interior underscores (`"1_0"` → 10). Anything else → `None`.
    pub fn parse_python_int(text: &str) -> Option<i64> {
        let trimmed = text.trim();
        let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
        if digits.is_empty() {
            return None;
        }
        let mut cleaned = String::with_capacity(digits.len());
        let mut prev_underscore = true;
        for ch in digits.chars() {
            if ch == '_' {
                if prev_underscore {
                    return None;
                }
                prev_underscore = true;
                continue;
            }
            if !ch.is_ascii_digit() {
                return None;
            }
            prev_underscore = false;
            cleaned.push(ch);
        }
        if prev_underscore {
            return None;
        }
        let magnitude: i128 = cleaned.parse().ok()?;
        let signed = if trimmed.starts_with('-') {
            -magnitude
        } else {
            magnitude
        };
        i64::try_from(signed).ok()
    }

    /// A well-formed over-`i64` non-negative int spelling (→ `max_value`).
    pub fn is_big_int_spelling(text: &str) -> bool {
        int_spelling_sign(text) == Some(false)
    }

    /// A well-formed under-`i64` negative int spelling (→ `min_value`).
    pub fn is_small_int_spelling(text: &str) -> bool {
        int_spelling_sign(text) == Some(true)
    }

    /// `Some(negative)` when `text` is a well-formed int spelling whose
    /// magnitude exceeds `i64` (interior underscores validated like
    /// [`parse_python_int`); `None` for malformed spellings.
    pub fn int_spelling_sign(text: &str) -> Option<bool> {
        let trimmed = text.trim();
        let negative = trimmed.starts_with('-');
        let digits = trimmed
            .strip_prefix(['+', '-'])
            .unwrap_or(trimmed)
            .replace('_', "");
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // Underscore placement was validated loosely here; `parse_python_int`
        // already rejected the malformed ones, so any well-formed spelling that
        // failed `i64` is out of range by definition — but only call this on
        // the `None` path (see callers).
        let magnitude: i128 = digits.parse().unwrap_or(i128::MAX);
        if magnitude > i128::from(i64::MAX) {
            Some(negative)
        } else {
            None
        }
    }

    /// `re.sub(r'\.0*\s*$', '', text)`: strips a trailing dot plus all-zero
    /// fraction (and trailing whitespace after it); anything else is
    /// untouched, so `int()` still rejects `"5.5"`. Note `"5."` strips to
    /// `"5"` (the `0*` matches empty) while a bare `"."` is kept (empty head).
    pub fn strip_decimal_zeros(text: &str) -> String {
        let trimmed_end = text.trim_end();
        let Some(dot) = trimmed_end.rfind('.') else {
            return text.to_owned();
        };
        let (head, tail) = trimmed_end.split_at(dot);
        if !head.is_empty() && tail[1..].chars().all(|ch| ch == '0') {
            return head.to_owned();
        }
        text.to_owned()
    }

    /// `str(data)` for choice lookup/echo.
    pub fn choice_stringify(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => json_number_str(number),
            Value::Bool(true) => "True".to_owned(),
            Value::Bool(false) => "False".to_owned(),
            Value::Null => "None".to_owned(),
            Value::Array(_) | Value::Object(_) => py_repr(value),
        }
    }

    /// Exact digits for an int-shaped JSON literal. `arbitrary_precision`
    /// preserves the source spelling in [`ToString`], so literals beyond
    /// `u64`/`i64` (which `as_f64` would render lossy, e.g. `"1e+23"`) echo
    /// exactly like CPython's `str(int)`.
    pub fn int_literal(number: &serde_json::Number) -> Option<String> {
        // In-range magnitudes format numerically (`-0` → `"0"`, like CPython).
        if let Some(int) = number.as_i64() {
            return Some(int.to_string());
        }
        if let Some(uint) = number.as_u64() {
            return Some(uint.to_string());
        }
        // Past `i64`/`u64` the literal is exact (`arbitrary_precision`); only
        // int-shaped spellings qualify — exponent/fraction shapes are floats.
        let literal = number.to_string();
        let digits = literal.strip_prefix('-').unwrap_or(&literal);
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            Some(literal)
        } else {
            None
        }
    }

    /// `str()` over a JSON number: ints spell exactly (even past `u64`, via
    /// the preserved literal); floats use CPython `repr` ([`py_float_str`]),
    /// not serde's rendering (exponent `+` and zero-padding differ: `1e+16`,
    /// `1e-05`).
    pub fn json_number_str(number: &serde_json::Number) -> String {
        if let Some(literal) = int_literal(number) {
            return literal;
        }
        match number.as_f64() {
            Some(float) => py_float_str(float),
            None => number.to_string(),
        }
    }

    /// CPython `repr(float)`: shortest round-trip, lowercase `e`, always-signed
    /// two-or-more-digit exponent (`1e+16`, `1e-05`), `.0` for integral values,
    /// `inf`/`-inf`/`nan` spelled lowercase.
    pub fn py_float_str(float: f64) -> String {
        if float.is_nan() {
            return "nan".to_owned();
        }
        if float.is_infinite() {
            return if float > 0.0 {
                "inf".to_owned()
            } else {
                "-inf".to_owned()
            };
        }
        let rendered = format!("{float:?}");
        let Some(exponent_at) = rendered.find('e') else {
            return rendered;
        };
        let (mantissa, exponent) = rendered.split_at(exponent_at);
        let digits = exponent[1..]
            .trim_start_matches('+')
            .trim_start_matches('-');
        let negative = exponent.contains('-');
        let padded = format!("{digits:0>2}");
        if negative {
            format!("{mantissa}e-{padded}")
        } else {
            format!("{mantissa}e+{padded}")
        }
    }

    /// `float(data)`: bools coerce (`True` → 1.0, verified live), strings
    /// parse, everything else fails. DRF's `overflow` arm (`float(10**1000)`
    /// as an int object) is unreachable: JSON ints parse to `i64`/`u64`/`f64`
    /// upstream, and all three convert without raising.
    pub fn parse_float(value: &Value) -> Result<f64, Vec<String>> {
        match value {
            Value::Bool(flag) => Ok(if *flag { 1.0 } else { 0.0 }),
            Value::Number(number) => number
                .as_f64()
                .ok_or_else(|| vec![MSG_INVALID_FLOAT.to_owned()]),
            Value::String(text) => {
                if text.chars().count() > MAX_STRING_LENGTH {
                    return Err(vec![MSG_STRING_TOO_LARGE.to_owned()]);
                }
                parse_python_float(text).ok_or_else(|| vec![MSG_INVALID_FLOAT.to_owned()])
            }
            Value::Null | Value::Array(_) | Value::Object(_) => {
                Err(vec![MSG_INVALID_FLOAT.to_owned()])
            }
        }
    }

    /// CPython `float(str)`: surrounding whitespace tolerated, `inf`/`nan`
    /// (any case, optional sign) accepted. Underscores (`"1_0"`) are accepted
    /// by CPython too — matched here.
    pub fn parse_python_float(text: &str) -> Option<f64> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let lowered = trimmed.to_lowercase();
        match lowered.as_str() {
            "inf" | "+inf" | "infinity" | "+infinity" => return Some(f64::INFINITY),
            "-inf" | "-infinity" => return Some(f64::NEG_INFINITY),
            "nan" | "+nan" | "-nan" => return Some(f64::NAN),
            _ => {}
        }
        // CPython allows a single underscore only between two ASCII digits
        // (`"1_0"` ok; `"1__0"`, `"_1"`, `"1_"`, `"1_e5"` fail).
        if trimmed.contains('_') {
            let chars: Vec<char> = trimmed.chars().collect();
            for (index, ch) in chars.iter().enumerate() {
                if *ch == '_' {
                    let left = index > 0 && chars[index - 1].is_ascii_digit();
                    let right = index + 1 < chars.len() && chars[index + 1].is_ascii_digit();
                    if !(left && right) {
                        return None;
                    }
                }
            }
        }
        let deunderscored = trimmed.replace('_', "");
        // `float(str)` never raises `OverflowError` (only `float(huge_int)`
        // does, and JSON ints arrive via the `Number` arm): over-long digit
        // strings are already rejected by `MAX_STRING_LENGTH` above, and
        // `"1e999"`-style overflow parses to `inf`, exactly like CPython.
        deunderscored.parse::<f64>().ok()
    }

    /// `BooleanField.to_internal_value`: the `TRUE_VALUES`/`FALSE_VALUES` sets
    /// (case-insensitive for strings; `1.0 == 1` joins the true set by numeric
    /// equality, `0.0` the false set). `allow_null` is handled by the caller
    /// (`validate_empty_values` runs first).
    pub fn parse_boolean(value: &Value) -> Result<bool, Vec<String>> {
        const TRUE_STRS: [&str; 6] = ["t", "y", "yes", "true", "on", "1"];
        const FALSE_STRS: [&str; 6] = ["f", "n", "no", "false", "off", "0"];
        match value {
            Value::Bool(flag) => Ok(*flag),
            Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    if int == 1 {
                        return Ok(true);
                    }
                    if int == 0 {
                        return Ok(false);
                    }
                } else if let Some(uint) = number.as_u64() {
                    if uint == 1 {
                        return Ok(true);
                    }
                    if uint == 0 {
                        return Ok(false);
                    }
                } else if let Some(float) = number.as_f64() {
                    if float == 1.0 {
                        return Ok(true);
                    }
                    if float == 0.0 {
                        return Ok(false);
                    }
                }
                Err(vec![MSG_INVALID_BOOL.to_owned()])
            }
            Value::String(text) => {
                let lowered = text.to_lowercase();
                if TRUE_STRS.contains(&lowered.as_str()) {
                    Ok(true)
                } else if FALSE_STRS.contains(&lowered.as_str()) {
                    Ok(false)
                } else {
                    Err(vec![MSG_INVALID_BOOL.to_owned()])
                }
            }
            Value::Null | Value::Array(_) | Value::Object(_) => {
                Err(vec![MSG_INVALID_BOOL.to_owned()])
            }
        }
    }

    /// `JSONField.to_internal_value` (non-binary): `json.dumps` must succeed —
    /// always true for parsed-JSON values (form strings pass through as-is and
    /// store as JSON strings, exactly like Django).
    pub fn parse_json_value(value: &Value) -> Result<Value, Vec<String>> {
        match value {
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_)
            | Value::Object(_) => Ok(value.clone()),
        }
    }

    /// CPython `repr()` over parsed JSON values, for the `%s`-formatted UUID
    /// and choice echoes: strings render bare (no quotes), bools/`None`
    /// capitalized, floats shortest-round-trip, lists/dicts with `", "`/`": "`
    /// separators and single-quoted string items. Dicts iterate in insertion
    /// order (serde preserves it — `preserve_order`).
    pub fn py_repr(value: &Value) -> String {
        match value {
            Value::Null => "None".to_owned(),
            Value::Bool(true) => "True".to_owned(),
            Value::Bool(false) => "False".to_owned(),
            Value::Number(number) => json_number_str(number),
            Value::String(text) => text.clone(),
            Value::Array(items) => {
                let inner: Vec<String> = items
                    .iter()
                    .map(|item| match item {
                        Value::String(text) => py_repr_string(text),
                        other => py_repr(other),
                    })
                    .collect();
                format!("[{}]", inner.join(", "))
            }
            Value::Object(map) => {
                let inner: Vec<String> = map
                    .iter()
                    .map(|(key, item)| {
                        let rendered = match item {
                            Value::String(text) => py_repr_string(text),
                            other => py_repr(other),
                        };
                        format!("{}: {rendered}", py_repr_string(key))
                    })
                    .collect();
                format!("{{{}}}", inner.join(", "))
            }
        }
    }

    /// CPython string `repr`: single quotes unless the text holds `'` but no
    /// `"`, in which case double quotes wrap it (`repr("it's") ==
    /// `"it's"`); `\n`/`\r`/`\t` escapes, backslash/quote escaping, and
    /// non-printables as `\xNN`/`\uNNNN`. `str()`-style bare rendering is the
    /// caller's choice (see [`py_repr`]).
    pub fn py_repr_string(text: &str) -> String {
        // CPython `repr` picks `"` when the text contains `'` but no `"` (so
        // the inner quote needs no escape); otherwise `'`, escaping inner `'`.
        let quote = if text.contains('\'') && !text.contains('"') {
            '"'
        } else {
            '\''
        };
        let mut out = String::with_capacity(text.len() + 2);
        out.push(quote);
        for ch in text.chars() {
            if ch == quote {
                out.push('\\');
                out.push(ch);
                continue;
            }
            match ch {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                ch if ch.is_control() || (ch.is_whitespace() && ch != ' ') => {
                    let code = ch as u32;
                    if code <= 0xFF {
                        out.push_str(&format!("\\x{code:02x}"));
                    } else if code <= 0xFFFF {
                        out.push_str(&format!("\\u{code:04x}"));
                    } else {
                        out.push_str(&format!("\\U{code:08x}"));
                    }
                }
                ch => out.push(ch),
            }
        }
        out.push(quote);
        out
    }

    // ---------------------------------------------------------------------------
    // DRF date/datetime input (`parse_date` / `parse_datetime` + `enforce_timezone`)
    // ---------------------------------------------------------------------------

    /// Django `parse_date`: `date.fromisoformat` (extended, basic, week —
    /// NOT ordinal, verified live) or the 1-2-digit `date_re` fallback.
    pub fn parse_drf_date(text: &str) -> Option<NaiveDate> {
        if let Some(date) = parse_iso_date_part(text) {
            return Some(date);
        }
        // `date_re`: `(?P<year>\d{4})-(?P<month>\d{1,2})-(?P<day>\d{1,2})$`.
        let mut parts = text.split('-');
        let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || year.len() != 4 {
            return None;
        }
        if !(1..=2).contains(&month.len()) || !(1..=2).contains(&day.len()) {
            return None;
        }
        NaiveDate::from_ymd_opt(
            parse_digits(year)? as i32,
            parse_digits(month)?,
            parse_digits(day)?,
        )
    }

    /// Django `parse_datetime` + DRF `enforce_timezone` in one: parses the
    /// `fromisoformat` surface (verified live against the venv oracle), then
    /// interprets naive values in the request user's zone (`make_aware`) and
    /// converts aware values to the stored UTC instant. Errors map to the DRF
    /// `invalid` / `overflow` / `make_aware` messages.
    pub fn parse_drf_datetime(text: &str, timezone: &Tz) -> Result<DateTime<Utc>, Vec<String>> {
        let invalid = || vec![MSG_DATETIME_INVALID.to_owned()];
        // Trailing whitespace is tolerated only when no tz designator is
        // present (`'...05 '` ok, `'...+00:00 '` rejected, leading rejected).
        let mut candidates = vec![text];
        let trimmed_end = text.trim_end();
        if trimmed_end.len() != text.len() && split_tz_suffix(trimmed_end).1.is_none() {
            candidates.push(trimmed_end);
        }
        let mut parsed = None;
        for candidate in candidates {
            if let Some(value) = parse_iso_datetime(candidate) {
                parsed = Some(value);
                break;
            }
            if let Some(value) = parse_fallback_datetime(candidate) {
                parsed = Some(value);
                break;
            }
        }
        // DRF's `strptime(value, 'iso-8601')` fallthrough (`to_internal_value`
        // runs it when `parse_datetime` returns `None` — PIDASHCONV-773):
        // the literal matches case-insensitively and yields naive
        // 1900-01-01 through the zone-attach arm below. Checked on the RAW
        // text — Django's `strptime` sees the value before any strip, so a
        // padded literal still fails. Exact match (probed); ASCII-only (765
        // unicode-gap family).
        if parsed.is_none() && text.eq_ignore_ascii_case("iso-8601") {
            let naive = chrono::NaiveDate::from_ymd_opt(1900, 1, 1)
                .and_then(|date| date.and_hms_opt(0, 0, 0))
                .expect("1900-01-01 valid");
            parsed = Some((naive, None));
        }
        let (naive, offset_secs) = parsed.ok_or_else(invalid)?;
        match offset_secs {
            Some(offset) => {
                let aware = naive
                    .and_utc()
                    .checked_sub_signed(chrono::TimeDelta::seconds(offset))
                    .ok_or_else(|| vec![MSG_DATETIME_OVERFLOW.to_owned()])?;
                Ok(aware)
            }
            None => match timezone.from_local_datetime(&naive) {
                chrono::MappedLocalTime::Single(aware) => Ok(aware.to_utc()),
                chrono::MappedLocalTime::Ambiguous(early, _) => Ok(early.to_utc()),
                chrono::MappedLocalTime::None => Err(vec![format!(
                    "Invalid datetime for the timezone \"{timezone}\"."
                )]),
            },
        }
    }

    /// Django's `datetime_re` fallback: extended date with 1-2-digit fields,
    /// `[T ]` separator, `H:M[:S[.ffffff]]` (fraction dot-or-comma, extras
    /// ignored past 12 digits), optional `Z`/`±HH[[:]MM]` tz.
    pub fn parse_fallback_datetime(text: &str) -> Option<(NaiveDateTime, Option<i64>)> {
        use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
        let (head, offset) = split_tz_suffix(text);
        if offset == Some(i64::MAX) {
            return None;
        }
        // Offset with seconds is `fromisoformat`-only; the fallback allows at
        // most `±HH[:]MM` — reject seconds here by re-checking the raw tail.
        if offset.is_some() {
            let tail = text[head.len()..].trim();
            let tail = tail.strip_prefix(['+', '-']).unwrap_or(tail);
            if tail.strip_suffix('Z').is_none()
                && tail.contains(':')
                && tail.matches(':').count() > 1
            {
                return None;
            }
        }
        let sep_at = head.find(['T', ' '])?;
        let (date_text, time_text) = (&head[..sep_at], &head[sep_at + 1..]);
        let mut date_parts = date_text.split('-');
        let (year, month, day) = (date_parts.next()?, date_parts.next()?, date_parts.next()?);
        if date_parts.next().is_some() || year.len() != 4 {
            return None;
        }
        if !(1..=2).contains(&month.len()) || !(1..=2).contains(&day.len()) {
            return None;
        }
        let date = NaiveDate::from_ymd_opt(
            parse_digits(year)? as i32,
            parse_digits(month)?,
            parse_digits(day)?,
        )?;
        let (clock, micros) = match time_text.find(['.', ',']) {
            Some(dot) => {
                let (clock, frac) = time_text.split_at(dot);
                let digits = &frac[1..];
                if digits.is_empty()
                    || digits.len() > 12
                    || !digits.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                let kept = &digits[..digits.len().min(6)];
                let padded = format!("{kept:0<6}");
                (clock, padded[..6].parse::<u32>().ok()?)
            }
            None => (time_text, 0),
        };
        let mut time_parts = clock.split(':');
        let (hour, minute) = (time_parts.next()?, time_parts.next()?);
        let second = time_parts.next().unwrap_or("0");
        if time_parts.next().is_some() {
            return None;
        }
        if !(1..=2).contains(&hour.len()) || !(1..=2).contains(&minute.len()) {
            return None;
        }
        if !(1..=2).contains(&second.len()) {
            return None;
        }
        let time = NaiveTime::from_hms_micro_opt(
            parse_digits(hour)?,
            parse_digits(minute)?,
            parse_digits(second)?,
            micros,
        )?;
        Some((NaiveDateTime::new(date, time), offset))
    }

    /// `PrimaryKeyRelatedField.to_internal_value` for UUID pks (labels,
    /// assignees, `parent`, `state`, `project`, …): strings/ints/floats coerce
    /// via `str()` (`%s`); bools REJECT; dicts/lists REJECT; UUID-shaped
    /// strings (any case, braces, urn:, hex) parse. Returns the canonical
    /// lowercase-hyphenated text for SQL binding.
    /// The parsed-then-DB-checked shape of one pk input: DRF rejects bools
    /// up front (`incorrect_type`); everything else goes to the queryset,
    /// where Django's `UUIDField.to_python` tries `UUID(int=)` for ints and
    /// `UUID(hex=)` otherwise — `AttributeError`/`ValueError` become the Django
    /// `invalid` message echoing `str(value)`, and a parsed-but-missing id
    /// becomes `does_not_exist` echoing the ORIGINAL spelling.
    pub fn parse_uuid_pk(value: &Value) -> Result<Uuid, Vec<String>> {
        if value.is_boolean() {
            return Err(vec![format!(
                "Incorrect type. Expected pk value, received {0}.",
                json_compact_type(value)
            )]);
        }
        match value {
            // Ints take the `int=` path: any 128-bit magnitude parses (even
            // `5` → `00000000-...-000005`, then a `does_not_exist` lookup).
            Value::Number(number) if number.is_i64() || number.is_u64() => {
                let magnitude: u128 = if let Some(int) = number.as_i64() {
                    if int < 0 {
                        return Err(vec![format!("“{int}” is not a valid UUID.")]);
                    }
                    int as u128
                } else {
                    // Guarded by `is_u64` above; every `u64` fits the `int=`
                    // path (`u64::MAX < 2^128`).
                    number.as_u64().unwrap_or(0) as u128
                };
                Ok(Uuid::from_u128(magnitude))
            }
            // Int-shaped literals past `u64` still take the `int=` path:
            // valid 128-bit magnitudes parse (then miss the existence
            // lookup); negatives, magnitudes past 2^128, and non-integers
            // are invalid.
            Value::Number(number) => {
                if let Some(literal) = int_literal(number) {
                    if let Ok(magnitude) = literal.parse::<u128>() {
                        return Ok(Uuid::from_u128(magnitude));
                    }
                }
                Err(vec![format!(
                    "“{0}” is not a valid UUID.",
                    uuid_echo(value)
                )])
            }
            Value::String(text) => match Uuid::parse_str(text) {
                Ok(uuid) => Ok(uuid),
                Err(_) => Err(vec![format!("“{text}” is not a valid UUID.")]),
            },
            // Floats, dicts, lists: the `hex=` path raises `AttributeError`
            // (`hex.replace` on a non-str), which Django reports with
            // `str(value)`.
            other => Err(vec![format!(
                "“{0}” is not a valid UUID.",
                uuid_echo(other)
            )]),
        }
    }

    /// `str(value)` for the UUID `invalid` echo: strings bare, ints exact,
    /// floats via CPython `repr`, composites via CPython `repr`.
    pub fn uuid_echo(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => json_number_str(number),
            Value::Bool(true) => "True".to_owned(),
            Value::Bool(false) => "False".to_owned(),
            Value::Null => "None".to_owned(),
            Value::Array(_) | Value::Object(_) => py_repr(value),
        }
    }

    /// `type(value).__name__` for the pk-type echo (`dict`/`list`/`bool`;
    /// DRF renders the JSON type name, not `str`).
    pub fn json_compact_type(value: &Value) -> &'static str {
        match value {
            Value::Null => "NoneType",
            Value::Bool(_) => "bool",
            Value::Number(_) => "number",
            Value::String(_) => "str",
            Value::Array(_) => "list",
            Value::Object(_) => "dict",
        }
    }

    /// `ListField.to_internal_value` for `label_ids`/`assignee_ids` (plain
    /// JSON lists; HTML/querydict inputs cannot occur over JSON): non-lists
    /// → `not_a_list`; each item through the UUID child (`allow_null` False →
    /// `null` item errors); errors keyed by index.
    /// `ListField` with a UUID child: non-lists fail `not_a_list` (a plain
    /// message list under the field name — verified live); per-item failures
    /// collect into an index-keyed dict (`run_child_validation`'s `errors`
    /// dict, verified live as `{"0": [...]}`).
    pub enum ListOutcome {
        /// `not_a_list` (or any whole-list failure): rendered as a list.
        Messages(Vec<String>),
        /// Parsed ids (empty when the input list was empty — `allow_empty`).
        Ids(Vec<Uuid>),
        /// Index-keyed item failures: rendered as a dict.
        Indexed(BTreeMap<usize, Vec<String>>),
    }

    pub fn parse_uuid_list(value: &Value) -> ListOutcome {
        let Value::Array(items) = value else {
            return ListOutcome::Messages(vec![format!(
                "Expected a list of items but got type \"{0}\".",
                json_type_name(value)
            )]);
        };
        let mut parsed = Vec::with_capacity(items.len());
        let mut errors = BTreeMap::new();
        for (index, item) in items.iter().enumerate() {
            if item.is_null() {
                errors.insert(index, vec!["This field may not be null.".to_owned()]);
                continue;
            }
            match parse_uuid_pk(item) {
                Ok(pk) => parsed.push(pk),
                Err(messages) => {
                    errors.insert(index, messages);
                }
            }
        }
        if errors.is_empty() {
            ListOutcome::Ids(parsed)
        } else {
            ListOutcome::Indexed(errors)
        }
    }

    /// `type(value).__name__` (`NoneType`/`bool`/`int`/`float`/`str`/`list`/
    /// `dict` — DRF renders the Python type name). Huge int literals classify
    /// as `int` (CPython ints are unbounded — `json.loads` never produces a
    /// float from one).
    pub fn json_type_name(value: &Value) -> &'static str {
        match value {
            Value::Null => "NoneType",
            Value::Bool(_) => "bool",
            Value::Number(number) => {
                if int_literal(number).is_some() {
                    "int"
                } else {
                    "float"
                }
            }
            Value::String(_) => "str",
            Value::Array(_) => "list",
            Value::Object(_) => "dict",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The over-precise literals are deliberate: the same source text as
    // the CPython probe, so both sides parse the identical `f64`.
    #[allow(clippy::excessive_precision)]
    #[test]
    fn python_number_str_matches_cpython() {
        // `str(v)` for each JSON number, generated by CPython
        // (PIDASHCONV-758). Constructed values behave identically with
        // and without `arbitrary_precision`; the literal spellings pin
        // the parse shapes (`-0`/huge-int/overflow literals are covered
        // in the api crate, where the feature is always on).
        for (value, expected) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (12.0, "12.0"),
            (-2.5, "-2.5"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1e100, "1e+100"),
            (-1e100, "-1e+100"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1.0 / 3.0, "0.3333333333333333"),
            (999999999999999.0, "999999999999999.0"),
            (1.5e-7, "1.5e-07"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (100.0, "100.0"),
            (0.5, "0.5"),
            (123.456, "123.456"),
            (1e21, "1e+21"),
            (123456789012345680.0, "1.2345678901234568e+17"),
        ] {
            let number = serde_json::Number::from_f64(value).expect("finite");
            assert_eq!(python_number_str(&number), expected, "{value}");
        }
        for (int, expected) in [
            (0i64, "0"),
            (-7i64, "-7"),
            (42i64, "42"),
            (i64::MIN, "-9223372036854775808"),
            (i64::MAX, "9223372036854775807"),
        ] {
            assert_eq!(python_number_str(&int.into()), expected);
        }
        assert_eq!(python_number_str(&u64::MAX.into()), "18446744073709551615");
        for (raw, expected) in [
            ("7", "7"),
            ("-7", "-7"),
            ("0", "0"),
            ("100.0", "100.0"),
            ("1e100", "1e+100"),
            ("1E100", "1e+100"),
            ("1.5e3", "1500.0"),
            ("1.50", "1.5"),
            ("0.00001", "1e-05"),
            ("1e-7", "1e-07"),
        ] {
            let value: serde_json::Value = serde_json::from_str(raw).expect("parses");
            assert_eq!(
                python_number_str(value.as_number().expect("number")),
                expected,
                "{raw}"
            );
        }
        assert_eq!(python_float_repr(f64::INFINITY), "inf");
        assert_eq!(python_float_repr(f64::NEG_INFINITY), "-inf");
        assert_eq!(python_float_repr(f64::NAN), "nan");
    }

    #[test]
    fn char_field_errors_follow_drf_arms() {
        assert_eq!(
            char_field_errors(&Value::String("  ".to_owned()), false, false, None),
            vec!["This field may not be blank.".to_owned()]
        );
        assert_eq!(
            char_field_errors(&Value::Null, false, false, None),
            vec!["This field may not be null.".to_owned()]
        );
        assert!(char_field_errors(&Value::Null, true, true, None).is_empty());
        assert_eq!(
            char_field_errors(&Value::String("abcd".to_owned()), false, false, Some(3)),
            vec!["Ensure this field has no more than 3 characters.".to_owned()]
        );
        assert_eq!(
            char_field_errors(&Value::Bool(true), false, false, None),
            vec!["Not a valid string.".to_owned()]
        );
        assert_eq!(char_field_value(&Value::String("  hi  ".to_owned())), "hi");
        assert_eq!(char_field_value(&Value::from(12)), "12");
    }

    #[test]
    fn integer_float_and_boolean_follow_legacy_drf_rules() {
        assert_eq!(parse_drf_int(&Value::String("5.0".to_owned())), Ok(5));
        assert_eq!(
            parse_drf_int_full(&Value::String("9223372036854775808".to_owned())),
            Ok((i64::MAX, true))
        );
        assert_eq!(parse_python_int(" -1_000 "), Some(-1000));
        assert_eq!(parse_python_int("1__0"), None);
        assert_eq!(parse_drf_float(&Value::Bool(true)), Ok(1.0));
        assert!(parse_drf_float(&Value::String("nan".to_owned()))
            .unwrap()
            .is_nan());
        assert_eq!(parse_drf_bool(&Value::String("YES".to_owned())), Ok(true));
        assert_eq!(parse_drf_bool(&Value::from(0.0)), Ok(false));
        assert_eq!(
            parse_drf_bool(&Value::from(1.0)),
            Err("Must be a valid boolean.")
        );
    }

    #[test]
    fn dates_datetimes_choices_and_uuids_parse() {
        let day = parse_drf_date(&Value::String("2024-032".to_owned())).expect("ordinal date");
        assert_eq!(day.to_string(), "2024-02-01");
        assert!(parse_drf_date(&Value::String("2024-02-30".to_owned())).is_err());
        let utc: Tz = "UTC".parse().expect("tz");
        let naive = parse_drf_datetime(
            &Value::String("2024-01-02T03:04:05".to_owned()),
            &utc,
            "UTC",
        )
        .expect("naive utc");
        assert_eq!(naive.to_rfc3339(), "2024-01-02T03:04:05+00:00");
        assert_eq!(
            parse_drf_choice(&Value::String("high".to_owned()), &["low", "high"]),
            Ok("high")
        );
        assert_eq!(
            parse_drf_choice(&Value::from(7), &["low"]),
            Err("\"7\" is not a valid choice.".to_owned())
        );
        let id = "123e4567-e89b-12d3-a456-426614174000";
        assert_eq!(
            parse_uuid_input(&Value::String(format!("{{{id}}}"))).expect("braced uuid"),
            Uuid::parse_str(id).expect("uuid")
        );
        assert!(parse_uuid_input(&Value::String("not-a-uuid".to_owned())).is_err());
    }
}
