//! Cursor paginator kernel for the Open Dash Rust backend.
//!
//! Ports `pi_dash/utils/paginator.py` one for one: [`Cursor`] (the
//! `value:offset:is_prev` format), [`OffsetPaginator`] math,
//! [`GroupedOffsetPaginator`] / [`SubGroupedOffsetPaginator`] math and
//! grouping, and the [`PageResponse`] envelope [`BasePaginator.paginate`]
//! returns. Queryset execution stays with the domain handlers; this module
//! owns everything that is pure: parsing, window arithmetic, grouping, the
//! envelope, and the sea-query builders that pin the SQL semantics.
//!
//! Ported quirks (also listed in the PR):
//!
//! - `paginate` defaults an absent cursor to `f"{per_page}:0:0"`, while each
//!   paginator's own default is `Cursor(0, 0, 0)`. [`Cursor::default_for`]
//!   is the former.
//! - Grouped paginators stride by `cursor.value`, not by `limit`
//!   (`offset = page * cursor.value`); after a `per_page` change mid-walk
//!   pages shift. [`grouped_window`] keeps the stride.
//! - [`OffsetPaginator`] slices results to `limit`; the grouped paginators
//!   do not (their `CursorResult` wraps the whole window).
//! - The grouped non-m2m grouper guards with `in` and silently skips rows
//!   whose group value is not in `group_by_fields`. Only the sub-grouped
//!   plain grouper indexes cells directly, so only it raises `KeyError`
//!   (500) on an undeclared group. Here that is [`GroupError::UnknownGroup`].
//! - Group totals add `1 if count == 0 else count`, so an empty group counts
//!   as one. Sub-group totals do not (plain overwrite).
//! - m2m `group_ids` come from `list(set)` — nondeterministic across Python
//!   processes (`PYTHONHASHSEED`). The port sorts them: deterministic, and
//!   equal to one of Python's possible orders.
//! - `per_page <= 0` is accepted by the parser (Python `int()` takes it) and
//!   only fails later: `per_page = 0` divides by zero in `max_hits`
//!   ([`PageError::ZeroLimit`], a 500 like Python's `ZeroDivisionError`).

use sea_query::{
    Alias, Asterisk, Expr, Func, IntoColumnRef, NullOrdering, Order, OverStatement, Query,
    SelectStatement, SimpleExpr, WindowStatement,
};
use serde::Serialize;
use serde_json::Value;
use thiserror::Error as ThisError;

/// `MAX_LIMIT = 1000`.
pub const MAX_LIMIT: i64 = 1000;

/// The cursor value: an int page-size, or a float when the raw text contains
/// a `.` (`float(bits[0]) if "." in bits[0] else int(bits[0])`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CursorValue {
    Int(i64),
    Float(f64),
}

impl CursorValue {
    /// Numeric comparison used by the `cursor.value != limit` back-slice rule.
    pub fn equals_limit(self, limit: i64) -> bool {
        match self {
            CursorValue::Int(v) => v == limit,
            CursorValue::Float(f) => f == limit as f64,
        }
    }
}

/// `Cursor(value, offset, is_prev, has_results)`. `offset` is the page
/// number; `value` is the page size the cursor was issued for. The page
/// rides as `i128` so the `next`/`prev` step past `i64::MAX`/`i64::MIN`
/// renders exactly like Django's unbounded ints (NEWPIDASH-345; the same
/// `i128` step the intake paginators use). The DB window itself stays
/// saturated in `i64` (`offset_window` / `grouped_window`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cursor {
    pub value: CursorValue,
    pub offset: i128,
    pub is_prev: bool,
    pub has_results: Option<bool>,
}

impl Cursor {
    pub fn new(value: CursorValue, offset: i128, is_prev: bool, has_results: bool) -> Self {
        Self {
            value,
            offset,
            is_prev,
            has_results: Some(has_results),
        }
    }

    /// The `paginate` default for an absent cursor: `f"{per_page}:0:0"`.
    /// `has_results` is unset, so the cursor is falsy — as in Python, where
    /// `from_string` never sets it.
    pub fn default_for(per_page: i64) -> Self {
        Self {
            value: CursorValue::Int(per_page),
            offset: 0,
            is_prev: false,
            has_results: None,
        }
    }

    /// `bool(cursor)` is `bool(self.has_results)`: unset means falsy.
    pub fn has_results_or_false(self) -> bool {
        self.has_results.unwrap_or(false)
    }

    /// `Cursor.from_string`: exactly three `:`-separated parts.
    pub fn from_string(raw: &str) -> Result<Self, PageError> {
        let bits: Vec<&str> = raw.split(':').collect();
        if bits.len() != 3 {
            return Err(PageError::InvalidCursor);
        }
        let value = if bits[0].contains('.') {
            parse_py_float(bits[0]).map(CursorValue::Float)?
        } else {
            parse_py_int(bits[0]).map(CursorValue::Int)?
        };
        let offset = parse_py_page(bits[1])?;
        let is_prev = parse_py_int(bits[2])? != 0;
        Ok(Self {
            value,
            offset,
            is_prev,
            has_results: None,
        })
    }
}

/// Python `str(float)`: shortest round-trip digits, `".0"` for integral
/// values, and scientific notation with a signed two-digit exponent once
/// the decimal exponent reaches 16 or drops below -4 (`1e+16`, `1e-05`).
pub fn py_float_str(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 {
            "inf".to_owned()
        } else {
            "-inf".to_owned()
        };
    }
    let plain = format!("{value}");
    let unsigned = plain.trim_start_matches('-');
    let int_len = unsigned
        .split_once('.')
        .map_or(unsigned.len(), |(head, _)| head.len());
    if value.fract() == 0.0 && int_len <= 16 {
        // Integral values render "X.0" below the scientific threshold.
        return format!("{value:.1}");
    }
    let (negative, digits) = match plain.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, plain.as_str()),
    };
    let int_len = digits
        .split_once('.')
        .map_or(digits.len(), |(head, _)| head.len());
    // Leading fractional zeros for values below 1 ("0.00001" → 4).
    let frac_zeros = if int_len == 0 || (int_len == 1 && digits.starts_with('0')) {
        digits.split_once('.').map_or(0, |(_, tail)| {
            tail.chars().take_while(|c| *c == '0').count()
        })
    } else {
        0
    };
    let exponent: Option<i32> = if int_len > 16 {
        Some(int_len as i32 - 1)
    } else if frac_zeros >= 4 {
        Some(-(frac_zeros as i32 + 1))
    } else {
        None
    };
    match exponent {
        None => plain,
        Some(exp) => {
            let sig: String = digits.chars().filter(|c| *c != '.').collect();
            let sig = sig.trim_start_matches('0');
            let mantissa = if sig.len() > 1 {
                format!("{}.{}", &sig[..1], sig[1..].trim_end_matches('0'))
            } else {
                sig.to_owned()
            };
            let mantissa = mantissa.trim_end_matches('.').to_owned();
            let exp_text = if exp.unsigned_abs() < 10 {
                format!("{exp:+03}")
            } else {
                format!("{exp:+}")
            };
            format!("{}{mantissa}e{exp_text}", if negative { "-" } else { "" })
        }
    }
}

