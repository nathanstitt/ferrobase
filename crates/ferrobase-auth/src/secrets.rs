//! The master key and its sub-keys (spec section 10).
//!
//! The master key is 32 random bytes outside the database: `FERROBASE_SECRET_KEY` (base64url, no padding) from the
//! process environment or the `.env` file, else the file `<data>/secret.key` (32 raw bytes, mode 0600), which the
//! first start makes. Each source fails closed: a wrong value stops the start with a message that names the source
//! and holds no key byte, and no file is made or changed then. `_meta('auth_key_check')` holds a keyed hash of a
//! fixed text, so that a start with another key stops before it opens a wrapped value.
//!
//! The sub-keys come from HKDF-SHA-256 (no salt) with one label for each use. A wrapped value is XChaCha20-Poly1305
//! with a random nonce of 24 bytes; its associated data is the table name, a 0 byte and the row's key, so a value
//! cannot move to another table or row.
use std::{
    collections::BTreeMap,
    fmt,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use chacha20poly1305::{
    KeyInit as _, XChaCha20Poly1305,
    aead::{Aead, Payload},
};
use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::Database;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rusqlite::OptionalExtension;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::{
    error::{AuthError, AuthResult},
    random,
};

/// The variable of the master key.
pub const SECRET_KEY_ENV: &str = "FERROBASE_SECRET_KEY";

/// The file of the master key in the data directory.
pub const SECRET_KEY_FILE: &str = "secret.key";

/// The `_meta` key of the key check.
const KEY_CHECK: &str = "auth_key_check";

/// The text whose keyed hash is the key check.
const KEY_CHECK_TEXT: &[u8] = b"ferrobase/1/key-check";

/// The tables whose rows hold a value that the master key wraps or keys. A database with a row in one of them is
/// bound to its key. A table that does not exist yet counts as empty.
const KEYED_TABLES: [&str; 6] = ["_signing_keys", "_totp", "_oauth_providers", "_oauth_flows", "_pending", "_otp"];

/// The length of the nonce of a wrapped value.
const NONCE_BYTES: usize = 24;

/// The length of the tag of a wrapped value.
const TAG_BYTES: usize = 16;

/// Where a value of the environment came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvSource {
    /// The environment of the process.
    Process,
    /// The `.env` file.
    File,
}

/// The `FERROBASE_` values of the process environment and of the `.env` file. The process environment wins.
#[derive(Clone, Default)]
pub struct EnvValues {
    process: BTreeMap<String, String>,
    file: BTreeMap<String, String>,
}

impl EnvValues {
    /// Keeps the names that start with `FERROBASE_` of each map.
    #[must_use]
    pub fn new(process: BTreeMap<String, String>, file: BTreeMap<String, String>) -> EnvValues {
        let ours = |map: BTreeMap<String, String>| map.into_iter().filter(|(name, _)| name.starts_with("FERROBASE_")).collect();
        EnvValues { process: ours(process), file: ours(file) }
    }

    /// The value of `name` and its source: the process environment first, then the `.env` file.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<(&str, EnvSource)> {
        self.process
            .get(name)
            .map(|value| (value.as_str(), EnvSource::Process))
            .or_else(|| self.file.get(name).map(|value| (value.as_str(), EnvSource::File)))
    }

    /// Each name with its source: the names of the process environment, then those of the `.env` file.
    pub fn names(&self) -> impl Iterator<Item = (&str, EnvSource)> {
        self.process
            .keys()
            .map(|name| (name.as_str(), EnvSource::Process))
            .chain(self.file.keys().map(|name| (name.as_str(), EnvSource::File)))
    }
}

/// The names only: a value can be a secret.
impl fmt::Debug for EnvValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvValues").field("process", &self.process.keys()).field("file", &self.file.keys()).finish()
    }
}

/// Where the master key came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// `FERROBASE_SECRET_KEY` of the process environment.
    Env,
    /// `FERROBASE_SECRET_KEY` of the `.env` file.
    EnvFile,
    /// The key file, which existed.
    File(PathBuf),
    /// The key file, which this start made.
    NewFile(PathBuf),
}

