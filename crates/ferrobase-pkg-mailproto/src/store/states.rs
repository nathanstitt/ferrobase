//! The changes of a state row by the package for a user (spec 9.1, 18): the keywords of a row.

use ferrobase_data::Value;
use ferrobase_packages::package_data::PackageData;

use crate::rows::STATES;
use crate::store::deliver::{StoreError, row_of};

/// The most keywords of one state row (spec 9.1; IMAP STORE answers `NO [LIMIT]` above it).
pub const MAX_KEYWORDS: usize = 32;

/// The `keywords` text of `keywords`: the names with one space between, each one time, in the order given.
///
/// # Errors
/// `Keywords` for more than [`MAX_KEYWORDS`] names, and for a name that is empty or holds white space or a control
/// character.
pub fn keywords_text(keywords: &[String]) -> Result<String, StoreError> {
    let mut names: Vec<&str> = Vec::new();
    for name in keywords {
        if name.is_empty() || name.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(StoreError::Keywords);
        }
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    if names.len() > MAX_KEYWORDS {
        return Err(StoreError::Keywords);
    }
    Ok(names.join(" "))
}

/// Blocking. Sets the keywords of the state row `state`, with `version` when the caller read one. `data` is the handle
/// of the user (`as_user`): the rules of `states` decide (spec 15.1).
///
/// # Errors
/// `Keywords` as [`keywords_text`] (nothing is written); `Data` for the refusals of the write.
pub fn set_keywords(data: &PackageData, state: &str, keywords: &[String], version: Option<i64>) -> Result<(), StoreError> {
    let text = keywords_text(keywords)?;
    data.update(STATES, state, row_of(vec![("keywords", Value::Text(text))]), version)?;
    Ok(())
}