/// Unquote `sort_order` in serialized grouped rows: Django renders the
/// float bare (`65535.0`, CPython `repr`), while the maps must carry it as
/// a string for the grouping kernels (which never do math on it). The
/// `py_float_str` text is always a bare-JSON-number-safe literal (digits,
/// `e`, `+`, `-`, `.`, or `nan`/`inf` like the flat path emits), so
/// splicing the quotes is exact.
pub fn unquote_sort_order(results_json: &str) -> String {
    let mut out = String::with_capacity(results_json.len());
    let mut rest = results_json;
    let marker = "\"sort_order\":\"";
    while let Some(start) = rest.find(marker) {
        let (head, tail) = rest.split_at(start + marker.len());
        out.push_str(&head[..head.len() - 1]);
        match tail.find('"') {
            Some(end) => {
                out.push_str(&tail[..end]);
                rest = &tail[end + 1..];
            }
            None => {
                out.push_str(tail);
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

impl std::fmt::Display for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.value {
            CursorValue::Int(v) => write!(f, "{v}:{}:{}", self.offset, i32::from(self.is_prev)),
            CursorValue::Float(v) => write!(
                f,
                "{}:{}:{}",
                py_float_str(v),
                self.offset,
                i32::from(self.is_prev)
            ),
        }
    }
}

/// Longest digit run `int()` accepts: `sys.get_int_max_str_digits()` is 4300
/// on the backend (Python 3.12, no override anywhere in the repo), so a
/// longer digit run raises `ValueError` exactly like a misspelling. Only
/// digit characters count — sign, `_` separators and surrounding whitespace
/// do not (all probed). `float()` has no cap.
const MAX_INT_DIGITS: usize = 4300;

/// Starts of the Unicode decimal-digit runs `int()`/`float()` accept: every
/// code point `c` with `start <= c < start + 10` reads as digit `c - start`.
/// Generated from CPython `unicodedata.decimal` (Unicode 15.0.0, the tables
/// backend Python 3.12 ships): each run verified a contiguous 0-9 block.
/// ASCII `0-9` is the first run; the lookup keeps an ASCII fast path.
const DECIMAL_DIGIT_RUN_STARTS: &[u32] = &[
    0x00030, // U+0030..U+0039 DIGIT
    0x00660, // U+0660..U+0669 ARABIC-INDIC DIGIT
    0x006F0, // U+06F0..U+06F9 EXTENDED ARABIC-INDIC DIGIT
    0x007C0, // U+07C0..U+07C9 NKO DIGIT
    0x00966, // U+0966..U+096F DEVANAGARI DIGIT
    0x009E6, // U+09E6..U+09EF BENGALI DIGIT
    0x00A66, // U+0A66..U+0A6F GURMUKHI DIGIT
    0x00AE6, // U+0AE6..U+0AEF GUJARATI DIGIT
    0x00B66, // U+0B66..U+0B6F ORIYA DIGIT
    0x00BE6, // U+0BE6..U+0BEF TAMIL DIGIT
    0x00C66, // U+0C66..U+0C6F TELUGU DIGIT
    0x00CE6, // U+0CE6..U+0CEF KANNADA DIGIT
    0x00D66, // U+0D66..U+0D6F MALAYALAM DIGIT
    0x00DE6, // U+0DE6..U+0DEF SINHALA LITH DIGIT
    0x00E50, // U+0E50..U+0E59 THAI DIGIT
    0x00ED0, // U+0ED0..U+0ED9 LAO DIGIT
    0x00F20, // U+0F20..U+0F29 TIBETAN DIGIT
    0x01040, // U+1040..U+1049 MYANMAR DIGIT
    0x01090, // U+1090..U+1099 MYANMAR SHAN DIGIT
    0x017E0, // U+17E0..U+17E9 KHMER DIGIT
    0x01810, // U+1810..U+1819 MONGOLIAN DIGIT
    0x01946, // U+1946..U+194F LIMBU DIGIT
    0x019D0, // U+19D0..U+19D9 NEW TAI LUE DIGIT
    0x01A80, // U+1A80..U+1A89 TAI THAM HORA DIGIT
    0x01A90, // U+1A90..U+1A99 TAI THAM THAM DIGIT
    0x01B50, // U+1B50..U+1B59 BALINESE DIGIT
    0x01BB0, // U+1BB0..U+1BB9 SUNDANESE DIGIT
    0x01C40, // U+1C40..U+1C49 LEPCHA DIGIT
    0x01C50, // U+1C50..U+1C59 OL CHIKI DIGIT
    0x0A620, // U+A620..U+A629 VAI DIGIT
    0x0A8D0, // U+A8D0..U+A8D9 SAURASHTRA DIGIT
    0x0A900, // U+A900..U+A909 KAYAH LI DIGIT
    0x0A9D0, // U+A9D0..U+A9D9 JAVANESE DIGIT
    0x0A9F0, // U+A9F0..U+A9F9 MYANMAR TAI LAING DIGIT
    0x0AA50, // U+AA50..U+AA59 CHAM DIGIT
    0x0ABF0, // U+ABF0..U+ABF9 MEETEI MAYEK DIGIT
    0x0FF10, // U+FF10..U+FF19 FULLWIDTH DIGIT
    0x104A0, // U+104A0..U+104A9 OSMANYA DIGIT
    0x10D30, // U+10D30..U+10D39 HANIFI ROHINGYA DIGIT
    0x11066, // U+11066..U+1106F BRAHMI DIGIT
    0x110F0, // U+110F0..U+110F9 SORA SOMPENG DIGIT
    0x11136, // U+11136..U+1113F CHAKMA DIGIT
    0x111D0, // U+111D0..U+111D9 SHARADA DIGIT
    0x112F0, // U+112F0..U+112F9 KHUDAWADI DIGIT
    0x11450, // U+11450..U+11459 NEWA DIGIT
    0x114D0, // U+114D0..U+114D9 TIRHUTA DIGIT
    0x11650, // U+11650..U+11659 MODI DIGIT
    0x116C0, // U+116C0..U+116C9 TAKRI DIGIT
    0x11730, // U+11730..U+11739 AHOM DIGIT
    0x118E0, // U+118E0..U+118E9 WARANG CITI DIGIT
    0x11950, // U+11950..U+11959 DIVES AKURU DIGIT
    0x11C50, // U+11C50..U+11C59 BHAIKSUKI DIGIT
    0x11D50, // U+11D50..U+11D59 MASARAM GONDI DIGIT
    0x11DA0, // U+11DA0..U+11DA9 GUNJALA GONDI DIGIT
    0x11F50, // U+11F50..U+11F59 KAWI DIGIT
    0x16A60, // U+16A60..U+16A69 MRO DIGIT
    0x16AC0, // U+16AC0..U+16AC9 TANGSA DIGIT
    0x16B50, // U+16B50..U+16B59 PAHAWH HMONG DIGIT
    0x1D7CE, // U+1D7CE..U+1D7D7 MATHEMATICAL BOLD DIGIT
    0x1D7D8, // U+1D7D8..U+1D7E1 MATHEMATICAL DOUBLE-STRUCK DIGIT
    0x1D7E2, // U+1D7E2..U+1D7EB MATHEMATICAL SANS-SERIF DIGIT
    0x1D7EC, // U+1D7EC..U+1D7F5 MATHEMATICAL SANS-SERIF BOLD DIGIT
    0x1D7F6, // U+1D7F6..U+1D7FF MATHEMATICAL MONOSPACE DIGIT
    0x1E140, // U+1E140..U+1E149 NYIAKENG PUACHUE HMONG DIGIT
    0x1E2F0, // U+1E2F0..U+1E2F9 WANCHO DIGIT
    0x1E4F0, // U+1E4F0..U+1E4F9 NAG MUNDARI DIGIT
    0x1E950, // U+1E950..U+1E959 ADLAM DIGIT
    0x1FBF0, // U+1FBF0..U+1FBF9 SEGMENTED DIGIT
];

/// The decimal value of `c` when CPython reads it as a digit in `int()` /
/// `float()`, else `None`. Covers ASCII `0-9` plus every Unicode decimal run
/// (`١٠`, `１０`, `१०`, ...); other numerics (`²`, `½`, `Ⅻ`) are `None`.
fn decimal_digit_value(c: char) -> Option<u32> {
    if c.is_ascii_digit() {
        return Some(c as u32 - '0' as u32);
    }
    let cp = c as u32;
    DECIMAL_DIGIT_RUN_STARTS
        .iter()
        .find(|start| cp >= **start && cp - **start < 10)
        .map(|start| cp - *start)
}

/// A successfully spelled `int()`: the exact value when it fits `i128`, else
/// its overflow class. Python ints are unbounded; the callers map the classes
/// (`parse_per_page` trips the ceiling on huge positives and clamps huge
/// negatives; cursor parts saturate both ways).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PyInt {
    Small(i128),
    HugePositive,
    HugeNegative,
}

/// CPython `int(text)`: surrounding `White_Space` stripped (exactly Rust
/// `trim()`), one optional ASCII sign, PEP-515 `_` separators strictly
/// between digits, ASCII + Unicode decimal digits, at most [`MAX_INT_DIGITS`]
/// digit characters. Any `ValueError` spelling is `None` (callers map it to
/// their own `Invalid*` detail).
fn parse_py_int_value(raw: &str) -> Option<PyInt> {
    let trimmed = raw.trim();
    let (negative, body) = match trimmed.strip_prefix(['+', '-']) {
        Some(rest) => (trimmed.starts_with('-'), rest),
        None => (false, trimmed),
    };
    if body.is_empty() {
        return None;
    }
    let chars: Vec<char> = body.chars().collect();
    let mut digits: Vec<u32> = Vec::with_capacity(chars.len());
    let mut prev_is_digit = false;
    for (index, ch) in chars.iter().enumerate() {
        if *ch == '_' {
            // PEP 515: `_` only between two digits (`1_0` ok; `1_`, `_1`,
            // `1__0` raise). Either neighbor may be a Unicode decimal digit.
            let next_is_digit = chars
                .get(index + 1)
                .is_some_and(|next| decimal_digit_value(*next).is_some());
            if !prev_is_digit || !next_is_digit {
                return None;
            }
            prev_is_digit = false;
            continue;
        }
        let digit = decimal_digit_value(*ch)?;
        digits.push(digit);
        prev_is_digit = true;
    }
    if digits.is_empty() || digits.len() > MAX_INT_DIGITS {
        return None;
    }
    let mut magnitude: i128 = 0;
    for digit in digits {
        match magnitude
            .checked_mul(10)
            .and_then(|scaled| scaled.checked_add(digit as i128))
        {
            Some(value) => magnitude = value,
            None => {
                return Some(if negative {
                    PyInt::HugeNegative
                } else {
                    PyInt::HugePositive
                });
            }
        }
    }
    Some(PyInt::Small(if negative { -magnitude } else { magnitude }))
}

/// Python `int()`: unbounded, so magnitudes past `i64` saturate instead of
/// erroring (a huge cursor offset reads an empty page, exactly like slicing
/// past the end in Python). Surrounding whitespace, one sign and PEP-515 `_`
/// separators are accepted, like `int()`; past [`MAX_INT_DIGITS`] digits
/// `int()` itself raises.
fn parse_py_int(raw: &str) -> Result<i64, PageError> {
    match parse_py_int_value(raw) {
        Some(PyInt::Small(value)) => Ok(value.clamp(i64::MIN as i128, i64::MAX as i128) as i64),
        Some(PyInt::HugePositive) => Ok(i64::MAX),
        Some(PyInt::HugeNegative) => Ok(i64::MIN),
        None => Err(PageError::InvalidCursor),
    }
}

/// Python `int()` for the cursor page: the full `i128` range rides exactly
/// so Django-issued cursors past `i64` (`...808:0`) parse back to the page
/// they name instead of collapsing onto `i64::MAX` (NEWPIDASH-345). Only
/// magnitudes past `i128` saturate; the DB window saturates far earlier
/// (`i64`), so every saturated page still reads the same empty page.
fn parse_py_page(raw: &str) -> Result<i128, PageError> {
    match parse_py_int_value(raw) {
        Some(PyInt::Small(value)) => Ok(value),
        Some(PyInt::HugePositive) => Ok(i128::MAX),
        Some(PyInt::HugeNegative) => Ok(i128::MIN),
        None => Err(PageError::InvalidCursor),
    }
}

/// CPython `float(text)`: surrounding `White_Space` stripped, one sign,
/// PEP-515 `_` strictly between digits anywhere in the grammar (`1_0e1_0`
/// ok; `1_.5`, `1._5`, `1_e5`, `1e_5` raise), ASCII + Unicode decimal digits
/// (mapped to ASCII first, even in the exponent), then the grammar
/// `f64::from_str` parses — verified identical to CPython on the full matrix
/// (`inf`/`infinity`/`nan` case-insensitive, overflow to `inf`, no digit cap).
fn parse_py_float(raw: &str) -> Result<f64, PageError> {
    let trimmed = raw.trim();
    if trimmed.is_ascii() && !trimmed.contains('_') {
        // Fast path: pure-ASCII `f64` grammar, no separators to validate.
        return trimmed.parse::<f64>().map_err(|_| PageError::InvalidCursor);
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut normalized = String::with_capacity(trimmed.len());
    let mut prev_is_digit = false;
    for (index, ch) in chars.iter().enumerate() {
        if *ch == '_' {
            let next_is_digit = chars
                .get(index + 1)
                .is_some_and(|next| decimal_digit_value(*next).is_some());
            if !prev_is_digit || !next_is_digit {
                return Err(PageError::InvalidCursor);
            }
            prev_is_digit = false;
            continue;
        }
        if let Some(digit) = decimal_digit_value(*ch) {
            normalized.push((b'0' + digit as u8) as char);
            prev_is_digit = true;
        } else {
            normalized.push(*ch);
            prev_is_digit = false;
        }
    }
    normalized
        .parse::<f64>()
        .map_err(|_| PageError::InvalidCursor)
}

/// Why pagination input was rejected. [`PageError::detail`] is the exact
/// `ParseError` detail the views raise for the 400-class variants
/// ([`PageError::InvalidPerPage`], [`PageError::PerPageTooLarge`],
/// [`PageError::InvalidCursor`], [`PageError::OffsetTooLarge`],
/// [`PageError::NegativeOffset`]). The remaining variants mirror Python
/// exceptions the views do not catch, so the handlers answer 500 for them:
/// [`PageError::ZeroLimit`] is `ZeroDivisionError` from `max_hits`,
/// [`PageError::NegativeSlice`] is the `ValueError` Django raises when a
/// lazy queryset is sliced with a negative bound, [`PageError::NonFiniteCursor`]
/// is the `ValueError`/`OverflowError` from `int()` field prep on a
/// non-finite cursor stride, and [`PageError::MissingOrderKey`] is the
/// `TypeError` from `F(*None)` in the grouped window builders.
#[derive(Debug, Clone, PartialEq, Eq, ThisError)]
pub enum PageError {
    #[error("Invalid per_page parameter.")]
    InvalidPerPage,
    #[error("Invalid per_page value. Cannot exceed {0}.")]
    PerPageTooLarge(i64),
    #[error("Invalid cursor parameter.")]
    InvalidCursor,
    #[error("Error in parsing")]
    OffsetTooLarge,
    #[error("Error in parsing")]
    NegativeOffset,
    #[error("Error in parsing")]
    ZeroLimit,
    #[error("negative slicing over a lazy queryset is not supported")]
    NegativeSlice,
    #[error("cursor value is not a finite number")]
    NonFiniteCursor,
    #[error("grouped pagination requires an order key")]
    MissingOrderKey,
}

impl PageError {
    /// The exact `ParseError(detail=...)` string the Python views raise.
    pub fn detail(&self) -> String {
        self.to_string()
    }
}

/// `BasePaginator.get_per_page`: unparsable input is an error, the ceiling is
/// `max(max_per_page, default_per_page)`, and negatives pass through.
/// Python's `int()` reads at most [`MAX_INT_DIGITS`] digits (`ValueError`
/// past that, like any misspelling); below the cap it is unbounded, so a
/// huge magnitude parses fine and then trips the ceiling (`PerPageTooLarge`),
/// instead of failing to parse.
pub fn parse_per_page(
    raw: Option<&str>,
    default_per_page: i64,
    max_per_page: i64,
) -> Result<i64, PageError> {
    let Some(text) = raw else {
        return Ok(default_per_page);
    };
    let ceiling = max_per_page.max(default_per_page);
    match parse_py_int_value(text) {
        None => Err(PageError::InvalidPerPage),
        // A huge positive is past every `i64` ceiling.
        Some(PyInt::HugePositive) => Err(PageError::PerPageTooLarge(ceiling)),
        // A huge negative is not over the ceiling: it falls through to the
        // `i64` clamp, like any negative.
        Some(PyInt::HugeNegative) => Ok(i64::MIN),
        Some(PyInt::Small(per_page)) => {
            if per_page > ceiling as i128 {
                return Err(PageError::PerPageTooLarge(ceiling));
            }
            Ok(per_page.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
        }
    }
}

/// `limit = min(limit, max_limit)`.
pub fn clamp_limit(limit: i64, max_limit: i64) -> i64 {
    limit.min(max_limit)
}

/// The `next` cursor: `Cursor(limit, page + 1, False, extra_rows > 0)`.
/// The step runs in `i128` and saturates there (NEWPIDASH-345): Django's
/// ints are unbounded, so the page past `i64::MAX` is `...808`, not a
/// panic and not a wrap to a negative page.
pub fn next_cursor(limit: i64, page: i128, has_more: bool) -> Cursor {
    Cursor::new(
        CursorValue::Int(limit),
        page.saturating_add(1),
        false,
        has_more,
    )
}

/// The `prev` cursor: `Cursor(limit, page - 1, True, page > 0)`.
/// Same `i128` step as [`next_cursor`]: the page below `i64::MIN` is
/// `...809`, matching Django instead of panicking.
pub fn prev_cursor(limit: i64, page: i128) -> Cursor {
    Cursor::new(
        CursorValue::Int(limit),
        page.saturating_sub(1),
        true,
        page > 0,
    )
}

/// `max_hits = math.ceil(count / limit)`; zero limit is Python's
/// `ZeroDivisionError`. The division rounds toward positive infinity for
/// every sign combination, exactly like `math.ceil`.
pub fn max_hits(count: i64, limit: i64) -> Result<i64, PageError> {
    if limit == 0 {
        return Err(PageError::ZeroLimit);
    }
    let quot = count / limit;
    let rem = count % limit;
    if rem != 0 && (rem > 0) == (limit > 0) {
        Ok(quot + 1)
    } else {
        Ok(quot)
    }
}

/// Saturate an exact `i128` offset into `i64`. Python offsets are unbounded;
/// a saturated `MAX` reads an empty page (slicing past the end), exactly
/// like the true huge value would.
fn saturate_offset(value: i128) -> i64 {
    value.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// The fetch window `OffsetPaginator.get_result` reads: `[offset, stop)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OffsetWindow {
    pub page: i128,
    pub offset: i64,
    pub stop: i64,
}

pub fn offset_window(
    limit: i64,
    page: i128,
    cursor_value: CursorValue,
    is_prev: bool,
    max_offset: Option<i64>,
) -> Result<OffsetWindow, PageError> {
    // `page` rides `i128` (NEWPIDASH-345); the product can overflow `i128`
    // only for astronomically huge pages no client echo can produce, and
    // any overflow is a huge magnitude either way: saturate by sign.
    let offset = match page.checked_mul(limit as i128) {
        Some(product) => saturate_offset(product),
        None => {
            if (page > 0) == (limit > 0) {
                i64::MAX
            } else {
                i64::MIN
            }
        }
    };
    if let Some(max) = max_offset {
        if offset >= max {
            return Err(PageError::OffsetTooLarge);
        }
    }
    if offset < 0 {
        return Err(PageError::NegativeOffset);
    }
    if limit < 0 {
        // `results[:limit]` with a negative limit raises Django's
        // `ValueError` for *every* `limit < 0` (`utils/paginator.py:169`),
        // even when `stop >= offset` (the crafted `per_page=-3`,
        // `cursor=-3:-2:0` case: offset 6, stop 4). Error here, before
        // any handler casts `stop - offset` or slices `rows[start..stop]`.
        return Err(PageError::NegativeSlice);
    }
    let stop = saturate_offset(offset as i128 + limit as i128 + 1);
    if stop < 0 {
        // `queryset[offset:stop]` with a negative `stop`: Django raises
        // `ValueError` on the lazy queryset. Unreachable since the guard
        // above holds `limit >= 0` and `offset >= 0`; kept as defense.
        return Err(PageError::NegativeSlice);
    }
    if !cursor_value.equals_limit(limit) && is_prev {
        // `results[-(limit + 1):]` runs on the lazy queryset, whose negative
        // indexing raises `ValueError` — the backwards walk never returns rows.
        return Err(PageError::NegativeSlice);
    }
    Ok(OffsetWindow { page, offset, stop })
}

/// Trim `fetched` rows (the `[offset, stop)` slice the handler read) to the
/// `[:limit]` page. A negative `limit` is Django's `ValueError` again
/// (`results[:limit]` runs on the lazy queryset), so it errors.
pub fn apply_offset_window<T: Clone>(fetched: &[T], limit: i64) -> Result<Vec<T>, PageError> {
    if limit < 0 {
        return Err(PageError::NegativeSlice);
    }
    let n = (limit as usize).min(fetched.len());
    Ok(fetched[..n].to_vec())
}

/// The fetch window the grouped paginators read: strides by the cursor's own
/// value, with `(cursor.value or limit)` as the width. `0` and `0.0` are
/// falsy and fall back to `limit`; a fractional cursor value truncates toward
/// zero after the multiply (Django's `int()` field prep does the same), so
/// the server-issued integral cursors stay exact while hand-crafted fractions
/// behave like Python instead of erroring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupedWindow {
    pub page: i128,
    pub offset: i64,
    pub stop: i64,
}

/// `(cursor.value or limit)` as an exact integer stride when the value is
/// integral, or a float stride otherwise. `0`/`0.0` fall back to `limit`;
/// NaN and infinities are Django's `ValueError`/`OverflowError` from the
/// `int()` field prep.
enum Stride {
    Int(i128),
    Float(f64),
}

fn stride_or_limit(value: CursorValue, limit: i64) -> Result<Stride, PageError> {
    match value {
        CursorValue::Int(0) => Ok(Stride::Int(limit as i128)),
        CursorValue::Int(v) => Ok(Stride::Int(v as i128)),
        CursorValue::Float(0.0) => Ok(Stride::Int(limit as i128)),
        CursorValue::Float(f) if !f.is_finite() => Err(PageError::NonFiniteCursor),
        CursorValue::Float(f)
            if f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64 =>
        {
            Ok(Stride::Int(f as i128))
        }
        CursorValue::Float(f) => Ok(Stride::Float(f)),
    }
}

/// Truncate a float window bound toward zero (like Django's `int()` prep)
/// and saturate past-`i64` magnitudes to an empty-page offset. Overflow
/// saturation (finite inputs overflowing `f64`) matches Python's unbounded
/// ints; only a NaN bound — impossible from finite inputs — errors.
fn trunc_saturate(bound: f64) -> Result<i64, PageError> {
    if bound.is_nan() {
        return Err(PageError::NonFiniteCursor);
    }
    if bound >= i64::MAX as f64 {
        return Ok(i64::MAX);
    }
    if bound <= i64::MIN as f64 {
        return Ok(i64::MIN);
    }
    Ok(bound.trunc() as i64)
}

pub fn grouped_window(
    limit: i64,
    page: i128,
    cursor_value: CursorValue,
    max_offset: Option<i64>,
) -> Result<GroupedWindow, PageError> {
    let stride = stride_or_limit(cursor_value, limit)?;
    // Same huge-page saturation as `offset_window`: only astronomically
    // huge pages can overflow `i128`, and any overflow is huge either way.
    let offset = match stride {
        Stride::Int(stride) => match page.checked_mul(stride) {
            Some(product) => saturate_offset(product),
            None => {
                if (page > 0) == (stride > 0) {
                    i64::MAX
                } else {
                    i64::MIN
                }
            }
        },
        Stride::Float(stride) => trunc_saturate(page as f64 * stride)?,
    };
    if let Some(max) = max_offset {
        if offset >= max {
            return Err(PageError::OffsetTooLarge);
        }
    }
    if offset < 0 {
        return Err(PageError::NegativeOffset);
    }
    let stop = match stride {
        Stride::Int(stride) => saturate_offset(offset as i128 + stride + 1),
        // Python adds the untruncated floats first and truncates once.
        Stride::Float(stride) => trunc_saturate(page as f64 * stride + stride + 1.0)?,
    };
    Ok(GroupedWindow { page, offset, stop })
}

/// Grouped `max_hits`: `0` for an empty window, else the ceil over the
/// largest group's filtered count.
pub fn grouped_max_hits(
    window_empty: bool,
    top_group_count: i64,
    limit: i64,
) -> Result<i64, PageError> {
    if window_empty {
        return Ok(0);
    }
    max_hits(top_group_count, limit)
}

/// The exact response `BasePaginator.paginate` returns, keys in order:
/// `grouped_by`, `sub_grouped_by`, `total_count`, `next_cursor`,
/// `prev_cursor`, `next_page_results`, `prev_page_results`, `count`,
/// `total_pages`, `total_results`, `extra_stats`, `results`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PageResponse<T: Serialize> {
    pub grouped_by: Option<String>,
    pub sub_grouped_by: Option<String>,
    pub total_count: i64,
    pub next_cursor: String,
    pub prev_cursor: String,
    pub next_page_results: bool,
    pub prev_page_results: bool,
    pub count: usize,
    pub total_pages: i64,
    pub total_results: i64,
    pub extra_stats: Option<Value>,
    pub results: T,
}

impl<T: Serialize> PageResponse<T> {
    pub fn to_json_value(&self) -> Value {
        serde_json::to_value(self).expect("PageResponse is serializable")
    }
}

// ---------------------------------------------------------------------------
// Grouping
// ---------------------------------------------------------------------------

/// `FIELD_MAPPER`: m2m group fields and the id-list key each row gains.
pub const FIELD_MAPPER: &[(&str, &str)] = &[
    ("labels__id", "label_ids"),
    ("assignees__id", "assignee_ids"),
    ("issue_module__module_id", "module_ids"),
];

/// Why grouping a window failed. Each variant is a Python exception the
/// views do not catch (`KeyError` / `AttributeError` → 500).
#[derive(Debug, Clone, PartialEq, Eq, ThisError)]
pub enum GroupError {
    #[error("row group is not a declared group: {0}")]
    UnknownGroup(String),
    #[error("row has no id")]
    MissingId,
    #[error("row has no group field: {0}")]
    MissingGroupField(String),
    #[error("group cells are malformed")]
    MalformedCells,
}

pub fn field_mapper_lookup(field: &str) -> Option<&'static str> {
    FIELD_MAPPER
        .iter()
        .find(|(key, _)| *key == field)
        .map(|(_, mapped)| *mapped)
}

