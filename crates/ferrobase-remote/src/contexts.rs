//! The contexts of the client and the order of choice of a context and its credential (spec 2b "Contexts", "Order of
//! choice").
//!
//! `contexts.toml` in the configuration directory holds `current` and one table for each context (`url`, `user`,
//! `made_by_login`, `token_store`). It never holds a credential: the credential is in the store of the context.

use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    env::{ENV_CONTEXT, ENV_TOKEN, ENV_URL, Env},
    error::RemoteError,
    exit::Exit,
    private_fs,
    store::{Credential, CredentialStore, StoreKind},
};

/// The name of the contexts file in the configuration directory.
pub const CONTEXTS_FILE: &str = "contexts.toml";

/// The longest name of a context.
pub const MAX_NAME_CHARS: usize = 64;

/// The command that stores a credential, for the hint of `not_signed_in`.
const LOGIN_HINT: &str = "ferrobase remote login --context <name> --url <url> --token-stdin";

/// The contexts file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextsFile {
    /// The context to use when no flag and no variable chooses one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// The contexts, by name.
    #[serde(default)]
    pub contexts: BTreeMap<String, ContextEntry>,
}

/// One context: a server and a user. Its credential is in the store that `token_store` names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextEntry {
    /// The URL (the origin) of the server.
    pub url: String,
    /// The email of the user, when the client knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// `true` when `login` made the credential (so `logout` revokes it on the server).
    #[serde(default)]
    pub made_by_login: bool,
    /// The store of the credential.
    pub token_store: StoreKind,
}

/// The `token_store` error (exit 1) with `message`.
fn file_error(message: impl Into<String>) -> RemoteError {
    RemoteError::new("token_store", message, Exit::Failure)
}

impl ContextsFile {
    /// Reads `contexts.toml` of the configuration directory `config_dir`; an empty file when there is none.
    ///
    /// # Errors
    ///
    /// `token_store` when the file is not private (see [`private_fs::read_private`]), does not parse, or has a context
    /// name that is not valid.
    pub fn load(config_dir: &Path) -> Result<ContextsFile, RemoteError> {
        let path = config_dir.join(CONTEXTS_FILE);
        let Some(bytes) = private_fs::read_private(&path)? else {
            return Ok(ContextsFile::default());
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| file_error(format!("{} is not UTF-8 text", path.display())))?;
        let file: ContextsFile = toml::from_str(text).map_err(|error| parse_error(&path, text, &error))?;
        for name in file.contexts.keys().chain(file.current.as_ref()) {
            check_name(name).map_err(|error| file_error(format!("{}: {}", path.display(), error.message)))?;
        }
        Ok(file)
    }

    /// Writes the file to `contexts.toml` of `config_dir` (mode 0600, through a temp file and a rename).
    ///
    /// # Errors
    ///
    /// `usage` for a context name that is not valid; `token_store` when the write fails.
    pub fn save(&self, config_dir: &Path) -> Result<(), RemoteError> {
        for name in self.contexts.keys().chain(self.current.as_ref()) {
            check_name(name)?;
        }
        let text = toml::to_string(self).map_err(|error| file_error(format!("cannot write the contexts: {error}")))?;
        private_fs::ensure_private_dir(config_dir)?;
        private_fs::write_private(&config_dir.join(CONTEXTS_FILE), text.as_bytes())
    }
}

/// The `token_store` error of a `contexts.toml` that does not parse: the path, the line and the column only. The text
/// of the TOML error is not used: it quotes the line of the file, and its message can quote a value (a pasted
/// `token = "…"` line, or a secret in a field of the wrong type).
fn parse_error(path: &Path, text: &str, error: &toml::de::Error) -> RemoteError {
    let place = error.span().map(|span| {
        let before = &text.as_bytes()[..span.start.min(text.len())];
        let line = before.iter().filter(|byte| **byte == b'\n').count() + 1;
        let column = before.iter().rev().take_while(|byte| **byte != b'\n').count() + 1;
        format!(" at line {line}, column {column}")
    });
    file_error(format!(
        "{} does not parse{}: it must hold only `current` and the tables [contexts.<name>] with url, user, made_by_login and \
         token_store",
        path.display(),
        place.unwrap_or_default()
    ))
}

/// Checks the name of a context: 1 to [`MAX_NAME_CHARS`] of ASCII letters, digits, `_`, `-` and `.`, not first a `.`,
/// and with no `.tmp-`. The name is a file name of the file store and a part of a keychain account. The temp files of
/// the file store of `<name>` are `.<name>.tmp-*`, so the temp file of a context `work.tmp-x` would match the clean-up
/// of `work`.
///
/// # Errors
///
/// `usage` when the name is not valid.
pub fn check_name(name: &str) -> Result<(), RemoteError> {
    let allowed = |char: char| char.is_ascii_alphanumeric() || matches!(char, '_' | '-' | '.');
    if name.is_empty() || name.len() > MAX_NAME_CHARS || name.starts_with('.') || !name.chars().all(allowed) || name.contains(".tmp-") {
        return Err(RemoteError::usage(format!(
            "a context name is 1 to {MAX_NAME_CHARS} of the letters A-Z and a-z, the digits, `_`, `-` and `.`, does not \
             start with `.`, and has no `.tmp-`"
        )));
    }
    Ok(())
}

