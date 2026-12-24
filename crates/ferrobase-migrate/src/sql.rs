//! The two functions that put text from outside into SQL: [`literal`] for a value and [`ident`] for a name.
//!
//! Every other module of this crate builds SQL only through these two functions, so that a value or
//! a name can never change the structure of a statement.
//!
//! Decisions:
//! - A literal is one SQL literal (with a sign for a negative number), never an expression, so that
//!   it is legal everywhere a value goes, also in `ALTER TABLE ADD COLUMN ... DEFAULT` on a table with
//!   rows (SQLite refuses a default that is not constant there). It is in the normal form of
//!   [`crate::lex::normalize`]: `normalize(literal(v)) == literal(v)`. The shape reader compares a column `DEFAULT` by its normal form, so a default that the generator
//!   writes reads back as the same text.
//! - A real is written with Rust's shortest round-trip formatting, which always has a `.` or an exponent
//!   (`1.0`, `1e300`, `5e-324`), so that SQLite reads a REAL and never an INTEGER. SQLite's own
//!   text-to-real conversion is not correctly rounded for large and small exponents (about one value in
//!   three beyond 1e100 or below 1e-50 reads back one unit off), so when the bundled SQLite does not
//!   read the short text back exactly, the literal is another decimal text, with more digits or a
//!   neighbouring last digit, that it does read exactly (see `decimal_search`). A value with no such
//!   text is refused with `LiteralError::NotRepresentable`; none is known. NaN and the infinities have no
//!   SQL literal and are refused.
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
    /// No decimal text that the bundled SQLite reads back as exactly this real was found.
    #[error("the real value {0} has no decimal text that SQLite reads back exactly")]
    NotRepresentable(String),
    /// The real is NaN or an infinity.
    #[error("the real value {0} cannot be a SQL literal; only finite numbers can")]
    NotFinite(String),
}

/// The SQL literal of a value: `NULL`, `0` or `1` for a boolean, a decimal integer, a real that SQLite
/// reads back as the same `f64`, or quoted text. A `json` value becomes its compact JSON text, quoted.
///
/// # Errors
///
/// Text with a NUL character; a real that is NaN or infinite, or that has no decimal text that the
/// bundled SQLite reads back exactly.
pub fn literal(value: &Value) -> Result<String, LiteralError> {
    Ok(match value {
        Value::Null => "NULL".to_string(),
        Value::Bool(flag) => i64::from(*flag).to_string(),
        Value::Int(int) => int.to_string(),
        Value::Real(real) => real_literal(*real)?,
        Value::Text(text) => quoted(text)?,
        Value::Json(json) => quoted(&json.to_string())?,
        // A literal comes from a schema default or a backfill, never from a stored row; the text is the JSON as is.
        Value::StoredJson(json) => quoted(json.text())?,
    })
}

/// Rust's `{:?}` of a finite `f64` is the shortest text that a correctly rounded parser reads back as
/// the same value, and it always has a `.` or an `e`. SQLite's parser is not correctly rounded far from
/// 1 (it scales by powers of ten in double-double arithmetic), so the bundled SQLite reads the text
/// back; when the value differs, [`decimal_search`] looks for another decimal text that it reads exactly.
fn real_literal(real: f64) -> Result<String, LiteralError> {
    if !real.is_finite() {
        return Err(LiteralError::NotFinite(real.to_string()));
    }
    let text = format!("{real:?}");
    debug_assert!(text.contains(['.', 'e']), "a real literal must not read as an integer: {text}");
    if sqlite_reads(&text) == Some(real.to_bits()) {
        return Ok(text);
    }
    decimal_search(real).ok_or(LiteralError::NotRepresentable(text))
}

/// The bits of the real that the bundled SQLite reads from `text`, or `None` when it cannot.
fn sqlite_reads(text: &str) -> Option<u64> {
    thread_local! {
        static CONN: Option<rusqlite::Connection> = ferrobase_data::connection::open_in_memory().ok();
    }
    CONN.with(|conn| conn.as_ref()?.query_row(&format!("SELECT {text}"), [], |r| r.get::<_, f64>(0)).ok().map(f64::to_bits))
}

/// How far from the correctly rounded significand the search goes, in units of its last digit. SQLite reads a subnormal
/// several units of its last place too low: the real `f64::from_bits(13176248375856879)` has no text within 40 units
/// (its first exact texts are 51 units below at 18 digits and 251 below at 19), so the window is wide.
const SEARCH_STEPS: i128 = 700;

/// The first decimal text `d.ddde<exp>` that the bundled SQLite reads as exactly `real`: for each count
/// of significant digits from the shortest form's count up to 19 (SQLite uses at most 19), the
/// correctly rounded significand, then its neighbours at 1, 2, ... `SEARCH_STEPS` units of the last
/// digit, below first. The order is fixed, so the output is deterministic. A test of 20 000 random
/// doubles (half of them subnormal) found a text for each.
fn decimal_search(real: f64) -> Option<String> {
    let sign = if real.is_sign_negative() { "-" } else { "" };
    let shortest_digits = format!("{:e}", real.abs()).split('e').next().map_or(1, |m| m.chars().filter(char::is_ascii_digit).count());
    for digits in shortest_digits.max(1)..=19 {
        let rounded = format!("{:.*e}", digits - 1, real.abs());
        let (mantissa, exponent) = rounded.split_once('e')?;
        let significand: i128 = mantissa.replace('.', "").parse().ok()?;
        let exponent: i64 = exponent.parse().ok()?;
        for step in 0..=SEARCH_STEPS {
            let candidates = if step == 0 { vec![significand] } else { vec![significand - step, significand + step] };
            for candidate in candidates.into_iter().filter(|candidate| *candidate > 0) {
                let text = candidate.to_string();
                // A carry (999 + 1) or a borrow (100 - 1) changes the number of digits.
                let shift = i64::try_from(text.len()).ok()? - i64::try_from(digits).ok()?;
                let (head, tail) = text.split_at(1);
                let tail = if tail.is_empty() { String::new() } else { format!(".{tail}") };
                let literal = format!("{sign}{head}{tail}e{}", exponent + shift);
                if sqlite_reads(&literal) == Some(real.to_bits()) {
                    return Some(literal);
                }
            }
        }
    }
    None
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
