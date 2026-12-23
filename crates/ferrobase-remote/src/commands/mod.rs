//! The commands of step 1: `login`, `status`, `context` and `logout` (spec 2b), and the data commands `record`,
//! `call`, `route` and `file` (spec 2c). Each command gives one document; the caller writes it. Notes and warnings go to
//! stderr while the command runs. Only `--output -` writes the result on stdout itself.
//!
//! The local state (the contexts file and the stores) is read and written off the async runtime: a keychain call can
//! wait up to [`crate::store::KEYCHAIN_BOUND`], so it runs in `spawn_blocking`.

pub mod call;
pub mod context;
pub mod file;
pub mod login;
pub mod logout;
pub mod record;
pub mod route;
pub mod status;
pub mod target;

use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

use reqwest::{Method, header::HeaderMap};
use serde_json::{Map, Value};
use zeroize::Zeroizing;

use crate::{
    cli::{GlobalArgs, TokenStore},
    contexts::{Choice, ContextEntry, ContextsFile, Resolved, Source, choose, resolve},
    env::Env,
    error::RemoteError,
    exit::Exit,
    http::{Client, ClientOptions, Origin, RequestKind, Verbose},
    output::terminal_safe,
    store::{Credential, CredentialStore, MemoryStore, StoreKind, open_store},
    wire::{self, TokenCurrent},
};

/// The path of R55 and R56: the API token of the request describes or revokes itself.
pub const TOKENS_CURRENT: &str = "/api/auth/tokens/current";

/// The longest input on stdin that a command reads (a token, a password and a code): 64 KiB.
const MAX_STDIN: u64 = 64 * 1024;

/// How the text form (no `--json`) of a document is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// One `key: value` line for each key (`status`, `login`, `logout`; ruling 25).
    Lines,
    /// Indented JSON (`context list`, and the data commands).
    Json,
    /// No document: the command wrote its result on stdout itself (`--output -`).
    Quiet,
}

/// The document of a command and its text form.
pub type Done = (Map<String, Value>, Form);

/// A writer that several owners share: the stderr of a run, for the notes of the commands and the `--verbose` lines.
#[derive(Clone)]
pub struct SharedWriter(pub Arc<Mutex<Box<dyn Write + Send>>>);

impl Write for SharedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).flush()
    }
}

/// What a command reads and writes besides its document: the global options, the environment, stderr and stdin.
pub struct Run<'a> {
    /// The global options.
    pub global: &'a GlobalArgs,
    /// The environment.
    pub env: &'a Env,
    /// The stderr of the run.
    pub stderr: SharedWriter,
    /// The stdin of the run; a command takes it at most one time.
    pub stdin: Option<Box<dyn Read + Send>>,
}

impl Run<'_> {
    /// Writes `text` and a new line on stderr, through [`terminal_safe`]. A failed write does not change the result.
    pub fn note(&self, text: &str) {
        let mut stderr = self.stderr.clone();
        let _ = writeln!(stderr, "{}", terminal_safe(text)).and_then(|()| stderr.flush());
    }

    /// The writer of the `--verbose` lines, when `--verbose` is given.
    fn verbose(&self) -> Option<Verbose> {
        self.global.verbose.then(|| -> Verbose { Arc::new(Mutex::new(self.stderr.clone())) })
    }

    /// A client of `origin` with `credential`.
    ///
    /// # Errors
    ///
    /// As [`Client::new`].
    pub fn client(&self, origin: Origin, credential: Option<Credential>) -> Result<Client, RemoteError> {
        Client::new(ClientOptions { origin, credential, verbose: self.verbose(), pause: None })
    }

    /// The first `count` lines of stdin (at most [`MAX_STDIN`] bytes), with no line end. The client never asks a question:
    /// a missing line is a usage error.
    ///
    /// # Errors
    ///
    /// `usage` when stdin has fewer than `count` lines that are not empty, is not UTF-8, or cannot be read.
    pub async fn stdin_lines(&mut self, count: usize, what: &'static str) -> Result<Vec<Zeroizing<String>>, RemoteError> {
        let stdin = self.stdin.take().ok_or_else(|| RemoteError::usage("stdin is read one time only"))?;
        let bytes = blocking(move || {
            let mut bytes = Zeroizing::new(Vec::new());
            stdin.take(MAX_STDIN).read_to_end(&mut bytes).map_err(|_| RemoteError::usage("stdin cannot be read"))?;
            Ok(bytes)
        })
        .await?;
        let text = std::str::from_utf8(&bytes).map_err(|_| RemoteError::usage("stdin is not UTF-8 text"))?;
        let lines: Vec<Zeroizing<String>> =
            text.lines().map(|line| Zeroizing::new(line.trim_end_matches('\r').to_owned())).take(count).collect();
        if lines.len() < count || lines.iter().any(|line| line.trim().is_empty()) {
            return Err(RemoteError::usage(format!("stdin must give {what}, one on each line")));
        }
        Ok(lines)
    }
}

/// Runs `work` off the async runtime: the contexts file and the stores block (a keychain call up to 5 s).
///
/// # Errors
///
/// The error of `work`; `token_store` when the task stopped with no result.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, RemoteError> + Send + 'static) -> Result<T, RemoteError> {
    ferrobase_spawn::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err(RemoteError::new("token_store", "the local store stopped with no result", Exit::Failure)))
}

