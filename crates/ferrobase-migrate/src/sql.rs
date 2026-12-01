//! The two functions that put text from outside into SQL: [`literal`] for a value and [`ident`] for a name.
//!
//! Every other module of this crate builds SQL only through these two functions, so that a value or
//! a name can never change the structure of a statement.
//!
//! Decisions:
//! - A literal is in the normal form of [`crate::lex::normalize`]: `normalize(literal(v)) == literal(v)`,
//!   except that the normal form of the exact real expression (below) drops its outer parentheses.
//!   The shape reader compares a column `DEFAULT` by its normal form, so a default that the generator
//!   writes reads back as the same text.
//! - A real is written with Rust's shortest round-trip formatting, which always has a `.` or an exponent
//!   (`1.0`, `1e300`, `5e-324`), so that SQLite reads a REAL and never an INTEGER. SQLite's own
//!   text-to-real conversion is not correctly rounded for large and small exponents (about one value in
//!   three beyond 1e100 or below 1e-50 reads back one unit off), so when the bundled SQLite does not
//!   read the short text back exactly, the literal is an exact expression such as
//!   `(4503599627370497.0 / 4611686018427387904 / 1024)` (see `exact_real`), in parentheses so that it
//!   is one operand anywhere. NaN and the infinities have no SQL literal and are refused.
//! - `i64::MIN` is written as `-9223372036854775808`: SQLite 3.50 reads that text as an integer (a test
//!   asserts it), so no expression form is needed.
//! - Text is single-quoted with each `'` doubled. Text with a NUL character is refused: SQLite ends a
//!   string at NUL in some APIs, so the value would not round-trip.
//! - A `json` value is its compact JSON text, quoted as text: that is how the database stores it.

use ferrobase_data::Value;

/// Why a value has no SQL literal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LiteralError {
    /// The text holds a NUL character.
    #[error("a text value with a NUL character cannot be a SQL literal")]
    Nul,
    /// The real is NaN or an infinity.
    #[error("the real value {0} cannot be a SQL literal; only finite numbers can")]
    NotFinite(String),
}

/// The SQL literal of a value: `NULL`, `0` or `1` for a boolean, a decimal integer, a real that SQLite
/// reads back as the same `f64`, or quoted text. A `json` value becomes its compact JSON text, quoted.
///
/// # Errors
///
/// Text with a NUL character, and a real that is NaN or infinite.
pub fn literal(value: &Value) -> Result<String, LiteralError> {
    Ok(match value {
        Value::Null => "NULL".to_string(),
        Value::Bool(flag) => i64::from(*flag).to_string(),
        Value::Int(int) => int.to_string(),
        Value::Real(real) => real_literal(*real)?,
        Value::Text(text) => quoted(text)?,
        Value::Json(json) => quoted(&json.to_string())?,
    })
}

/// Rust's `{:?}` of a finite `f64` is the shortest text that reads back as the same value in a
/// correctly rounded parser, and it always has a `.` or an `e`. SQLite's parser is not correctly
/// rounded far from 1 (it scales by powers of ten in double-double arithmetic), so the bundled SQLite
/// reads the text back, and when the value differs the literal is the exact expression of
/// [`exact_real`] instead.
fn real_literal(real: f64) -> Result<String, LiteralError> {
    if !real.is_finite() {
        return Err(LiteralError::NotFinite(real.to_string()));
    }
    let text = format!("{real:?}");
    debug_assert!(text.contains(['.', 'e']), "a real literal must not read as an integer: {text}");
    Ok(if sqlite_reads(&text) == Some(real.to_bits()) { text } else { exact_real(real) })
}

/// The bits of the real that the bundled SQLite reads from `text`, or `None` when it cannot.
fn sqlite_reads(text: &str) -> Option<u64> {
    thread_local! {
        static CONN: Option<rusqlite::Connection> = rusqlite::Connection::open_in_memory().ok();
    }
    CONN.with(|conn| conn.as_ref()?.query_row(&format!("SELECT {text}"), [], |r| r.get::<_, f64>(0)).ok().map(f64::to_bits))
}

/// 2^62, the largest power of two that is an `i64` literal.
const TWO_TO_62: &str = "4611686018427387904";

/// An expression that SQLite evaluates to exactly `real`: `M.0 * 2^62 * ... * 2^r` or
/// `M.0 / 2^62 / ... / 2^r`, where `M` is the integer significand (below 2^53, so `M.0` reads
/// exactly) and each power of two is an integer literal (also exact). Each step is exact: the
/// intermediate values have the significand of `real` and an exponent between 0 and that of `real`,
/// so they are representable. It is in parentheses, so that it is one operand wherever it goes,
/// also after `DEFAULT`.
fn exact_real(real: f64) -> String {
    let bits = real.to_bits();
    let biased = i64::try_from((bits >> 52) & 0x7ff).unwrap_or_default();
    let fraction = bits & ((1 << 52) - 1);
    let (mut significand, mut exponent) = if biased == 0 { (fraction, -1074) } else { (fraction | (1 << 52), biased - 1075) };
    while significand != 0 && significand % 2 == 0 {
        significand /= 2;
        exponent += 1;
    }
    let sign = if real.is_sign_negative() { "-" } else { "" };
    let mut text = format!("{sign}{significand}.0");
    let operator = if exponent >= 0 { " * " } else { " / " };
    let mut remaining = exponent.unsigned_abs();
    while remaining >= 62 {
        text.push_str(operator);
        text.push_str(TWO_TO_62);
        remaining -= 62;
    }
    if remaining > 0 {
        text.push_str(operator);
        text.push_str(&(1u64 << remaining).to_string());
    }
    if text.contains(' ') { format!("({text})") } else { text }
}

fn quoted(text: &str) -> Result<String, LiteralError> {
    if text.contains('\0') {
        return Err(LiteralError::Nul);
    }
    Ok(format!("'{}'", text.replace('\'', "''")))
}

/// The quoted SQL identifier of a name: `"name"`, with each `"` doubled. It is correct for any text.
#[must_use]
pub fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
