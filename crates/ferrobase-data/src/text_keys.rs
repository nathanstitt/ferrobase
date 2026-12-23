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
        key.push_str(&format!("{:02}", kept.len()));
        key.push_str(kept);
        rest = &run[end..];
    }
    key.push_str(rest);
    key
}

/// Registers `fold(x)` and `natural(x)` on `conn`, both UTF-8 and deterministic. NULL gives NULL; an integer or a real
/// number is read as its text; a blob is read as UTF-8 text, and a blob that is not UTF-8 fails the statement.
///
/// # Errors
///
/// SQLite cannot register a function.
pub(crate) fn register_text_functions(conn: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("fold", 1, flags, |ctx| apply(ctx, "fold", fold))?;
    conn.create_scalar_function("natural", 1, flags, |ctx| apply(ctx, "natural", natural))
}

/// `key` of the one argument of `ctx` as text, or `None` for NULL.
fn apply(ctx: &Context<'_>, name: &str, key: fn(&str) -> String) -> rusqlite::Result<Option<String>> {
    let text = match ctx.get_raw(0) {
        ValueRef::Null => return Ok(None),
        ValueRef::Integer(value) => value.to_string(),
        // Rust's shortest text that reads back as the same number, with `.0` on a whole number as SQLite writes it.
        ValueRef::Real(value) => format!("{value:?}"),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => return Ok(Some(key(text))),
            Err(_) => return Err(rusqlite::Error::UserFunctionError(format!("{name}: the value is not UTF-8 text").into())),
        },
    };
    Ok(Some(key(&text)))
}