/// Python `str(value)` for JSON scalars: `None` → `"None"`,
/// `True` → `"True"`, numbers render plainly, strings pass through.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// `__get_total_dict` (grouped): per-group totals where a zero count counts
/// as one (`1 if count == 0 else count`). Later duplicates accumulate.
pub fn total_dict(pairs: &[(String, i64)]) -> std::collections::HashMap<String, i64> {
    let mut totals = std::collections::HashMap::new();
    for (group, count) in pairs {
        let add = if *count == 0 { 1 } else { *count };
        *totals.entry(group.clone()).or_insert(0) += add;
    }
    totals
}

/// `__get_field_dict` (grouped): every declared group starts with empty
/// results and its total (`total_group_dict.get(str(field), 0)`).
pub fn field_dict(groups: &[String], totals: &std::collections::HashMap<String, i64>) -> Value {
    let mut map = serde_json::Map::new();
    for group in groups {
        let mut entry = serde_json::Map::new();
        entry.insert("results".to_owned(), Value::Array(Vec::new()));
        entry.insert(
            "total_results".to_owned(),
            totals
                .get(group)
                .copied()
                .map_or(Value::from(0), Value::from),
        );
        map.insert(group.clone(), Value::Object(entry));
    }
    Value::Object(map)
}

type Row = serde_json::Map<String, Value>;

