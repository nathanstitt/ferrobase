//! The text keys of a sort or a compare that ignores case: [`fold`] (the Unicode default case fold) and [`natural`]
//! (the fold, with each run of ASCII digits written so that numbers sort by value). Each connection of
//! [`crate::connection`] has both as SQL functions, so `ORDER BY natural(x)` and `WHERE fold(x) = fold(?1)` work in raw
//! SQL. The client has the same two functions; `client/tests/fixtures/text-keys.json` holds the vectors that both sides
//! must give.
//!
//! `natural` gives the bytes of TinyCld's `NaturalKey`: the fold, then each run of ASCII digits with its leading zeros
//! trimmed, written as the count of the digits that are left (two decimal digits) and those digits. A run longer than
//! 99 digits keeps its first 99. A run of only zeros is `00`. So `A-2` and `a-02` give the same key `a-012`, and
//! `a-012` < `a-0210` (`A-2` before `A-10`) when the keys are compared by bytes.
use std::fmt::Write as _;

use rusqlite::{
    Connection,
    functions::{Context, FunctionFlags},
    types::ValueRef,
};

/// The most digits that `natural` keeps of one run: the count is written with two decimal digits.
const MAX_RUN_DIGITS: usize = 99;

/// The Unicode default case fold of `text` (full folding, not the Turkic one): `ß` and `ẞ` give `ss`, each sigma gives
/// `σ`, `İ` gives `i` with a combining dot.
#[must_use]
pub fn fold(text: &str) -> String {
    caseless::default_case_fold_str(text)
}

/// The natural sort key of `text`: [`fold`], then each run of ASCII digits as the count of its digits after the leading
/// zeros are trimmed (two decimal digits, at most 99) and those digits. A digit of another script stays text.
#[must_use]
pub fn natural(text: &str) -> String {
    let folded = fold(text);
    let mut key = String::with_capacity(folded.len() + 8);
    let mut rest = folded.as_str();
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        key.push_str(&rest[..start]);
        let run = &rest[start..];
        let end = run.find(|c: char| !c.is_ascii_digit()).unwrap_or(run.len());
        let digits = run[..end].trim_start_matches('0');
        // Each byte of `digits` is an ASCII digit, so a byte index is a char boundary.
        let kept = &digits[..digits.len().min(MAX_RUN_DIGITS)];
        // A write to a `String` cannot fail.
        let _ = write!(key, "{:02}", kept.len());
        key.push_str(kept);
        rest = &run[end..];
    }
    key.push_str(rest);
    key
}

/// Registers `fold(x)` and `natural(x)` on `conn`, both UTF-8, deterministic and innocuous (pure functions of their
/// argument, so an index or a view may call them also with `trusted_schema` off). NULL gives NULL; an integer is read as
/// its decimal text; a blob is read as UTF-8 text. A blob that is not UTF-8 and a real number fail the statement: Rust,
/// SQLite and JS each write a real as other text, so the caller casts it to text first.
///
/// # Errors
///
/// SQLite cannot register a function.
pub(crate) fn register_text_functions(conn: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_INNOCUOUS;
    conn.create_scalar_function("fold", 1, flags, |ctx| apply(ctx, "fold", fold))?;
    conn.create_scalar_function("natural", 1, flags, |ctx| apply(ctx, "natural", natural))
}

/// `key` of the one argument of `ctx` as text, or `None` for NULL.
fn apply(ctx: &Context<'_>, name: &str, key: fn(&str) -> String) -> rusqlite::Result<Option<String>> {
    match ctx.get_raw(0) {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(value) => Ok(Some(key(&value.to_string()))),
        ValueRef::Real(_) => Err(refused(name, "a real number")),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => Ok(Some(key(text))),
            Err(_) => Err(refused(name, "a value that is not UTF-8 text")),
        },
    }
}

/// The error of an argument that `name` does not take.
fn refused(name: &str, what: &str) -> rusqlite::Error {
    rusqlite::Error::UserFunctionError(format!("{name} takes text, not {what}: CAST the value AS TEXT first").into())
}
