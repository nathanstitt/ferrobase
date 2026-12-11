//! The `.env` file of `serve` (spec section 24.1).
//!
//! Lines of `NAME=value`; a line that starts with `#` is a comment; a value can be in `"` or `'`; `$` is not expanded.
//! Only names that start with `FERROBASE_` are kept, and none goes into the process env. The file must be outside the
//! app directory and the prebuilt directory (the build reads those, and a file there can get into a bundle), and
//! no other user may read it. An error names the file and the line, never a value.
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use crate::error::{AuthError, AuthResult};

/// The path with its symbolic links resolved, or the path as it is when it cannot be resolved.
fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// True for a name of the form `[A-Za-z_][A-Za-z0-9_]*`.
fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The value with one pair of matching quotes removed.
fn unquoted(value: &str) -> &str {
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return &value[1..value.len() - 1];
        }
    }
    value
}

/// Reads the `FERROBASE_` values of the `.env` file at `path`.
///
/// # Errors
///
/// `storage`, with a message that names the file, when the file is inside `app` or `prebuilt`, can be read by another
/// user, cannot be read, or has a line that is not `NAME=value` (the message names the line number).
pub fn read(path: &Path, app: &Path, prebuilt: Option<&Path>) -> AuthResult<BTreeMap<String, String>> {
    let shown = path.display();
    let file = resolved(path);
    for (dir, what) in [(Some(app), "the app directory"), (prebuilt, "the prebuilt directory")] {
        if let Some(dir) = dir
            && file.starts_with(resolved(dir))
        {
            return Err(AuthError::storage(format!(
                "the .env file {shown} is inside {what}, which the build reads; move it, for example into the data directory"
            )));
        }
    }
    let meta = std::fs::metadata(path).map_err(|error| AuthError::storage(format!("the .env file {shown} cannot be read: {error}")))?;
    if !meta.is_file() {
        return Err(AuthError::storage(format!("the .env file {shown} is not a file")));
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(AuthError::storage(format!(
            "the .env file {shown} has mode {mode:03o}, so another user can read it; set its mode to 0600"
        )));
    }
    let text =
        std::fs::read_to_string(path).map_err(|error| AuthError::storage(format!("the .env file {shown} cannot be read: {error}")))?;
    let mut values = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            return Err(AuthError::storage(format!("the .env file {shown}: line {} is not NAME=value", index + 1)));
        };
        let name = name.trim();
        if !is_name(name) {
            return Err(AuthError::storage(format!("the .env file {shown}: line {} does not start with a name", index + 1)));
        }
        if name.starts_with("FERROBASE_") {
            values.insert(name.to_string(), unquoted(value.trim()).to_string());
        }
    }
    Ok(values)
}
