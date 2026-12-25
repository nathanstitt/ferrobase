//! The credential store (spec 2b "Storage", rulings 9, 10 and 14). The keychain of the system comes first; the file
//! store is the fallback, with one warning that names its path. `--token-store file|keychain` makes the choice
//! explicit.
//!
//! A credential is kept with the context name and the origin of its context: the keychain account is
//! `<context name>@<origin>`, and the file store keeps the origin in the file and gives nothing for another origin.
//! So a stored credential goes only to the origin that it was stored for.

use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError, mpsc},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{error::RemoteError, exit::Exit, private_fs};

/// The keychain service of each credential of the client.
pub const KEYCHAIN_SERVICE: &str = "ferrobase-remote";

/// The longest time that one keychain call can take. A call can wait for D-Bus to start the Secret Service, or for a
/// prompt (B9); the client then goes on with an error, and with no explicit `--token-store` it uses the file.
pub const KEYCHAIN_BOUND: Duration = Duration::from_secs(5);

/// The hint of a keychain call that did not answer within [`KEYCHAIN_BOUND`]: the call goes on, so its outcome is not
/// known.
pub const KEYCHAIN_TIMEOUT_HINT: &str = "the keychain call goes on after the client stops waiting: it is not known if it changed the entry";

/// `true` for the error of a keychain call that did not answer in time: a put or a delete may or may not be done.
#[must_use]
pub fn outcome_unknown(error: &RemoteError) -> bool {
    error.code == "token_store" && error.hint.as_deref() == Some(KEYCHAIN_TIMEOUT_HINT)
}

/// The account that [`open_store`] reads to see if the keychain answers. No credential is stored under it.
const PROBE_ACCOUNT: &str = "probe@ferrobase-remote";

/// The directory of the file store, below the configuration directory.
pub const CREDENTIALS_DIR: &str = "credentials";

/// A credential: the text of a token. It is erased on drop, and `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Credential(Zeroizing<String>);

impl Credential {
    /// The credential with the text `text`.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Credential {
        Credential(Zeroizing::new(text.into()))
    }

    /// The text of the credential, for the `Authorization` header only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Credential(…)")
    }
}

/// Where the credential of a context is stored (the `token_store` key of a context).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoreKind {
    /// The keychain of the system: macOS Keychain, or Secret Service on Linux.
    Keychain,
    /// One file for each context, mode 0600, in `<config>/credentials/`.
    File,
}

/// A store of credentials, keyed by the context name and the origin of the context.
pub trait CredentialStore: Send + Sync {
    /// The credential of `context` for `origin`; `None` when there is none.
    ///
    /// # Errors
    ///
    /// `token_store` when the store cannot be read or refuses (for example a file with loose modes).
    fn get(&self, context: &str, origin: &str) -> Result<Option<Credential>, RemoteError>;

    /// Stores `credential` for `context` and `origin`. The file store and the memory store keep one credential for each
    /// context, so a put replaces the earlier one of `context` whatever its origin. The keychain keeps one entry for each
    /// `<context>@<origin>`, so a put with a new origin leaves the entry of the old origin: the caller deletes it first,
    /// with the old origin (see [`CredentialStore::delete`]).
    ///
    /// # Errors
    ///
    /// `token_store` when the store cannot be written.
    fn put(&self, context: &str, origin: &str, credential: &Credential) -> Result<(), RemoteError>;

    /// Deletes the credential of `context`; `true` when one was removed, `false` when none was found. The file store
    /// and the memory store remove the credential of `context` whatever its origin. The keychain finds an entry only
    /// by `<context>@<origin>`, so the caller gives the origin that the credential was stored with (the `url` of the
    /// context); with another origin the keychain answers `false`, never a false success.
    ///
    /// # Errors
    ///
    /// `token_store` when the store cannot be written.
    fn delete(&self, context: &str, origin: &str) -> Result<bool, RemoteError>;
}

/// The `token_store` error (exit 1) with `message`.
fn store_error(message: impl Into<String>) -> RemoteError {
    RemoteError::new("token_store", message, Exit::Failure)
}

/// The keychain of the system, through the `keyring` crate. Each call runs on its own thread with the bound
/// [`KEYCHAIN_BOUND`]: the blocking calls of `keyring` start their own Tokio runtime, which must not run on a thread of
/// the runtime of the client, and a call can wait for D-Bus activation (B9).
///
/// On a system with no native store, `keyring` gives a store in memory that keeps nothing after the process and does not
/// fail; this store then refuses each call with `token_store`, so a credential is never lost with no message.
#[derive(Debug)]
pub struct KeychainStore {
    /// `false` on a system with no native store: each call is refused before `keyring` is called.
    available: bool,
}

impl Default for KeychainStore {
    fn default() -> KeychainStore {
        KeychainStore::new()
    }
}

/// `true` when `keyring`, with the features of this crate, has a native store on the system `os` (the value of
/// `std::env::consts::OS`): Secret Service on Linux and the BSDs that `keyring` supports, the Keychain on macOS and iOS.
#[must_use]
pub fn keychain_available(os: &str) -> bool {
    matches!(os, "linux" | "freebsd" | "openbsd" | "macos" | "ios")
}

