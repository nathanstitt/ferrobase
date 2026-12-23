//! The environment that a remote command reads. The command reads it through [`Env`] only, never through
//! `std::env`, so that a test gives its own values and sets no variable of its own process.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fmt,
    path::PathBuf,
};

use crate::{error::RemoteError, exit::Exit};

/// The URL of the server of a context for one process. It needs [`ENV_TOKEN`] too.
pub const ENV_URL: &str = "FERROBASE_REMOTE_URL";
/// The token of a context for one process. It needs [`ENV_URL`] too, and goes only to that URL.
pub const ENV_TOKEN: &str = "FERROBASE_REMOTE_TOKEN";
/// The name of the stored context to use, in place of the current context of the file.
pub const ENV_CONTEXT: &str = "FERROBASE_REMOTE_CONTEXT";

/// The names that [`Env::process`] reads. The client reads no other variable.
const NAMES: [&str; 5] = [ENV_URL, ENV_TOKEN, ENV_CONTEXT, "HOME", "XDG_CONFIG_HOME"];

/// The environment variables of one run. `Debug` shows the names only: a value can be a token.
#[derive(Clone, Default)]
pub struct Env {
    vars: BTreeMap<String, OsString>,
}

impl Env {
    /// The variables of this process that the client reads.
    #[must_use]
    pub fn process() -> Env {
        let vars = NAMES.iter().filter_map(|name| std::env::var_os(name).map(|value| ((*name).to_owned(), value))).collect();
        Env { vars }
    }

    /// An environment of these pairs only (for tests and for a caller that has its own values).
    #[must_use]
    pub fn from_pairs(pairs: &[(&str, &str)]) -> Env {
        Env { vars: pairs.iter().map(|(name, value)| ((*name).to_owned(), OsString::from(value))).collect() }
    }

    /// The value of `name`, when it is set and not empty.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&OsStr> {
        self.vars.get(name).map(OsString::as_os_str).filter(|value| !value.is_empty())
    }

    /// The value of `name` as text, when it is set, not empty and UTF-8.
    #[must_use]
    pub fn text(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(OsStr::to_str)
    }

    /// The configuration directory of the client: `$XDG_CONFIG_HOME/ferrobase` on Linux when that variable is an
    /// absolute path, else `$HOME/.config/ferrobase` (spec 2b).
    ///
    /// # Errors
    ///
    /// `token_store` (exit 1) when `HOME` is not set or not absolute and no other directory applies.
    pub fn config_dir(&self) -> Result<PathBuf, RemoteError> {
        if cfg!(target_os = "linux")
            && let Some(base) = self.get("XDG_CONFIG_HOME").map(PathBuf::from).filter(|path| path.is_absolute())
        {
            return Ok(base.join("ferrobase"));
        }
        match self.get("HOME").map(PathBuf::from).filter(|path| path.is_absolute()) {
            Some(home) => Ok(home.join(".config").join("ferrobase")),
            None => Err(RemoteError::new(
                "token_store",
                "HOME is not set to an absolute path: the client has no configuration directory",
                Exit::Failure,
            )),
        }
    }
}

impl fmt::Debug for Env {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Env").field("names", &self.vars.keys().collect::<Vec<_>>()).finish()
    }
}
