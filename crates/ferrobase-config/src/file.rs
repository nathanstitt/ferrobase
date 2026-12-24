//! The configuration file `ferrobase.toml` (spec section 5.3).
//!
//! The file is opened one time and the checks read the open file (as the `.env` file is read): a link to a link is
//! refused, a FIFO does not hold the open, and the type, the owner, the mode and the size are the ones of the file
//! that is read, not of a name that can change. Each message names the path as given. The text of the file never goes
//! into a message, and a TOML error gives its line and column only.

use std::{
    collections::BTreeMap,
    io::Read as _,
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

use zeroize::Zeroizing;

use crate::{ConfigError, shown_key};

/// The name of the configuration file in the data directory.
pub const CONFIG_FILE: &str = "ferrobase.toml";
/// The largest configuration file that is read, in bytes (1 MiB).
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// The value at one dotted key of the file. `Debug` prints the variant only.
#[derive(Clone, PartialEq, Eq)]
pub enum FileValue {
    /// A string, an integer (its text) or a boolean (`true` or `false`).
    Text(String),
    /// An array of strings.
    List(Vec<String>),
    /// A table at this key: a layer can refuse a table below a key (spec ruling 36).
    Table,
}

impl std::fmt::Debug for FileValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileValue::Text(_) => f.write_str("Text"),
            FileValue::List(_) => f.write_str("List"),
            FileValue::Table => f.write_str("Table"),
        }
    }
}

/// A configuration file that passed its checks. `Debug` prints the path and the keys only.
#[derive(Clone)]
pub struct ConfigFile {
    path: PathBuf,
    entries: BTreeMap<String, FileValue>,
}

impl std::fmt::Debug for ConfigFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigFile").field("path", &self.path).field("keys", &self.entries.keys().collect::<Vec<_>>()).finish()
    }
}

fn refuse(message: String) -> ConfigError {
    ConfigError { message }
}

impl ConfigFile {
    /// Reads the file at `path`, with the checks for the user of this process.
    ///
    /// # Errors
    /// A `ConfigError` that names the path, when the file cannot be read or a check refuses it.
    pub fn read(path: &Path) -> Result<ConfigFile, ConfigError> {
        ConfigFile::read_as(path, nix::unistd::geteuid().as_raw())
    }

    /// Reads the file at `path`, with the checks for the user `euid`.
    ///
    /// A link is followed one time; the checks are on its target. The file is refused when it is not a regular file,
    /// its owner is neither `euid` nor 0, the group or others can write it, or it is larger than
    /// [`MAX_CONFIG_BYTES`].
    ///
    /// # Errors
    /// A `ConfigError` that names the path, when the file cannot be read or a check refuses it.
    pub fn read_as(path: &Path, euid: u32) -> Result<ConfigFile, ConfigError> {
        let text = read_checked(path, "configuration file", CONFIG_RULE, euid)?;
        let entries = parse(path, &text)?;
        Ok(ConfigFile { path: path.to_path_buf(), entries })
    }

    /// The file of this start: `given` when it is set (a missing file is an error), else `<data>/ferrobase.toml`
    /// when it exists, else `None`.
    ///
    /// # Errors
    /// A `ConfigError` that names the path, when the file cannot be read or a check refuses it.
    pub fn find(data: &Path, given: Option<&Path>) -> Result<Option<ConfigFile>, ConfigError> {
        if let Some(path) = given {
            return ConfigFile::read(path).map(Some);
        }
        let default = data.join(CONFIG_FILE);
        match std::fs::symlink_metadata(&default) {
            Ok(_) => ConfigFile::read(&default).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(refuse(format!("the configuration file {} cannot be read: {error}", default.display()))),
        }
    }

    /// The path as given, never the target of a link.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The dotted key of each leaf, and of each table.
    #[must_use]
    pub fn entries(&self) -> &BTreeMap<String, FileValue> {
        &self.entries
    }
}

/// The checks of a file of the operator beside the link, FIFO and type checks (ruling 20).
#[derive(Debug, Clone, Copy)]
pub struct FileRule {
    /// The most bytes.
    pub max_bytes: u64,
    /// True for a key: no bit for the group or others. False: no write bit for the group or others.
    pub private: bool,
}

/// Reads `path` with the checks of the configuration file and `rule`. Messages say "`the <what> <path> ...`".
///
/// # Errors
/// `ConfigError` with the path as given and the rule.
pub fn read_checked_file(path: &Path, what: &str, rule: FileRule) -> Result<Zeroizing<Vec<u8>>, ConfigError> {
    read_checked(path, what, rule, nix::unistd::geteuid().as_raw())
}

/// The rule of the configuration file: the group and others must not write it.
const CONFIG_RULE: FileRule = FileRule { max_bytes: MAX_CONFIG_BYTES, private: false };

/// A byte limit in the words of a message: whole MiB as MiB, else bytes.
fn limit_text(bytes: u64) -> String {
    if bytes != 0 && bytes.is_multiple_of(MAX_CONFIG_BYTES) {
        format!("{} MiB", bytes / MAX_CONFIG_BYTES)
    } else {
        format!("{bytes} bytes")
    }
}

