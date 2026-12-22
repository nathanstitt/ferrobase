//! The `.env` file of `serve` (spec section 24.1).
//!
//! Lines of `NAME=value`; a line that starts with `#` is a comment; a value can be in `"` or `'`; `$` is not expanded.
//! Only names that start with `FERROBASE_` are kept, and none goes into the process env. The file must be outside the
//! app directory and the prebuilt directory (the build reads those, and a file there can get into a bundle), and
//! no other user may read it. The file is opened one time, as the master key file is, and the checks read the open
//! file: not a link, a regular file, mode 0600 or 0400, the user of the process as its owner, and one name only (a second
//! name, a hard link, can be a file of the app). An error names the file and the line, never a value.
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};

use crate::error::{AuthError, AuthResult};

/// The largest `.env` file that is read: the file holds some settings, not data.
const MAX_BYTES: u64 = 1024 * 1024;

/// The text of the file at `path`, after the checks of the module documentation on the open file.
#[cfg(unix)]
fn read_checked(path: &Path) -> AuthResult<String> {
    let shown = path.display();
    let unreadable = |error: &dyn std::fmt::Display| AuthError::storage(format!("the .env file {shown} cannot be read: {error}"));
    // `O_NOFOLLOW`: a link is refused. `O_NONBLOCK`: a FIFO cannot hold the start; the file-type check refuses it.
    let flags = nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(flags.bits()).open(path).map_err(|error| unreadable(&error))?;
    let meta = file.metadata().map_err(|error| unreadable(&error))?;
    if !meta.is_file() {
        return Err(AuthError::invalid_config(format!("the .env file {shown} is not a file")));
    }
    let mode = meta.mode() & 0o777;
    // Ruling of the Task 5 review: a read-only file of the owner (0400) is as safe as 0600.
    if mode != 0o600 && mode != 0o400 {
        return Err(AuthError::invalid_config(format!("the .env file {shown} has mode {mode:03o}; set its mode to 0600 or 0400")));
    }
    let owner = nix::unistd::geteuid().as_raw();
    if meta.uid() != owner {
        return Err(AuthError::invalid_config(format!(
            "the .env file {shown} belongs to the user {}, not to the user of this process ({owner})",
            meta.uid()
        )));
    }
    if meta.nlink() != 1 {
        return Err(AuthError::invalid_config(format!(
            "the .env file {shown} has {} names (a hard link); a second name can be a file of the app: copy the file",
            meta.nlink()
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|error| unreadable(&error))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_BYTES {
        return Err(AuthError::invalid_config(format!("the .env file {shown} is larger than {MAX_BYTES} bytes")));
    }
    String::from_utf8(bytes).map_err(|_| AuthError::invalid_config(format!("the .env file {shown} is not UTF-8 text")))
}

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
/// `invalid_config`, with a message that names the file, when the file is inside `app` or `prebuilt`, fails a check of
/// the module documentation, or has a line that is not `NAME=value` (the message names the line number). `storage`
/// when it cannot be read.
pub fn read(path: &Path, app: &Path, prebuilt: Option<&Path>) -> AuthResult<BTreeMap<String, String>> {
    read_with(path, Some(app), prebuilt)
}

/// As [`read`], for a command that may have no app directory (`ferrobase auth` with no `--app`).
///
/// # Errors
///
/// As [`read`].
pub fn read_with(path: &Path, app: Option<&Path>, prebuilt: Option<&Path>) -> AuthResult<BTreeMap<String, String>> {
    let shown = path.display();
    let file = resolved(path);
    for (dir, what) in [(app, "the app directory"), (prebuilt, "the prebuilt directory")] {
        if let Some(dir) = dir
            && file.starts_with(resolved(dir))
        {
            return Err(AuthError::invalid_config(format!(
                "the .env file {shown} is inside {what}, which the build reads; move it, for example into the data directory"
            )));
        }
    }
    let text = read_checked(path)?;
    let mut values = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            return Err(AuthError::invalid_config(format!("the .env file {shown}: line {} is not NAME=value", index + 1)));
        };
        let name = name.trim();
        if !is_name(name) {
            return Err(AuthError::invalid_config(format!("the .env file {shown}: line {} does not start with a name", index + 1)));
        }
        if name.starts_with("FERROBASE_") {
            values.insert(name.to_string(), unquoted(value.trim()).to_string());
        }
    }
    Ok(values)
}