/// Direct `result[field]` indexing: a missing key is Python's `KeyError`.
fn row_group_value(row: &Row, field: &str) -> Result<String, GroupError> {
    row.get(field)
        .map(py_str)
        .ok_or_else(|| GroupError::MissingGroupField(field.to_owned()))
}

/// `result.get(field)` access: a missing key reads as `None` / `"None"`.
fn row_group_value_or_none(row: &Row, field: &str) -> String {
    row.get(field)
        .map(py_str)
        .unwrap_or_else(|| "None".to_owned())
}

fn cell_results(cell: Option<&mut Value>) -> Result<&mut Vec<Value>, GroupError> {
    cell.and_then(|cell| cell.get_mut("results"))
        .and_then(Value::as_array_mut)
        .ok_or(GroupError::MalformedCells)
}

/// `__query_grouper` (grouped, non-m2m): rows land in their declared group.
/// The field reads via `.get` (missing → `"None"`); a value outside every
/// declared group is silently skipped (`if group_value in processed_results`).
pub fn query_grouper(
    rows: &[Row],
    group_field: &str,
    groups: &[String],
    totals: &std::collections::HashMap<String, i64>,
) -> Result<Value, GroupError> {
    let mut processed = match field_dict(groups, totals) {
        Value::Object(map) => map,
        _ => return Err(GroupError::MalformedCells),
    };
    for row in rows {
        let group = row_group_value_or_none(row, group_field);
        if let Some(entry) = processed.get_mut(&group) {
            cell_results(Some(entry))?.push(Value::Object(row.clone()));
        }
    }
    Ok(Value::Object(processed))
}

/// `__query_multi_grouper` (grouped, m2m): rows fan out to every group they
/// belong to, gain their `<mapped>_ids` key (`[]` when any group is `None`),
/// and repeat rows are appended once per group. Groups track only groups
/// seen in the window; a missing total renders `null`.
pub fn query_multi_grouper(
    rows: &[Row],
    group_field: &str,
    mapped_key: &str,
    totals: &std::collections::HashMap<String, i64>,
) -> Result<Value, GroupError> {
    use std::collections::{BTreeSet, HashMap};

    let mut membership: HashMap<String, BTreeSet<String>> = HashMap::new();
    for row in rows {
        let id = row.get("id").map(py_str).ok_or(GroupError::MissingId)?;
        let group = row_group_value(row, group_field)?;
        membership.entry(id).or_default().insert(group);
    }

    let mut processed: serde_json::Map<String, Value> = serde_json::Map::new();
    for row in rows {
        let id = row.get("id").map(py_str).ok_or(GroupError::MissingId)?;
        let group_ids: Vec<String> = membership
            .get(&id)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        let mut row = row.clone();
        if group_ids.iter().any(|g| g == "None") {
            row.insert(mapped_key.to_owned(), Value::Array(Vec::new()));
        } else {
            row.insert(
                mapped_key.to_owned(),
                Value::Array(group_ids.iter().map(|g| Value::from(g.clone())).collect()),
            );
        }
        for group_id in &group_ids {
            let entry = processed.entry(group_id.clone()).or_insert_with(|| {
                let mut entry = serde_json::Map::new();
                entry.insert("results".to_owned(), Value::Array(Vec::new()));
                entry.insert(
                    "total_results".to_owned(),
                    totals
                        .get(group_id)
                        .copied()
                        .map_or(Value::Null, Value::from),
                );
                Value::Object(entry)
            });
            let results = cell_results(Some(entry))?;
            let already = results
                .iter()
                .any(|existing| existing.get("id") == row.get("id"));
            if !already {
                results.push(Value::Object(row.clone()));
            }
        }
    }
    Ok(Value::Object(processed))
}

/// `process_results` for the grouped paginator: m2m group fields fan out,
/// plain fields bucket; an empty window is `{}`.
pub fn process_grouped_results(
    rows: &[Row],
    group_field: &str,
    groups: &[String],
    totals: &std::collections::HashMap<String, i64>,
) -> Result<Value, GroupError> {
    if rows.is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    match field_mapper_lookup(group_field) {
        Some(mapped) => query_multi_grouper(rows, group_field, mapped, totals),
        None => query_grouper(rows, group_field, groups, totals),
    }
}

/// Sub-grouped totals: group totals keep the `1-if-zero` rule; sub-group
/// totals overwrite plainly.
pub fn sub_total_dicts(
    group_pairs: &[(String, i64)],
    sub_pairs: &[(String, String, i64)],
) -> (
    std::collections::HashMap<String, i64>,
    std::collections::HashMap<String, std::collections::HashMap<String, i64>>,
) {
    let groups = total_dict(group_pairs);
    let mut subs: std::collections::HashMap<String, std::collections::HashMap<String, i64>> =
        std::collections::HashMap::new();
    for (group, sub, count) in sub_pairs {
        subs.entry(group.clone())
            .or_default()
            .insert(sub.clone(), *count);
    }
    (groups, subs)
}