/// Where the context of a run came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `--context <name>`.
    Flag,
    /// `FERROBASE_REMOTE_URL` with `FERROBASE_REMOTE_TOKEN`.
    Env,
    /// `FERROBASE_REMOTE_CONTEXT`.
    EnvContext,
    /// `current` of the contexts file.
    Current,
}

/// The context of a run: the server and the credential. `Debug` never shows the credential.
#[derive(Clone, Debug)]
pub struct Resolved {
    /// The name of the stored context; `None` for the context of the environment.
    pub name: Option<String>,
    /// The URL of the server. The credential goes only there.
    pub origin: String,
    /// The credential.
    pub credential: Credential,
    /// Where the context came from.
    pub source: Source,
    /// The notes for stderr. The caller writes each one. A note never holds a credential.
    pub notes: Vec<String>,
}

/// The context that the order of choice gives, before a store is read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// A stored context: its name, and where the name came from.
    Stored {
        /// The name of the context.
        name: String,
        /// Where the name came from.
        source: Source,
    },
    /// The context of the environment: `FERROBASE_REMOTE_URL` with `FERROBASE_REMOTE_TOKEN`.
    Env,
}

/// Chooses the context of a run by the order of [`resolve`], and reads no store: the caller then opens the store that
/// the `token_store` of a stored context names.
///
/// # Errors
///
/// `usage` for a half pair of variables or a name that is not valid; `not_signed_in` when nothing chooses a context.
pub fn choose(file: &ContextsFile, env: &Env, flag: Option<&str>) -> Result<Choice, RemoteError> {
    let stored = |name: &str, source| -> Result<Choice, RemoteError> {
        check_name(name)?;
        Ok(Choice::Stored { name: name.to_owned(), source })
    };
    if let Some(name) = flag {
        return stored(name, Source::Flag);
    }
    match (env.get(ENV_URL), env.get(ENV_TOKEN)) {
        (Some(_), Some(_)) => return Ok(Choice::Env),
        (Some(_), None) => return Err(RemoteError::usage(format!("{ENV_URL} is set without {ENV_TOKEN}; set both or neither"))),
        (None, Some(_)) => return Err(RemoteError::usage(format!("{ENV_TOKEN} is set without {ENV_URL}; set both or neither"))),
        (None, None) => {}
    }
    if env.get(ENV_CONTEXT).is_some() {
        let name = env.text(ENV_CONTEXT).ok_or_else(|| RemoteError::usage(format!("{ENV_CONTEXT} is not UTF-8 text")))?;
        return stored(name, Source::EnvContext);
    }
    match &file.current {
        Some(name) => stored(name, Source::Current),
        None => {
            Err(RemoteError::not_signed_in("no context is chosen: no --context, no variable of the environment, and no current context")
                .with_hint(LOGIN_HINT))
        }
    }
}

/// Chooses the context of a run (spec 2b, "Order of choice"); the first that is present wins:
/// 1. `flag` (`--context`): that context with its stored credential. `FERROBASE_REMOTE_TOKEN` is not used, and a note
///    says so.
/// 2. `FERROBASE_REMOTE_URL` with `FERROBASE_REMOTE_TOKEN`. One without the other is `usage`.
/// 3. `FERROBASE_REMOTE_CONTEXT`.
/// 4. `current` of `file`.
///
/// So a token from the environment never goes to the URL of a stored context.
///
/// # Errors
///
/// `usage` for a half pair of variables or a name that is not valid; `not_signed_in` when nothing chooses a context,
/// when the context is not in `file`, or when it has no stored credential; `token_store` when the store fails.
pub fn resolve(file: &ContextsFile, env: &Env, flag: Option<&str>, store: &dyn CredentialStore) -> Result<Resolved, RemoteError> {
    match choose(file, env, flag)? {
        Choice::Stored { name, source: Source::Flag } => {
            let mut resolved = stored(file, &name, Source::Flag, store)?;
            if env.get(ENV_TOKEN).is_some() {
                resolved
                    .notes
                    .push(format!("note: {ENV_TOKEN} is set, and is not used: --context {name} uses the credential stored for it"));
            }
            Ok(resolved)
        }
        Choice::Stored { name, source } => stored(file, &name, source, store),
        Choice::Env => {
            let text = |name: &str| env.text(name).ok_or_else(|| RemoteError::usage(format!("{name} is not UTF-8 text")));
            let origin = text(ENV_URL)?.to_owned();
            let credential = Credential::new(text(ENV_TOKEN)?);
            Ok(Resolved { name: None, origin, credential, source: Source::Env, notes: Vec::new() })
        }
    }
}

/// The stored context `name` with its credential.
fn stored(file: &ContextsFile, name: &str, source: Source, store: &dyn CredentialStore) -> Result<Resolved, RemoteError> {
    check_name(name)?;
    let Some(entry) = file.contexts.get(name) else {
        return Err(RemoteError::not_signed_in(format!("there is no context named {name}")).with_hint(LOGIN_HINT));
    };
    let Some(credential) = store.get(name, &entry.url)? else {
        return Err(RemoteError::not_signed_in(format!("the context {name} has no stored credential")).with_hint(LOGIN_HINT));
    };
    Ok(Resolved { name: Some(name.to_owned()), origin: entry.url.clone(), credential, source, notes: Vec::new() })
}