/// The use of a sub-key; each has its own HKDF label (spec section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Label {
    /// Encrypts the secret part of each signing key.
    WrapSigningKey,
    /// Encrypts TOTP secrets.
    WrapTotp,
    /// Encrypts provider client secrets and the PKCE verifier of a flow.
    WrapOauth,
    /// The keyed hash of OTP codes.
    MacCode,
    /// The keyed hash of names in the throttle maps and in log lines.
    MacThrottle,
    /// Reserved for part 1e.
    SignFileUrl,
}

impl Label {
    /// Each label, in the order of the enum.
    const ALL: [Label; 6] =
        [Label::WrapSigningKey, Label::WrapTotp, Label::WrapOauth, Label::MacCode, Label::MacThrottle, Label::SignFileUrl];

    /// The place of the label in [`Label::ALL`].
    fn index(self) -> usize {
        match self {
            Label::WrapSigningKey => 0,
            Label::WrapTotp => 1,
            Label::WrapOauth => 2,
            Label::MacCode => 3,
            Label::MacThrottle => 4,
            Label::SignFileUrl => 5,
        }
    }

    /// The HKDF label text of spec section 10.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            Label::WrapSigningKey => "ferrobase/1/wrap/signing-key",
            Label::WrapTotp => "ferrobase/1/wrap/totp",
            Label::WrapOauth => "ferrobase/1/wrap/oauth",
            Label::MacCode => "ferrobase/1/mac/code",
            Label::MacThrottle => "ferrobase/1/mac/throttle",
            Label::SignFileUrl => "ferrobase/1/sign/file-url",
        }
    }
}

/// One sub-key, ready to seal, open and hash.
#[derive(Clone)]
pub struct SubKey {
    label: Label,
    aead: XChaCha20Poly1305,
    hmac: Hmac<Sha256>,
}

impl fmt::Debug for SubKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SubKey({})", self.label.text())
    }
}

/// The associated data of a wrapped value: the table name, a 0 byte, the row's key.
fn associated(table: &str, row: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(table.len() + 1 + row.len());
    data.extend_from_slice(table.as_bytes());
    data.push(0);
    data.extend_from_slice(row);
    data
}

impl SubKey {
    fn derive(master: &[u8; 32], label: Label) -> AuthResult<SubKey> {
        let mut okm = Zeroizing::new([0_u8; 32]);
        Hkdf::<Sha256>::new(None, master)
            .expand(label.text().as_bytes(), okm.as_mut_slice())
            .map_err(|_| AuthError::storage(format!("the sub-key {} cannot be made", label.text())))?;
        let aead = XChaCha20Poly1305::new_from_slice(okm.as_slice())
            .map_err(|_| AuthError::storage(format!("the sub-key {} is not a cipher key", label.text())))?;
        let hmac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(okm.as_slice())
            .map_err(|_| AuthError::storage(format!("the sub-key {} is not a MAC key", label.text())))?;
        Ok(SubKey { label, aead, hmac })
    }