/// `__get_field_dict` (sub-grouped): for every declared group, every known
/// sub-group starts empty with its total. A group absent from the sub-totals
/// yields an empty cell (`total_sub_group_dict.get(group, [])`).
pub fn sub_field_dict(
    groups: &[String],
    totals: &std::collections::HashMap<String, i64>,
    sub_totals: &std::collections::HashMap<String, std::collections::HashMap<String, i64>>,
) -> Result<Value, GroupError> {
    let mut map = serde_json::Map::new();
    for group in groups {
        let mut results = serde_json::Map::new();
        if let Some(subs) = sub_totals.get(group) {
            for (sub, total) in subs {
                let mut entry = serde_json::Map::new();
                entry.insert("results".to_owned(), Value::Array(Vec::new()));
                entry.insert("total_results".to_owned(), Value::from(*total));
                results.insert(sub.clone(), Value::Object(entry));
            }
        }
        let mut entry = serde_json::Map::new();
        entry.insert("results".to_owned(), Value::Object(results));
        entry.insert(
            "total_results".to_owned(),
            totals
                .get(group)
                .copied()
                .map_or(Value::from(0), Value::from),
        );
        map.insert(group.clone(), Value::Object(entry));
    }
    Ok(Value::Object(map))
}

/// `__query_multi_grouper` (sub-grouped): rows land in their group/sub-group
/// cell when both are declared (anything else is silently skipped); m2m
/// sides gain their `<mapped>_ids` keys.
pub fn sub_query_multi_grouper(
    rows: &[Row],
    group_field: &str,
    sub_group_field: &str,
    mut processed: serde_json::Map<String, Value>,
) -> Result<Value, GroupError> {
    use std::collections::{BTreeSet, HashMap};

    let mut group_membership: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut sub_membership: HashMap<String, BTreeSet<String>> = HashMap::new();
    let group_mapped = field_mapper_lookup(group_field);
    let sub_mapped = field_mapper_lookup(sub_group_field);
    for row in rows {
        let id = row.get("id").map(py_str).ok_or(GroupError::MissingId)?;
        if group_mapped.is_some() {
            group_membership
                .entry(id.clone())
                .or_default()
                .insert(row_group_value(row, group_field)?);
        }
        if sub_mapped.is_some() {
            sub_membership
                .entry(id)
                .or_default()
                .insert(row_group_value(row, sub_group_field)?);
        }
    }

    for row in rows {
        // The placement loop reads via `.get` (missing → `"None"`); only
        // the membership loop above uses direct indexing.
        let group_value = row_group_value_or_none(row, group_field);
        let sub_value = row_group_value_or_none(row, sub_group_field);
        let id = row.get("id").map(py_str).ok_or(GroupError::MissingId)?;
        let cell = processed
            .get_mut(&group_value)
            .and_then(|g| g.get_mut("results"))
            .and_then(|r| r.get_mut(&sub_value));
        if let Some(cell) = cell {
            let mut row = row.clone();
            if let Some(mapped) = group_mapped {
                let ids: Vec<String> = group_membership
                    .get(&id)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                row.insert(
                    mapped.to_owned(),
                    if ids.iter().any(|g| g == "None") {
                        Value::Array(Vec::new())
                    } else {
                        Value::Array(ids.iter().map(|g| Value::from(g.clone())).collect())
                    },
                );
            }
            if let Some(mapped) = sub_mapped {
                let ids: Vec<String> = sub_membership
                    .get(&id)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                row.insert(
                    mapped.to_owned(),
                    if ids.iter().any(|g| g == "None") {
                        Value::Array(Vec::new())
                    } else {
                        Value::Array(ids.iter().map(|g| Value::from(g.clone())).collect())
                    },
                );
            }
            cell_results(Some(cell))?.push(Value::Object(row));
        }
    }
    Ok(Value::Object(processed))
}

/// `__query_grouper` (sub-grouped): fields read via `.get`, cells index
/// directly; an undeclared group or sub-group is Python's `KeyError`.
pub fn sub_query_grouper(
    rows: &[Row],
    group_field: &str,
    sub_group_field: &str,
    mut processed: serde_json::Map<String, Value>,
) -> Result<Value, GroupError> {
    for row in rows {
        let group_value = row_group_value_or_none(row, group_field);
        let sub_value = row_group_value_or_none(row, sub_group_field);
        let cell = processed
            .get_mut(&group_value)
            .and_then(|g| g.get_mut("results"))
            .and_then(|r| r.get_mut(&sub_value))
            .ok_or_else(|| GroupError::UnknownGroup(format!("{group_value}/{sub_value}")))?;
        cell_results(Some(cell))?.push(Value::Object(row.clone()));
    }
    Ok(Value::Object(processed))
}

/// `process_results` for the sub-grouped paginator.
pub fn process_sub_grouped_results(
    rows: &[Row],
    group_field: &str,
    sub_group_field: &str,
    processed: serde_json::Map<String, Value>,
) -> Result<Value, GroupError> {
    if rows.is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    if field_mapper_lookup(group_field).is_some() || field_mapper_lookup(sub_group_field).is_some()
    {
        sub_query_multi_grouper(rows, group_field, sub_group_field, processed)
    } else {
        sub_query_grouper(rows, group_field, sub_group_field, processed)
    }
}

// ---------------------------------------------------------------------------
// SQL builders: the exact statement shapes the Python slicing compiles to.
// ---------------------------------------------------------------------------

/// The `ORDER BY` every paginator applies: the requested key (nulls last,
/// direction from the `-` prefix) and then `created_at` descending.
pub fn order_key(order_by: Option<&str>) -> (Option<String>, bool) {
    match order_by {
        None => (None, false),
        Some(key) => match key.strip_prefix('-') {
            Some(rest) => (Some(rest.to_owned()), true),
            None => (Some(key.to_owned()), false),
        },
    }
}

/// `queryset.order_by(key [DESC|ASC] NULLS LAST, -created_at)[offset:stop]`:
/// full rows, `LIMIT (stop - offset)` `OFFSET offset`. With `order_by=None`
/// Python skips ordering entirely (`if self.key:` is false), not even
/// `-created_at`.
pub fn offset_query(
    table: &str,
    order_by: Option<&str>,
    fetch: u64,
    offset: u64,
) -> SelectStatement {
    let (key, desc) = order_key(order_by);
    let mut query = Query::select();
    query.from(Alias::new(table)).column(Asterisk);
    if let Some(key) = key {
        query.order_by_with_nulls(
            Alias::new(key),
            if desc { Order::Desc } else { Order::Asc },
            NullOrdering::Last,
        );
        query.order_by(Alias::new("created_at"), Order::Desc);
    }
    query.limit(fetch).offset(offset);
    query
}

/// The `PARTITION BY <group[, sub-group]> ORDER BY ...` window the grouped
/// paginators annotate `ROW_NUMBER() OVER (...)` as `row_number`.
/// `partition` holds one (grouped) or two (sub-grouped) field names.
/// With `order_by=None` Python crashes unpacking the key (`F(*None)`), so
/// the builders error instead of emitting an unordered window.
pub fn partition_window(
    partition: &[&str],
    order_by: Option<&str>,
) -> Result<WindowStatement, PageError> {
    let (key, desc) = order_key(order_by);
    let Some(key) = key else {
        return Err(PageError::MissingOrderKey);
    };
    let mut window = WindowStatement::partition_by(Alias::new(partition[0]));
    for extra in &partition[1..] {
        window.add_partition_by(SimpleExpr::Column(Alias::new(*extra).into_column_ref()));
    }
    window.order_by_with_nulls(
        Alias::new(key),
        if desc { Order::Desc } else { Order::Asc },
        NullOrdering::Last,
    );
    window.order_by(Alias::new("created_at"), Order::Desc);
    Ok(window)
}