impl KeychainStore {
    /// The keychain store of this system.
    #[must_use]
    pub fn new() -> KeychainStore {
        KeychainStore::for_os(std::env::consts::OS)
    }

    /// The keychain store as on the system `os` (see [`keychain_available`]). A test gives an `os` with no native store
    /// to see the refusal; it never calls the keychain.
    #[must_use]
    pub fn for_os(os: &str) -> KeychainStore {
        KeychainStore { available: keychain_available(os) }
    }

    /// The refusal of a system with no native store.
    fn check_available(&self) -> Result<(), RemoteError> {
        if self.available { Ok(()) } else { Err(store_error("this system has no keychain that the client can use")) }
    }

    /// Reads an account that holds nothing, to see if the keychain answers.
    ///
    /// # Errors
    ///
    /// `token_store` when the system has no native store, or the keychain is not there, is locked, or does not answer
    /// in time.
    pub fn probe(&self) -> Result<(), RemoteError> {
        self.check_available()?;
        bounded(|| match keyring::Entry::new(KEYCHAIN_SERVICE, PROBE_ACCOUNT)?.get_password() {
            Ok(_) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error),
        })
    }
}

/// The keychain account of `context` for `origin`.
fn account(context: &str, origin: &str) -> String {
    format!("{context}@{origin}")
}

/// Runs the keychain call `work` on its own thread, and waits at most [`KEYCHAIN_BOUND`] for it.
fn bounded<T: Send + 'static>(work: impl FnOnce() -> keyring::Result<T> + Send + 'static) -> Result<T, RemoteError> {
    let (sender, receiver) = mpsc::sync_channel(1);
    ferrobase_spawn::thread("ferrobase-keychain")
        .spawn(move || {
            // The receiver is gone only when the bound passed; the result then has no reader.
            let _ = sender.send(work());
        })
        .map_err(|error| store_error(format!("cannot start the keychain call: {error}")))?;
    match receiver.recv_timeout(KEYCHAIN_BOUND) {
        Ok(result) => result.map_err(|error| keychain_error(&error)),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(store_error(format!("the keychain did not answer in {} s", KEYCHAIN_BOUND.as_secs())).with_hint(KEYCHAIN_TIMEOUT_HINT))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(store_error("the keychain call stopped with no result")),
    }
}

/// The `token_store` error of a keychain error. The text never holds a secret: `BadEncoding` holds the bytes of one, so
/// each variant has its own text.
fn keychain_error(error: &keyring::Error) -> RemoteError {
    let message = match error {
        keyring::Error::PlatformFailure(cause) => format!("the keychain failed: {cause}"),
        keyring::Error::NoStorageAccess(cause) => format!("the keychain cannot be used: {cause}"),
        keyring::Error::NoEntry => "the keychain has no such entry".to_owned(),
        keyring::Error::BadEncoding(_) => "the keychain entry is not UTF-8 text".to_owned(),
        keyring::Error::TooLong(name, limit) => format!("the keychain refused {name}: longer than {limit}"),
        keyring::Error::Invalid(name, reason) => format!("the keychain refused {name}: {reason}"),
        keyring::Error::Ambiguous(items) => format!("the keychain has {} entries for one account", items.len()),
        _ => "the keychain failed".to_owned(),
    };
    store_error(message)
}

impl CredentialStore for KeychainStore {
    fn get(&self, context: &str, origin: &str) -> Result<Option<Credential>, RemoteError> {
        self.check_available()?;
        let account = account(context, origin);
        bounded(move || match keyring::Entry::new(KEYCHAIN_SERVICE, &account)?.get_password() {
            Ok(text) => Ok(Some(Credential::new(text))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error),
        })
    }

    fn put(&self, context: &str, origin: &str, credential: &Credential) -> Result<(), RemoteError> {
        self.check_available()?;
        let account = account(context, origin);
        let credential = credential.clone();
        bounded(move || keyring::Entry::new(KEYCHAIN_SERVICE, &account)?.set_password(credential.expose()))
    }

    fn delete(&self, context: &str, origin: &str) -> Result<bool, RemoteError> {
        self.check_available()?;
        let account = account(context, origin);
        bounded(move || match keyring::Entry::new(KEYCHAIN_SERVICE, &account)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(error) => Err(error),
        })
    }
}

/// The content of one credential file, as it is written: the origin that the credential is for, and the credential.
#[derive(Serialize)]
struct StoredRef<'a> {
    origin: &'a str,
    token: &'a str,
}

/// The content of one credential file, as it is read. The token moves into a [`Credential`] with no copy.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredFile {
    origin: String,
    token: String,
}

/// The file store: one file `<config>/credentials/<context>` for each context, mode 0600 in a 0700 directory (ruling
/// 14). The file holds the origin too, and gives nothing for another origin.
#[derive(Debug)]
pub struct FileStore {
    config_dir: PathBuf,
    dir: PathBuf,
}