    /// Encrypts `plain` for one row: a random nonce of 24 bytes, then the ciphertext with its tag.
    ///
    /// # Errors
    ///
    /// `storage` when the system gives no random bytes or the cipher refuses.
    pub fn seal(&self, table: &str, row: &[u8], plain: &[u8]) -> AuthResult<Vec<u8>> {
        let nonce = random::bytes::<NONCE_BYTES>()?;
        let aad = associated(table, row);
        let sealed = self
            .aead
            .encrypt((&nonce).into(), Payload { msg: plain, aad: &aad })
            .map_err(|_| AuthError::storage(format!("a value of {table} cannot be sealed")))?;
        let mut out = Vec::with_capacity(NONCE_BYTES + sealed.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// Decrypts a value of [`SubKey::seal`] for the same table and row.
    ///
    /// # Errors
    ///
    /// `storage` when the value was changed, is of another table or row, or was sealed with another key.
    pub fn open(&self, table: &str, row: &[u8], sealed: &[u8]) -> AuthResult<Zeroizing<Vec<u8>>> {
        let refused = || {
            AuthError::storage(format!(
                "a wrapped value of {table} does not open: it was changed, moved to another row, or sealed with another key"
            ))
        };
        if sealed.len() < NONCE_BYTES + TAG_BYTES {
            return Err(refused());
        }
        let (nonce, body) = sealed.split_at(NONCE_BYTES);
        let nonce: &[u8; NONCE_BYTES] = nonce.try_into().map_err(|_| refused())?;
        let aad = associated(table, row);
        self.aead.decrypt(nonce.into(), Payload { msg: body, aad: &aad }).map(Zeroizing::new).map_err(|_| refused())
    }

    /// HMAC-SHA-256 over the parts, each as its length (8 bytes, big endian) and its bytes, so that no two lists of
    /// parts give one input.
    #[must_use]
    pub fn mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = self.hmac.clone();
        for part in parts {
            mac.update(&u64::try_from(part.len()).unwrap_or(u64::MAX).to_be_bytes());
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    }
}

/// The master key: its sub-keys and its check value. The key bytes are not kept.
pub struct MasterKey {
    /// One sub-key for each label, at the label's index.
    subs: [SubKey; 6],
    check: [u8; 32],
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey(..)")
    }
}

/// The message of a key file that cannot be read.
fn unreadable(path: &Path, error: &std::io::Error) -> AuthError {
    AuthError::storage(format!("the master key file {} cannot be read: {error}", path.display()))
}

impl MasterKey {
    /// The master key of `bytes`.
    ///
    /// # Errors
    ///
    /// `storage` when a sub-key cannot be made.
    pub(crate) fn from_bytes(bytes: &[u8; 32]) -> AuthResult<MasterKey> {
        let subs = Label::ALL.iter().map(|label| SubKey::derive(bytes, *label)).collect::<AuthResult<Vec<_>>>()?;
        let subs: [SubKey; 6] = subs.try_into().map_err(|_| AuthError::storage("the sub-keys cannot be made"))?;
        let check = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(bytes)
            .map_err(|_| AuthError::storage("the master key is not a MAC key"))?
            .chain_update(KEY_CHECK_TEXT)
            .finalize()
            .into_bytes()
            .into();
        Ok(MasterKey { subs, check })
    }