/// The grouped page: rows whose per-partition `row_number` falls in
/// `(offset, stop)`, ordered like the window. Django filters on the
/// annotation via a subquery; so does this builder.
pub fn grouped_page_query(
    table: &str,
    partition: &[&str],
    order_by: Option<&str>,
    offset: i64,
    stop: i64,
) -> Result<SelectStatement, PageError> {
    let (key, desc) = order_key(order_by);
    let Some(key) = key else {
        return Err(PageError::MissingOrderKey);
    };
    let mut inner = Query::select();
    inner
        .from(Alias::new(table))
        .column(Asterisk)
        .expr_window_as(
            Func::cust("ROW_NUMBER"),
            partition_window(partition, order_by)?,
            Alias::new("row_number"),
        );
    let mut outer = Query::select();
    outer
        .from_subquery(inner, Alias::new("paged"))
        .column(Asterisk)
        .and_where(Expr::col(Alias::new("row_number")).gt(offset))
        .and_where(Expr::col(Alias::new("row_number")).lt(stop));
    outer.order_by_with_nulls(
        Alias::new(key),
        if desc { Order::Desc } else { Order::Asc },
        NullOrdering::Last,
    );
    outer.order_by(Alias::new("created_at"), Order::Desc);
    Ok(outer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_query::PostgresQueryBuilder;

    fn sql(query: &SelectStatement) -> String {
        query.to_string(PostgresQueryBuilder)
    }

    // -- Cursor ------------------------------------------------------------

    #[test]
    fn cursor_display_matches_python_str() {
        assert_eq!(
            Cursor::new(CursorValue::Int(50), 0, false, true).to_string(),
            "50:0:0"
        );
        assert_eq!(
            Cursor::new(CursorValue::Int(50), 2, true, false).to_string(),
            "50:2:1"
        );
        assert_eq!(
            Cursor::new(CursorValue::Float(10.5), 0, false, false).to_string(),
            "10.5:0:0"
        );
        // Python str(10.0) is "10.0", not "10".
        assert_eq!(
            Cursor::new(CursorValue::Float(10.0), 1, false, true).to_string(),
            "10.0:1:0"
        );
    }

    #[test]
    fn float_formatting_matches_python_repr() {
        assert_eq!(py_float_str(10.0), "10.0");
        assert_eq!(py_float_str(10.5), "10.5");
        assert_eq!(py_float_str(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(py_float_str(1e16), "1e+16");
        assert_eq!(py_float_str(1e-5), "1e-05");
        assert_eq!(py_float_str(f64::INFINITY), "inf");
        assert_eq!(py_float_str(f64::NEG_INFINITY), "-inf");
        assert_eq!(py_float_str(f64::NAN), "nan");
    }

    #[test]
    fn sort_order_unquotes_exactly() {
        assert_eq!(
            unquote_sort_order(r#"{"a":1,"sort_order":"65535.0","b":[]}"#),
            r#"{"a":1,"sort_order":65535.0,"b":[]}"#
        );
        assert_eq!(
            unquote_sort_order(r#"[{"sort_order":"1e+20"}]"#),
            r#"[{"sort_order":1e+20}]"#
        );
        assert_eq!(unquote_sort_order(r#"{"x":"y"}"#), r#"{"x":"y"}"#);
    }

    #[test]
    fn negative_limit_is_a_server_error_like_python() {
        // Oracle: `results[:limit]` with a negative limit runs on the lazy
        // queryset, so Django raises `ValueError` — no slice-trim happens.
        let fetched: Vec<i64> = vec![1, 2, 3, 4, 5];
        assert_eq!(
            apply_offset_window(&fetched, -2),
            Err(PageError::NegativeSlice)
        );
        assert_eq!(apply_offset_window(&fetched, 2), Ok(vec![1, 2]));
        assert_eq!(apply_offset_window(&fetched, 99), Ok(vec![1, 2, 3, 4, 5]));
    }

    #[test]
    fn cursor_from_string_parses_and_round_trips() {
        let cursor = Cursor::from_string("50:3:1").unwrap();
        assert_eq!(cursor.value, CursorValue::Int(50));
        assert_eq!(cursor.offset, 3);
        assert!(cursor.is_prev);
        // from_string never sets has_results, so the cursor is falsy.
        assert!(!cursor.has_results_or_false());

        let float = Cursor::from_string("10.5:0:0").unwrap();
        assert_eq!(float.value, CursorValue::Float(10.5));

        // Oracle: `int()` never overflows, so a huge offset saturates to an
        // empty-page bound instead of rejecting the cursor.
        let huge = Cursor::from_string("99999999999999999999999:0:0").unwrap();
        assert_eq!(huge.value, CursorValue::Int(i64::MAX));
        let huge_neg = Cursor::from_string("-99999999999999999999999:0:0").unwrap();
        assert_eq!(huge_neg.value, CursorValue::Int(i64::MIN));

        for bad in ["50:0", "50:0:0:0", "x:0:0", "50:x:0", "50:0:x", ""] {
            assert_eq!(
                Cursor::from_string(bad),
                Err(PageError::InvalidCursor),
                "{bad}"
            );
        }
    }

    #[test]
    fn cursor_int_underscores_follow_pep_515() {
        // `int()` takes `_` only strictly between digits.
        for bad in ["1_:0:0", "1__0:0:0", "_1:0:0", "10:1_:0", "10:0:1__"] {
            assert_eq!(
                Cursor::from_string(bad),
                Err(PageError::InvalidCursor),
                "{bad}"
            );
        }
        let cursor = Cursor::from_string("1_0:2_0:1").unwrap();
        assert_eq!(cursor.value, CursorValue::Int(10));
        assert_eq!(cursor.offset, 20);
        assert!(cursor.is_prev);
    }

    #[test]
    fn cursor_accepts_unicode_decimal_digits() {
        // `int()` reads every Unicode decimal run; other numerics raise.
        let cursor = Cursor::from_string("١٠:0:0").unwrap();
        assert_eq!(cursor.value, CursorValue::Int(10));
        let cursor = Cursor::from_string("１０:１:０").unwrap();
        assert_eq!(cursor.value, CursorValue::Int(10));
        assert_eq!(cursor.offset, 1);
        assert!(!cursor.is_prev);
        let cursor = Cursor::from_string("1_١:0:0").unwrap();
        assert_eq!(cursor.value, CursorValue::Int(11));
        for bad in ["²:0:0", "½:0:0", "Ⅻ:0:0"] {
            assert_eq!(
                Cursor::from_string(bad),
                Err(PageError::InvalidCursor),
                "{bad}"
            );
        }
    }

    #[test]
    fn cursor_int_digit_cap_matches_backend_limit() {
        // The backend (Python 3.12, no override) caps `int(str)` at 4300
        // digits; below the cap huge magnitudes saturate to empty-page
        // bounds instead of rejecting the cursor.
        let ok = Cursor::from_string(&format!("{}:0:0", "9".repeat(4300))).unwrap();
        assert_eq!(ok.value, CursorValue::Int(i64::MAX));
        assert_eq!(
            Cursor::from_string(&format!("{}:0:0", "9".repeat(4301))),
            Err(PageError::InvalidCursor)
        );
        assert_eq!(
            Cursor::from_string(&format!("10:{}:0", "9".repeat(4301))),
            Err(PageError::InvalidCursor)
        );
        // Signs and separators are not digit characters.
        let ok = Cursor::from_string(&format!("+{}:0:0", "9".repeat(4300))).unwrap();
        assert_eq!(ok.value, CursorValue::Int(i64::MAX));
        let mid = format!("{}:0:0", "1".repeat(2150) + "_" + &"1".repeat(2150));
        let ok = Cursor::from_string(&mid).unwrap();
        assert_eq!(ok.value, CursorValue::Int(i64::MAX));
    }

    #[test]
    fn cursor_float_spelling_matches_cpython() {
        // `_` only between digits, anywhere in the float grammar.
        for bad in [
            "1_.5:0:0",
            "1._5:0:0",
            "1.5_:0:0",
            "1__0.5:0:0",
            "1.5e_5:0:0",
            "1_e5.0:0:0",
        ] {
            assert_eq!(
                Cursor::from_string(bad),
                Err(PageError::InvalidCursor),
                "{bad}"
            );
        }
        // Dotless exponent/special spellings take the `int()` path and raise.
        for bad in ["inf:0:0", "nan:0:0", "1e5:0:0", "Infinity:0:0"] {
            assert_eq!(
                Cursor::from_string(bad),
                Err(PageError::InvalidCursor),
                "{bad}"
            );
        }
        let float = Cursor::from_string("1_0.5:0:0").unwrap();
        assert_eq!(float.value, CursorValue::Float(10.5));
        let float = Cursor::from_string("١.٥:0:0").unwrap();
        assert_eq!(float.value, CursorValue::Float(1.5));
        let float = Cursor::from_string("1.5e1_0:0:0").unwrap();
        assert_eq!(float.value, CursorValue::Float(1.5e10));
        // `float()` has no digit cap: a dotted 5000-digit mantissa overflows
        // to `inf`, while the dotless twin hits the `int()` cap.
        assert_eq!(
            Cursor::from_string(&format!("{}:0:0", "9".repeat(5000))),
            Err(PageError::InvalidCursor)
        );
        let float = Cursor::from_string(&format!("{}.0:0:0", "9".repeat(5000))).unwrap();
        assert_eq!(float.value, CursorValue::Float(f64::INFINITY));
    }

    #[test]
    fn cursor_default_uses_per_page_as_value() {
        let cursor = Cursor::default_for(100);
        assert_eq!(cursor.to_string(), "100:0:0");
        assert!(!cursor.has_results_or_false());
    }

    // -- per_page ----------------------------------------------------------

    #[test]
    fn per_page_parsing_matches_get_per_page() {
        assert_eq!(parse_per_page(None, 100, 1000), Ok(100));
        assert_eq!(parse_per_page(Some("50"), 100, 1000), Ok(50));
        assert_eq!(
            parse_per_page(Some("x"), 100, 1000),
            Err(PageError::InvalidPerPage)
        );
        assert_eq!(
            parse_per_page(Some("2000"), 100, 1000),
            Err(PageError::PerPageTooLarge(1000))
        );
        // Ceiling is max(max_per_page, default_per_page).
        assert_eq!(parse_per_page(Some("1500"), 2000, 1000), Ok(1500));
        // Oracle: `int()` is unbounded, so a huge magnitude parses fine and
        // then trips the ceiling — it is `PerPageTooLarge`, not unparsable.
        assert_eq!(
            parse_per_page(Some("99999999999999999999999"), 100, 1000),
            Err(PageError::PerPageTooLarge(1000))
        );
        // Negatives pass the parser.
        assert_eq!(parse_per_page(Some("-5"), 100, 1000), Ok(-5));
        assert_eq!(
            PageError::PerPageTooLarge(1000).detail(),
            "Invalid per_page value. Cannot exceed 1000."
        );
        assert_eq!(
            PageError::InvalidPerPage.detail(),
            "Invalid per_page parameter."
        );
        assert_eq!(
            PageError::InvalidCursor.detail(),
            "Invalid cursor parameter."
        );
        assert_eq!(PageError::OffsetTooLarge.detail(), "Error in parsing");
    }

    #[test]
    fn per_page_underscore_spelling_matches_cpython() {
        assert_eq!(parse_per_page(Some("1_0"), 100, 1000), Ok(10));
        for bad in ["1_", "_1", "1__0", "+_1", "100_"] {
            assert_eq!(
                parse_per_page(Some(bad), 100, 1000),
                Err(PageError::InvalidPerPage),
                "{bad}"
            );
        }
    }

    #[test]
    fn per_page_accepts_unicode_decimal_digits() {
        assert_eq!(parse_per_page(Some("١٠"), 100, 1000), Ok(10));
        assert_eq!(parse_per_page(Some("１２"), 100, 1000), Ok(12));
        assert_eq!(parse_per_page(Some("१०"), 100, 1000), Ok(10));
        assert_eq!(parse_per_page(Some("١_٠"), 100, 1000), Ok(10));
    }

    #[test]
    fn per_page_huge_magnitude_classification_matches_backend() {
        // Below the 4300-digit `int()` cap a huge magnitude parses, then
        // trips the ceiling; past the cap `int()` itself raises.
        assert_eq!(
            parse_per_page(Some(&"9".repeat(39)), 100, 1000),
            Err(PageError::PerPageTooLarge(1000))
        );
        assert_eq!(
            parse_per_page(Some("170141183460469231731687303715884105727"), 100, 1000),
            Err(PageError::PerPageTooLarge(1000))
        );
        assert_eq!(
            parse_per_page(Some(&"9".repeat(4300)), 100, 1000),
            Err(PageError::PerPageTooLarge(1000))
        );
        assert_eq!(
            parse_per_page(Some(&"9".repeat(4301)), 100, 1000),
            Err(PageError::InvalidPerPage)
        );
        assert_eq!(
            parse_per_page(Some(&"9".repeat(5000)), 100, 1000),
            Err(PageError::InvalidPerPage)
        );
        // Huge negatives fall through to the clamp, like any negative.
        assert_eq!(
            parse_per_page(Some(&format!("-{}", "9".repeat(100))), 100, 1000),
            Ok(i64::MIN)
        );
        assert_eq!(
            parse_per_page(Some(&format!("-{}", "9".repeat(5000))), 100, 1000),
            Err(PageError::InvalidPerPage)
        );
    }

    #[test]
    fn cursor_and_per_page_strip_unicode_whitespace() {
        // `int()` strips `White_Space` (exactly Rust `trim()`), not just ASCII.
        let cursor = Cursor::from_string("\u{a0}10\u{a0}:\u{2003}0:\u{3000}0\u{3000}").unwrap();
        assert_eq!(cursor.value, CursorValue::Int(10));
        assert_eq!(parse_per_page(Some("\u{a0}20\u{2003}"), 100, 1000), Ok(20));
        // ... but U+180E, U+FEFF and NUL are not whitespace to either.
        for bad in ["\u{180e}20", "\u{feff}20", "\u{0}20"] {
            assert_eq!(
                parse_per_page(Some(bad), 100, 1000),
                Err(PageError::InvalidPerPage),
                "{bad:?}"
            );
        }
    }

    // -- offset window -----------------------------------------------------

    #[test]
    fn offset_window_first_page() {
        let window = offset_window(50, 0, CursorValue::Int(50), false, None).unwrap();
        assert_eq!(
            window,
            OffsetWindow {
                page: 0,
                offset: 0,
                stop: 51,
            }
        );
        assert_eq!(next_cursor(50, 0, true).to_string(), "50:1:0");
        assert_eq!(prev_cursor(50, 0).to_string(), "50:-1:1");
        assert!(!prev_cursor(50, 0).has_results_or_false());
    }

    #[test]
    fn next_prev_cursor_at_i64_limits_do_not_overflow() {
        // NEWPIDASH-345: `page + 1` overflowed at `i64::MAX` (panic in
        // debug, wrapped cursor in release). Django's ints are unbounded
        // and answer the empty page past the end.
        assert_eq!(
            next_cursor(1, 9223372036854775807, false).to_string(),
            "1:9223372036854775808:0"
        );
        assert_eq!(
            prev_cursor(1, 9223372036854775807).to_string(),
            "1:9223372036854775806:1"
        );
        assert_eq!(
            prev_cursor(1, -9223372036854775808).to_string(),
            "1:-9223372036854775809:1"
        );
        // Django's own `next` past the end parses back to the page it
        // names instead of collapsing onto `i64::MAX`.
        let echoed = Cursor::from_string("1:9223372036854775808:0").unwrap();
        assert_eq!(echoed.offset, 9223372036854775808i128);
        assert_eq!(
            next_cursor(1, echoed.offset, false).to_string(),
            "1:9223372036854775809:0"
        );
        // The window at the extreme still reads the empty page past the end.
        let window =
            offset_window(1, 9223372036854775807, CursorValue::Int(1), false, None).unwrap();
        assert_eq!(window.offset, i64::MAX);
        assert_eq!(window.stop, i64::MAX);
    }

    #[test]
    fn offset_window_back_walk_is_a_server_error() {
        // Oracle: `results[-(limit + 1):]` runs on the lazy queryset, whose
        // negative indexing raises `ValueError` — the walk never returns rows.
        assert_eq!(
            offset_window(50, 2, CursorValue::Int(25), true, None),
            Err(PageError::NegativeSlice)
        );
        assert_eq!(
            offset_window(50, 2, CursorValue::Float(25.0), true, None),
            Err(PageError::NegativeSlice)
        );
        // A matching value walks forward normally.
        let window = offset_window(50, 2, CursorValue::Int(50), true, None).unwrap();
        assert_eq!(window.offset, 100);
        assert_eq!(window.stop, 151);
        let fetched: Vec<i64> = (0..51).collect();
        assert_eq!(apply_offset_window(&fetched, 50).unwrap().len(), 50);
    }

    #[test]
    fn offset_window_errors() {
        assert_eq!(
            offset_window(10, 5, CursorValue::Int(10), false, Some(50)),
            Err(PageError::OffsetTooLarge)
        );
        assert_eq!(
            offset_window(10, -1, CursorValue::Int(10), false, None),
            Err(PageError::NegativeOffset)
        );
        // A negative stop (`limit < 0` with a non-negative offset) slices
        // with a negative bound: Django `ValueError`, not rows.
        assert_eq!(
            offset_window(-5, 0, CursorValue::Int(-5), false, None),
            Err(PageError::NegativeSlice)
        );
        // PIDASHCONV-1718: crafted negative per_page + negative cursor page
        // (`per_page=-3`, `cursor=-3:-2:0` => limit -3, page -2, offset 6,
        // stop 4). `queryset[6:4]` is an empty slice in Django but
        // `results[:limit]` with a negative limit always raises
        // `ValueError`, so every `limit < 0` is a 500. The window must error
        // before handlers cast `stop - offset` or slice `rows[start..stop]`.
        assert_eq!(
            offset_window(-3, -2, CursorValue::Int(-3), false, None),
            Err(PageError::NegativeSlice)
        );
        assert_eq!(
            offset_window(-1, 0, CursorValue::Int(-1), false, None),
            Err(PageError::NegativeSlice)
        );
        assert_eq!(max_hits(95, 50), Ok(2));
        assert_eq!(max_hits(100, 50), Ok(2));
        assert_eq!(max_hits(0, 50), Ok(0));
        assert_eq!(max_hits(10, 0), Err(PageError::ZeroLimit));
    }

    #[test]
    fn offset_window_saturates_huge_products_to_an_empty_page() {
        // Oracle: Python ints never overflow; a huge offset slices past the
        // end and reads an empty 200 page.
        let window = offset_window(
            1000,
            i64::MAX as i128,
            CursorValue::Int(i64::MAX),
            false,
            None,
        )
        .unwrap();
        assert_eq!(window.offset, i64::MAX);
        assert_eq!(window.stop, i64::MAX);
    }

    // -- grouped window ----------------------------------------------------

    #[test]
    fn grouped_window_strides_by_cursor_value() {
        // First page: cursor.value is 0, so width falls back to limit.
        let first = grouped_window(50, 0, CursorValue::Int(0), None).unwrap();
        assert_eq!(
            first,
            GroupedWindow {
                page: 0,
                offset: 0,
                stop: 51
            }
        );
        // Later pages stride by the cursor's own value, not the limit.
        let later = grouped_window(25, 2, CursorValue::Int(50), None).unwrap();
        assert_eq!(
            later,
            GroupedWindow {
                page: 2,
                offset: 100,
                stop: 151
            }
        );
        assert_eq!(grouped_max_hits(true, 999, 50), Ok(0));
        assert_eq!(grouped_max_hits(false, 95, 50), Ok(2));
    }

    #[test]
    fn grouped_window_float_stride_matches_python_or_semantics() {
        // Oracle: `(cursor.value or limit)` — `0.0` is falsy and falls back
        // to `limit`, exactly like `0`.
        let zero_float = grouped_window(50, 2, CursorValue::Float(0.0), None).unwrap();
        assert_eq!(zero_float.offset, 100);
        assert_eq!(zero_float.stop, 151);
        // Oracle: finite fractions truncate toward zero after the multiply
        // (Django's `int()` field prep), they do not error.
        let frac = grouped_window(50, 2, CursorValue::Float(10.5), None).unwrap();
        assert_eq!(frac.offset, 21);
        assert_eq!(frac.stop, 32);
        // Oracle: NaN poisons the multiply (`int()` raises `ValueError`) and
        // infinities overflow it (`OverflowError`) — both are 500s.
        for bad in [
            CursorValue::Float(f64::NAN),
            CursorValue::Float(f64::INFINITY),
            CursorValue::Float(f64::NEG_INFINITY),
        ] {
            assert_eq!(
                grouped_window(50, 0, bad, None),
                Err(PageError::NonFiniteCursor),
                "{bad:?}"
            );
        }
        // Oracle: a huge integral stride is a huge offset, i.e. an empty page.
        let huge = grouped_window(50, 1, CursorValue::Float(1e300), None).unwrap();
        assert_eq!(huge.offset, i64::MAX);
        assert_eq!(huge.stop, i64::MAX);
    }

    // -- envelope ----------------------------------------------------------

    #[test]
    fn envelope_has_all_twelve_keys_in_order() {
        let response = PageResponse {
            grouped_by: None,
            sub_grouped_by: None,
            total_count: 7,
            next_cursor: "50:1:0".to_owned(),
            prev_cursor: "50:-1:1".to_owned(),
            next_page_results: true,
            prev_page_results: false,
            count: 7,
            total_pages: 1,
            total_results: 7,
            extra_stats: None,
            results: vec![1, 2],
        };
        let rendered = serde_json::to_string(&response).unwrap();
        assert_eq!(
            rendered,
            r#"{"grouped_by":null,"sub_grouped_by":null,"total_count":7,"next_cursor":"50:1:0","prev_cursor":"50:-1:1","next_page_results":true,"prev_page_results":false,"count":7,"total_pages":1,"total_results":7,"extra_stats":null,"results":[1,2]}"#
        );
    }

    // -- grouping ----------------------------------------------------------

    fn row(pairs: &[(&str, Value)]) -> Row {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn plain_grouper_buckets_and_totals() {
        let rows = vec![
            row(&[
                ("id", Value::from("a")),
                ("state__group", Value::from("backlog")),
            ]),
            row(&[
                ("id", Value::from("b")),
                ("state__group", Value::from("started")),
            ]),
        ];
        let mut totals = std::collections::HashMap::new();
        totals.insert("backlog".to_owned(), 3);
        totals.insert("started".to_owned(), 1);
        let out = query_grouper(
            &rows,
            "state__group",
            &[
                "backlog".to_owned(),
                "started".to_owned(),
                "cancelled".to_owned(),
            ],
            &totals,
        )
        .unwrap();
        assert_eq!(out["backlog"]["results"].as_array().unwrap().len(), 1);
        assert_eq!(out["backlog"]["total_results"], Value::from(3));
        assert_eq!(out["cancelled"]["results"].as_array().unwrap().len(), 0);
        // Missing totals default to 0 (field_dict rule).
        assert_eq!(out["cancelled"]["total_results"], Value::from(0));
    }

    #[test]
    fn plain_grouper_skips_undeclared_groups() {
        // `paginator.py` guards with `if group_value in processed_results`:
        // rows outside every declared group vanish silently (only the
        // sub-grouped plain grouper indexes cells directly and raises).
        let rows = vec![
            row(&[
                ("id", Value::from("a")),
                ("state__group", Value::from("zzz")),
            ]),
            row(&[
                ("id", Value::from("b")),
                ("state__group", Value::from("backlog")),
            ]),
        ];
        let out = query_grouper(
            &rows,
            "state__group",
            &["backlog".to_owned()],
            &std::collections::HashMap::new(),
        )
        .unwrap();
        assert!(out.get("zzz").is_none());
        assert_eq!(out["backlog"]["results"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn total_dict_zero_counts_as_one() {
        let totals = total_dict(&[("a".to_owned(), 0), ("b".to_owned(), 4)]);
        assert_eq!(totals["a"], 1);
        assert_eq!(totals["b"], 4);
    }

    #[test]
    fn multi_grouper_fans_out_and_sets_id_keys() {
        let rows = vec![
            row(&[("id", Value::from("a")), ("labels__id", Value::from("l1"))]),
            row(&[("id", Value::from("a")), ("labels__id", Value::from("l2"))]),
            row(&[("id", Value::from("b")), ("labels__id", Value::Null)]),
        ];
        let mut totals = std::collections::HashMap::new();
        totals.insert("l1".to_owned(), 1);
        totals.insert("l2".to_owned(), 1);
        let out = query_multi_grouper(&rows, "labels__id", "label_ids", &totals).unwrap();
        assert_eq!(out["l1"]["results"].as_array().unwrap().len(), 1);
        assert_eq!(out["l2"]["results"].as_array().unwrap().len(), 1);
        // "None" group: the row gains an empty id list.
        assert_eq!(out["None"]["results"][0]["label_ids"], Value::Array(vec![]));
        // Sorted (deterministic) id lists.
        assert_eq!(
            out["l1"]["results"][0]["label_ids"],
            Value::Array(vec![Value::from("l1"), Value::from("l2")])
        );
        // A group with no total renders null.
        assert_eq!(out["None"]["total_results"], Value::Null);
    }

    #[test]
    fn grouped_process_results_empty_is_empty_object() {
        let out =
            process_grouped_results(&[], "state__group", &[], &std::collections::HashMap::new())
                .unwrap();
        assert_eq!(out, Value::Object(serde_json::Map::new()));
    }

    #[test]
    fn sub_field_dict_missing_group_is_an_empty_cell() {
        // `total_sub_group_dict.get(group, [])`: a group with no sub-totals
        // renders an empty results object and total 0, not an error.
        let out = sub_field_dict(
            &["g".to_owned()],
            &std::collections::HashMap::new(),
            &std::collections::HashMap::new(),
        )
        .unwrap();
        assert_eq!(out["g"]["results"], Value::Object(serde_json::Map::new()));
        assert_eq!(out["g"]["total_results"], Value::from(0));
    }

    #[test]
    fn sub_grouper_cells_rows() {
        let mut totals = std::collections::HashMap::new();
        totals.insert("g".to_owned(), 2);
        let mut sub_totals = std::collections::HashMap::new();
        sub_totals.insert("g".to_owned(), [("s".to_owned(), 2)].into_iter().collect());
        let processed = match sub_field_dict(&["g".to_owned()], &totals, &sub_totals).unwrap() {
            Value::Object(map) => map,
            _ => unreachable!(),
        };
        let rows = vec![row(&[
            ("id", Value::from("a")),
            ("state__group", Value::from("g")),
            ("priority", Value::from("s")),
        ])];
        let out =
            process_sub_grouped_results(&rows, "state__group", "priority", processed).unwrap();
        assert_eq!(
            out["g"]["results"]["s"]["results"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        // The plain sub-grouper indexes cells directly: an undeclared
        // group is Python's KeyError.
        let rows = vec![row(&[
            ("id", Value::from("a")),
            ("state__group", Value::from("zzz")),
            ("priority", Value::from("s")),
        ])];
        let processed = match sub_field_dict(&["g".to_owned()], &totals, &sub_totals).unwrap() {
            Value::Object(map) => map,
            _ => unreachable!(),
        };
        let err =
            process_sub_grouped_results(&rows, "state__group", "priority", processed).unwrap_err();
        assert_eq!(err, GroupError::UnknownGroup("zzz/s".to_owned()));
        // The m2m sub-grouper instead guards with `in` and skips silently.
        let rows = vec![row(&[
            ("id", Value::from("a")),
            ("labels__id", Value::from("zzz")),
            ("priority", Value::from("s")),
        ])];
        let processed = match sub_field_dict(&["g".to_owned()], &totals, &sub_totals).unwrap() {
            Value::Object(map) => map,
            _ => unreachable!(),
        };
        let out = process_sub_grouped_results(&rows, "labels__id", "priority", processed).unwrap();
        assert_eq!(
            out["g"]["results"]["s"]["results"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    // -- SQL ---------------------------------------------------------------

    #[test]
    fn offset_sql_orders_nulls_last_and_slices() {
        assert_eq!(
            sql(&offset_query("issue", Some("-sequence_id"), 51, 100)),
            r#"SELECT * FROM "issue" ORDER BY "sequence_id" DESC NULLS LAST, "created_at" DESC LIMIT 51 OFFSET 100"#
        );
        // Oracle: `order_by=None` skips ordering entirely (`if self.key:`
        // is false) — not even `-created_at`.
        assert_eq!(
            sql(&offset_query("issue", None, 51, 0)),
            r#"SELECT * FROM "issue" LIMIT 51 OFFSET 0"#
        );
    }

    #[test]
    fn grouped_sql_partitions_and_bounds_rows() {
        let rendered =
            sql(
                &grouped_page_query("issue", &["state__group"], Some("-sequence_id"), 100, 151)
                    .unwrap(),
            );
        assert!(rendered.contains(r#"ROW_NUMBER() OVER ( PARTITION BY "state__group" ORDER BY "sequence_id" DESC NULLS LAST, "created_at" DESC ) AS "row_number""#), "{rendered}");
        assert!(
            rendered.contains(r#""row_number" > 100 AND "row_number" < 151"#),
            "{rendered}"
        );
        // Oracle: the grouped builders unpack the key (`F(*None)`), so
        // `order_by=None` is a `TypeError` — a 500, not an unordered window.
        assert_eq!(
            grouped_page_query("issue", &["state__group"], None, 100, 151),
            Err(PageError::MissingOrderKey)
        );
        assert_eq!(
            partition_window(&["state__group"], None),
            Err(PageError::MissingOrderKey)
        );
    }
}

// ---- v2 cursor page (utils/global_paginator.py) ----

/// One v2 page: slice bounds plus rendered cursor strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V2Page {
    pub page_size: i64,
    pub start: i64,
    pub end: i64,
    pub prev_cursor: String,
    pub cursor: String,
    pub next_cursor: Option<String>,
    pub prev_page_results: bool,
    pub next_page_results: bool,
    pub total_pages: i64,
}

/// Why a v2 page failed: an unparsable cursor or a zero page size both
/// raise uncaught in Python (generic 500).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V2PageError;

pub fn v2_page(cursor: Option<&str>, total_results: i64) -> Result<V2Page, V2PageError> {
    let fail = || V2PageError;
    const MAX_LIMIT: i64 = 1000;
    let (size, current) = match cursor {
        None => (MAX_LIMIT, 0),
        Some(raw) => {
            let bits: Vec<&str> = raw.split(':').collect();
            if bits.len() != 3 {
                return Err(fail());
            }
            let size = bits[0].parse::<i64>().map_err(|_| fail())?;
            let current = bits[1].parse::<i64>().map_err(|_| fail())?;
            bits[2].parse::<i64>().map_err(|_| fail())?;
            (size, current)
        }
    };
    if size == 0 {
        // `ceil(total / 0)` raises in Python → generic 500.
        return Err(fail());
    }
    let page_size = size.min(MAX_LIMIT);
    // Both operands are non-negative here (`size == 0` returned above),
    // so this is exactly `math.ceil`.
    let total_pages =
        total_results.div_euclid(page_size) + i64::from(total_results.rem_euclid(page_size) != 0);
    // Python ints are unbounded: a huge cursor page renders an empty 200
    // page, so saturate instead of overflowing (`current * page_size` and
    // `current ± 1` panic in debug / wrap in release) and clamp the slice
    // to `total_results`.
    let start = if current > 0 {
        current.saturating_mul(page_size).min(total_results)
    } else {
        0
    };
    let end = start.saturating_add(page_size).min(total_results);
    let next_cursor = if end < total_results {
        Some(format!("{page_size}:{}:0", current.saturating_add(1)))
    } else {
        None
    };
    Ok(V2Page {
        page_size,
        start,
        end,
        prev_cursor: format!("{page_size}:{}:0", current.saturating_sub(1)),
        cursor: format!("{page_size}:{current}:0"),
        next_cursor: next_cursor.clone(),
        prev_page_results: current > 0,
        next_page_results: next_cursor.is_some(),
        total_pages,
    })
}