/// The configuration directory and the contexts file in it.
///
/// # Errors
///
/// As [`Env::config_dir`] and [`ContextsFile::load`].
pub async fn load_contexts(env: &Env) -> Result<(PathBuf, ContextsFile), RemoteError> {
    let config = env.config_dir()?;
    let dir = config.clone();
    let file = blocking(move || ContextsFile::load(&dir)).await?;
    Ok((config, file))
}

/// Writes `file` to the configuration directory `config`.
///
/// # Errors
///
/// As [`ContextsFile::save`].
pub async fn save_contexts(config: PathBuf, file: ContextsFile) -> Result<(), RemoteError> {
    blocking(move || file.save(&config)).await
}

/// The store `kind` below `config`, for a context whose `token_store` names it. No fallback: the credential is in that
/// store only.
///
/// # Errors
///
/// `token_store` when the store cannot be opened.
pub async fn store_of(kind: StoreKind, config: PathBuf) -> Result<Arc<dyn CredentialStore>, RemoteError> {
    blocking(move || open_store(Some(kind), &config).map(|opened| Arc::from(opened.store))).await
}

/// The value of `--token-store`.
#[must_use]
pub fn store_choice(global: &GlobalArgs) -> Option<StoreKind> {
    global.token_store.map(|choice| match choice {
        TokenStore::Keychain => StoreKind::Keychain,
        TokenStore::File => StoreKind::File,
    })
}

/// The context of a command that uses a credential: the order of choice, then the credential from the store that the
/// chosen context names. The notes of the choice are written on stderr.
///
/// # Errors
///
/// As [`resolve`]; `token_store` when the store of the context cannot be opened.
pub async fn signed_in(run: &Run<'_>) -> Result<Resolved, RemoteError> {
    let (file, config) = match run.env.config_dir() {
        Ok(_) => {
            let (config, file) = load_contexts(run.env).await?;
            (file, Some(config))
        }
        // The pair of the environment needs no configuration directory.
        Err(_) => (ContextsFile::default(), None),
    };
    let flag = run.global.context.clone();
    let store: Arc<dyn CredentialStore> = match choose(&file, run.env, flag.as_deref())? {
        Choice::Stored { name, .. } => match (file.contexts.get(&name), config) {
            (Some(entry), Some(config)) => store_of(entry.token_store, config).await?,
            _ => Arc::new(MemoryStore::new()),
        },
        Choice::Env => Arc::new(MemoryStore::new()),
    };
    let env = run.env.clone();
    let resolved = blocking(move || resolve(&file, &env, flag.as_deref(), store.as_ref())).await?;
    for note in &resolved.notes {
        run.note(note);
    }
    Ok(resolved)
}

/// R55 with `credential` on `origin`: the token and its user.
///
/// # Errors
///
/// The error of the request; `invalid_answer` for an answer that is not of the form.
pub async fn token_current(client: &Client) -> Result<TokenCurrent, RemoteError> {
    let answer = client.json(Method::GET, TOKENS_CURRENT, None, RequestKind::Read, HeaderMap::new()).await?;
    wire::parse(answer.body, "GET /api/auth/tokens/current")
}

/// R56 with the credential of `client`: the token revokes itself. A repeat is safe (the token is then not valid), so it
/// is a read for the retry rule. The body is `{}`: each request of `/api/auth` that is not a `GET` has the type
/// `application/json` (spec 11.1 of auth 1c).
///
/// # Errors
///
/// The error of the request.
pub async fn revoke_current(client: &Client) -> Result<(), RemoteError> {
    let body = Some(serde_json::json!({}));
    client.json(Method::DELETE, TOKENS_CURRENT, body, RequestKind::Read, HeaderMap::new()).await.map(|_| ())
}

/// `true` for the errors of a credential that is not valid any more (revoked, or past its end): a revoke of it has
/// nothing to do.
#[must_use]
pub fn is_ended_credential(error: &RemoteError) -> bool {
    error.status == Some(401) && matches!(error.code.as_str(), "invalid_token" | "token_expired")
}

/// The name of `source` in a document.
#[must_use]
pub fn source_name(source: Source) -> &'static str {
    match source {
        Source::Flag => "flag",
        Source::Env => "env",
        Source::EnvContext => "env_context",
        Source::Current => "current",
    }
}

/// The `user` value of a document: `{id, email}`.
#[must_use]
pub fn user_value(current: &TokenCurrent) -> Value {
    serde_json::json!({"id": current.user.id, "email": current.user.email})
}

/// The text of a time in milliseconds since 1970 in UTC, such as `2027-03-22T10:04:05Z`.
#[must_use]
pub fn utc_text(ms: i64) -> String {
    let seconds = ms.div_euclid(1000);
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // The civil date of a day number (H. Hinnant, "chrono-Compatible Low-Level Date Algorithms").
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// The text of an end date for a note: the time, or `no end date`.
#[must_use]
pub fn end_text(expires_at: Option<i64>) -> String {
    expires_at.map_or_else(|| "no end date".to_owned(), |ms| format!("{} (UTC)", utc_text(ms)))
}

/// The entry of a stored context, for a command that names it.
///
/// # Errors
///
/// `not_signed_in` when `file` has no context `name`.
pub fn entry_of<'f>(file: &'f ContextsFile, name: &str) -> Result<&'f ContextEntry, RemoteError> {
    file.contexts.get(name).ok_or_else(|| RemoteError::not_signed_in(format!("there is no context named {name}")))
}