/// The bytes of the file, after the checks on the open file.
fn read_checked(path: &Path, what: &str, rule: FileRule, euid: u32) -> Result<Zeroizing<Vec<u8>>, ConfigError> {
    let shown = path.display();
    let unreadable = |error: &dyn std::fmt::Display| refuse(format!("the {what} {shown} cannot be read: {error}"));
    let meta = std::fs::symlink_metadata(path).map_err(|error| unreadable(&error))?;
    let is_link = meta.file_type().is_symlink();
    let to_open = if is_link {
        let target = std::fs::read_link(path).map_err(|error| unreadable(&error))?;
        path.parent().unwrap_or_else(|| Path::new("")).join(target)
    } else {
        path.to_path_buf()
    };
    // `O_NOFOLLOW`: a link to a link is refused. `O_NONBLOCK`: a FIFO cannot hold the open; the type check refuses it.
    // `O_NOCTTY`: the open of a terminal device does not make it the terminal of this process.
    let flags = nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK | nix::fcntl::OFlag::O_NOCTTY;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(flags.bits()).open(&to_open).map_err(|error| {
        if is_link && error.raw_os_error() == Some(nix::errno::Errno::ELOOP as i32) {
            refuse(format!("the {what} {shown} is a link to a link, which is refused"))
        } else if is_link {
            refuse(format!("the {what} {shown} is a link whose target cannot be opened: {error}"))
        } else {
            unreadable(&error)
        }
    })?;
    let meta = file.metadata().map_err(|error| unreadable(&error))?;
    if !meta.is_file() {
        return Err(refuse(format!("the {what} {shown} is not a file")));
    }
    if meta.uid() != euid && meta.uid() != 0 {
        return Err(refuse(format!("the {what} {shown} has the owner {}, not the user of this process ({euid}) or root", meta.uid())));
    }
    if rule.private && meta.mode() & 0o077 != 0 {
        return Err(refuse(format!("the {what} {shown} has mode {:03o}; the group and others must have no access", meta.mode() & 0o777)));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(refuse(format!("the {what} {shown} has mode {:03o}; the group and others must not write it", meta.mode() & 0o777)));
    }
    let too_large = || refuse(format!("the {what} {shown} is larger than {}", limit_text(rule.max_bytes)));
    if meta.len() > rule.max_bytes {
        return Err(too_large());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(rule.max_bytes.saturating_add(1)).read_to_end(&mut bytes).map_err(|error| unreadable(&error))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > rule.max_bytes {
        return Err(too_large());
    }
    Ok(bytes)
}

/// The entries of the TOML text. An error never holds text of the file.
fn parse(path: &Path, bytes: &[u8]) -> Result<BTreeMap<String, FileValue>, ConfigError> {
    let shown = path.display();
    let text = std::str::from_utf8(bytes).map_err(|_| refuse(format!("the configuration file {shown} is not UTF-8 text")))?;
    let table = toml::from_str::<toml::Table>(text).map_err(|error| {
        let at = error.span().map(|span| {
            let before = &bytes[..span.start.min(bytes.len())];
            let line = before.iter().filter(|byte| **byte == b'\n').count() + 1;
            let column = before.len() - before.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1) + 1;
            format!(" at line {line}, column {column}")
        });
        refuse(format!("the configuration file {shown} is not valid TOML{}", at.unwrap_or_default()))
    })?;
    let mut entries = BTreeMap::new();
    walk(path, "", &table, &mut entries)?;
    Ok(entries)
}

/// Adds the leaves of `table`, and the table itself at each dotted key, to `entries`.
fn walk(path: &Path, prefix: &str, table: &toml::Table, entries: &mut BTreeMap<String, FileValue>) -> Result<(), ConfigError> {
    for (name, value) in table {
        let key = if prefix.is_empty() { name.clone() } else { format!("{prefix}.{name}") };
        let entry = match value {
            toml::Value::String(text) => FileValue::Text(text.clone()),
            toml::Value::Integer(number) => FileValue::Text(number.to_string()),
            toml::Value::Boolean(flag) => FileValue::Text(flag.to_string()),
            toml::Value::Array(items) => {
                let texts: Option<Vec<String>> = items.iter().map(|item| item.as_str().map(str::to_owned)).collect();
                FileValue::List(texts.ok_or_else(|| wrong_type(path, &key, "an array of something other than strings"))?)
            }
            toml::Value::Table(inner) => {
                walk(path, &key, inner, entries)?;
                FileValue::Table
            }
            // The reader keeps the text, and the float stays a float (`8080.0`, not `8080`), so that the key that owns
            // it decides: `log.sentry.sampleRate = 0.25` is read, `http.port = 8080.0` is refused by its key.
            toml::Value::Float(number) if number.is_finite() => FileValue::Text(format!("{number:?}")),
            toml::Value::Float(_) => return Err(wrong_type(path, &key, "a float that is not finite")),
            toml::Value::Datetime(_) => return Err(wrong_type(path, &key, "a date or time")),
        };
        // A quoted key with a dot (`"a.b"`) and a table path (`[a] b`) are two keys of TOML and one dotted key here.
        if entries.insert(key.clone(), entry).is_some() {
            return Err(refuse(format!("the key {} is given two times in the configuration file {}", shown_key(&key), path.display())));
        }
    }
    Ok(())
}

fn wrong_type(path: &Path, key: &str, what: &str) -> ConfigError {
    refuse(format!(
        "the key {} in the configuration file {} is {what}; a value is a string, a number, a boolean or an array of strings",
        shown_key(key),
        path.display()
    ))
}