    /// Loads the master key (spec section 10): `FERROBASE_SECRET_KEY` of `env`, else `<data>/secret.key`, which it
    /// makes with mode 0600 when it does not exist.
    ///
    /// # Errors
    ///
    /// `storage`, with a message that names the variable or the file, when the variable is not base64url of 32
    /// bytes, or the file is not a file, can be read by another user, cannot be read, or does not hold 32 bytes. No
    /// file is made or changed then.
    pub fn load(data: &Path, env: &EnvValues) -> AuthResult<(MasterKey, KeySource)> {
        if let Some((value, source)) = env.get(SECRET_KEY_ENV) {
            let (place, key_source) = match source {
                EnvSource::Process => ("the process environment", KeySource::Env),
                EnvSource::File => ("the .env file", KeySource::EnvFile),
            };
            let decoded = Zeroizing::new(BASE64URL_NOPAD.decode(value.as_bytes()).map_err(|_| {
                AuthError::storage(format!("{SECRET_KEY_ENV} of {place} is not base64url with no padding; it must be 32 bytes"))
            })?);
            let bytes: Zeroizing<[u8; 32]> =
                Zeroizing::new(decoded.as_slice().try_into().map_err(|_| {
                    AuthError::storage(format!("{SECRET_KEY_ENV} of {place} holds {} bytes; it must hold 32", decoded.len()))
                })?);
            return Ok((MasterKey::from_bytes(&bytes)?, key_source));
        }
        let path = data.join(SECRET_KEY_FILE);
        match std::fs::metadata(&path) {
            Ok(meta) => {
                if !meta.is_file() {
                    return Err(AuthError::storage(format!("the master key file {} is not a file", path.display())));
                }
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    return Err(AuthError::storage(format!(
                        "the master key file {} has mode {mode:03o}, so another user can read it; set its mode to 0600",
                        path.display()
                    )));
                }
                let mut bytes = Zeroizing::new(Vec::with_capacity(33));
                std::fs::File::open(&path)
                    // One byte more than a key: a longer file is refused without reading all of it.
                    .and_then(|file| file.take(33).read_to_end(&mut bytes))
                    .map_err(|error| unreadable(&path, &error))?;
                let key: Zeroizing<[u8; 32]> = Zeroizing::new(
                    bytes
                        .as_slice()
                        .try_into()
                        .map_err(|_| AuthError::storage(format!("the master key file {} does not hold 32 bytes", path.display())))?,
                );
                Ok((MasterKey::from_bytes(&key)?, KeySource::File(path)))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let key = Zeroizing::new(random::bytes::<32>()?);
                let master = MasterKey::from_bytes(&key)?;
                std::fs::create_dir_all(data)
                    .map_err(|error| AuthError::storage(format!("the data directory {} cannot be made: {error}", data.display())))?;
                let made = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).and_then(|mut file| {
                    file.write_all(key.as_slice())?;
                    file.sync_all()
                });
                made.map_err(|error| AuthError::storage(format!("the master key file {} cannot be made: {error}", path.display())))?;
                tracing::info!(path = %path.display(), "made a new master key file");
                Ok((master, KeySource::NewFile(path)))
            }
            Err(error) => Err(unreadable(&path, &error)),
        }
    }

    /// Checks the key against `_meta('auth_key_check')` of `db`. A database with no row in a table that the key
    /// wraps or keys takes each key, and gets this key's check value.
    ///
    /// # Errors
    ///
    /// `storage` when the database holds such rows and its check value is missing or of another key (the message
    /// names `ferrobase auth reset-secrets`), or on a database error.
    pub fn check(&self, db: &Database) -> AuthResult<()> {
        let check = self.check;
        let outcome = db
            .with_writer(move |conn| -> rusqlite::Result<Result<(), bool>> {
                let stored: Option<Vec<u8>> =
                    conn.query_row("SELECT value FROM _meta WHERE key = ?1", [KEY_CHECK], |row| row.get(0)).optional()?;
                if stored.as_deref().is_some_and(|stored| bool::from(stored.ct_eq(&check))) {
                    return Ok(Ok(()));
                }
                if has_keyed_rows(conn)? {
                    return Ok(Err(stored.is_some()));
                }
                conn.execute("INSERT OR REPLACE INTO _meta (key, value) VALUES (?1, ?2)", rusqlite::params![KEY_CHECK, check.as_slice()])?;
                Ok(Ok(()))
            })
            .map_err(|error| AuthError::storage(format!("the key check cannot run: {error}")))?
            .map_err(|error| AuthError::storage(format!("the key check cannot run: {error}")))?;
        outcome.map_err(|had_check| {
            let what = if had_check { "its key check was made with another master key" } else { "it has no key check" };
            AuthError::storage(format!(
                "the master key does not fit this database: it holds wrapped secrets, and {what}. Give the right key \
                 ({SECRET_KEY_ENV} or the file {SECRET_KEY_FILE} of the data directory), or run `ferrobase auth reset-secrets` \
                 to start again with a new key (it deletes the wrapped secrets and ends each session)"
            ))
        })
    }

    /// The sub-key of `label`.
    #[must_use]
    pub fn sub_key(&self, label: Label) -> SubKey {
        self.subs[label.index()].clone()
    }
}

/// True when a table of [`KEYED_TABLES`] exists and has a row.
fn has_keyed_rows(conn: &rusqlite::Connection) -> rusqlite::Result<bool> {
    for table in KEYED_TABLES {
        let exists: bool =
            conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)", [table], |row| row.get(0))?;
        // The table name is a constant of this module.
        if exists && conn.query_row(&format!("SELECT EXISTS (SELECT 1 FROM \"{table}\")"), [], |row| row.get::<_, bool>(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}