impl FileStore {
    /// The file store below the configuration directory `config_dir`.
    #[must_use]
    pub fn new(config_dir: &Path) -> FileStore {
        FileStore { config_dir: config_dir.to_owned(), dir: config_dir.join(CREDENTIALS_DIR) }
    }

    /// The directory of the credential files.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file of `context`. The name is checked again here: it is a file name.
    fn path(&self, context: &str) -> Result<PathBuf, RemoteError> {
        crate::contexts::check_name(context)?;
        Ok(self.dir.join(context))
    }
}

impl CredentialStore for FileStore {
    fn get(&self, context: &str, origin: &str) -> Result<Option<Credential>, RemoteError> {
        let path = self.path(context)?;
        let Some(bytes) = private_fs::read_private(&path)? else {
            return Ok(None);
        };
        // The parse error is not shown: its text can quote the bytes of the file.
        let stored: StoredFile = ferrobase_json::from_slice(&bytes)
            .map_err(|_| store_error(format!("{} is not a credential file of the client", path.display())))?;
        let credential = Credential(Zeroizing::new(stored.token));
        if stored.origin != origin {
            return Ok(None);
        }
        Ok(Some(credential))
    }

    fn put(&self, context: &str, origin: &str, credential: &Credential) -> Result<(), RemoteError> {
        let path = self.path(context)?;
        private_fs::ensure_private_dir(&self.config_dir)?;
        let stored = StoredRef { origin, token: credential.expose() };
        let bytes =
            Zeroizing::new(serde_json::to_vec(&stored).map_err(|error| store_error(format!("cannot write a credential: {error}")))?);
        private_fs::write_private(&path, &bytes)
    }

    /// The file of a context holds one credential, so the delete removes it whatever its origin.
    fn delete(&self, context: &str, _origin: &str) -> Result<bool, RemoteError> {
        private_fs::remove_private(&self.path(context)?)
    }
}

/// A store in memory, for tests and for a caller that keeps a credential for one run only.
#[derive(Debug, Default)]
pub struct MemoryStore {
    entries: Mutex<BTreeMap<(String, String), Credential>>,
}

impl MemoryStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }
}

impl CredentialStore for MemoryStore {
    fn get(&self, context: &str, origin: &str) -> Result<Option<Credential>, RemoteError> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(entries.get(&(context.to_owned(), origin.to_owned())).cloned())
    }

    fn put(&self, context: &str, origin: &str, credential: &Credential) -> Result<(), RemoteError> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|(name, _), _| name != context);
        entries.insert((context.to_owned(), origin.to_owned()), credential.clone());
        Ok(())
    }

    fn delete(&self, context: &str, _origin: &str) -> Result<bool, RemoteError> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let before = entries.len();
        entries.retain(|(name, _), _| name != context);
        Ok(entries.len() < before)
    }
}

/// The store that [`open_store`] chose.
pub struct OpenedStore {
    /// The store.
    pub store: Box<dyn CredentialStore>,
    /// Its kind, for the `token_store` key of a context.
    pub kind: StoreKind,
    /// The warning for stderr when the keychain failed and the file store is used in its place. It names the path.
    pub warning: Option<String>,
}

impl fmt::Debug for OpenedStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("OpenedStore").field("kind", &self.kind).field("warning", &self.warning).finish()
    }
}

/// Opens the store of `choice` (the value of `--token-store`) below `config_dir`. `Some(File)` gives the file store;
/// `Some(Keychain)` the keychain, or an error; `None` the keychain, and when it fails, the file store with one warning
/// that names its path.
///
/// # Errors
///
/// `token_store` when `Some(Keychain)` was chosen and the keychain fails.
pub fn open_store(choice: Option<StoreKind>, config_dir: &Path) -> Result<OpenedStore, RemoteError> {
    open_store_with(choice, config_dir, &|| {
        let keychain = KeychainStore::new();
        keychain.probe()?;
        Ok(Box::new(keychain))
    })
}

/// [`open_store`] with the keychain from `keychain`: a test gives a keychain that fails or a [`MemoryStore`], and so
/// never uses the keychain of the system (ruling 10).
///
/// # Errors
///
/// `token_store` when `Some(Keychain)` was chosen and `keychain` fails.
pub fn open_store_with(
    choice: Option<StoreKind>,
    config_dir: &Path,
    keychain: &dyn Fn() -> Result<Box<dyn CredentialStore>, RemoteError>,
) -> Result<OpenedStore, RemoteError> {
    let file = || Box::new(FileStore::new(config_dir));
    match choice {
        Some(StoreKind::File) => Ok(OpenedStore { store: file(), kind: StoreKind::File, warning: None }),
        Some(StoreKind::Keychain) => Ok(OpenedStore { store: keychain()?, kind: StoreKind::Keychain, warning: None }),
        None => match keychain() {
            Ok(store) => Ok(OpenedStore { store, kind: StoreKind::Keychain, warning: None }),
            Err(error) => {
                let store = file();
                let warning = format!(
                    "warning: the keychain cannot be used ({}); the credential is in the file store {}",
                    error.message,
                    store.dir().display()
                );
                Ok(OpenedStore { store, kind: StoreKind::File, warning: Some(warning) })
            }
        },
    }
}
