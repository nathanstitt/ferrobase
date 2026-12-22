//! The master key and its sub-keys (spec section 10).
//!
//! The master key is 32 random bytes outside the database: `FERROBASE_SECRET_KEY` (base64url, no padding) from the
//! process environment or the `.env` file, else the file `<data>/secret.key` (32 raw bytes, mode 0600, owned by the
//! user of the process), which the first start makes. Each source fails closed: a wrong value stops the start with a
//! message that names the source and holds no key byte, and no file is made or changed then. `_meta('auth_key_check')`
//! holds a keyed hash of a fixed text, so that a start with another key stops before it opens a wrapped value; the
//! first keyed write writes it, in its own transaction.
//!
//! The sub-keys come from HKDF-SHA-256 (no salt) with one label for each use. A label is a wrapping label or a hash
//! label, never both: a [`WrapKey`] only seals and opens, a [`MacKey`] only hashes. A wrapped value is
//! XChaCha20-Poly1305 with a random nonce of 24 bytes; its associated data is the table name, a 0 byte and the row's
//! key, so a value cannot move to another table or row. The key bytes are erased when their holder is dropped.
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::{
    fmt,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use chacha20poly1305::{
    KeyInit as _, XChaCha20Poly1305,
    aead::{Aead, Payload},
};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use ferrobase_data::{Database, authorizer};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rusqlite::{
    OptionalExtension,
    hooks::{AuthAction, AuthContext},
};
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

/// The lock file of the data directory, which a running server holds (`lock_data_dir` of the binary).
const LOCK_FILE: &str = "lock";

/// The `_meta` key of the key check.
const KEY_CHECK: &str = "auth_key_check";

/// The text whose keyed hash is the key check.
const KEY_CHECK_TEXT: &[u8] = b"ferrobase/1/key-check";

/// The tables whose rows hold a value that the master key wraps or keys. A database with a row in one of them is
/// bound to its key. A table that does not exist yet counts as empty. `reset-secrets` deletes their rows.
pub(crate) const KEYED_TABLES: [&str; 9] =
    ["_signing_keys", "_totp", "_oauth_providers", "_oauth_flows", "_pending", "_otp", "_secrets", "_tls_certs", "_acme_accounts"];

/// The file of a new master key while a rotation runs (spec 10). A start that finds it beside [`SECRET_KEY_FILE`] keeps
/// the key that fits the check value ([`MasterKey::settle`]).
pub const NEW_KEY_FILE: &str = "secret.key.new";

/// The pending file of a rotation with `--to-env` (review 14, item 2): written before its transaction, removed when the
/// marker is in [`SECRET_KEY_FILE`]. While it is there the key may be in `FERROBASE_SECRET_KEY`: a start reads it
/// ([`MasterKey::load`], [`MasterKey::settle`]) and `reset-secrets` refuses.
pub const PENDING_ENV_FILE: &str = "secret.key.to-env";

/// One column of a private table that holds values wrapped with the master key (decision P7).
#[derive(Debug, Clone, Copy)]
pub struct Wrapped {
    /// The table.
    pub table: &'static str,
    /// The key of a row: the associated data of each value, with the table name.
    pub key_column: &'static str,
    /// The column of the wrapped values; a null value is skipped.
    pub value_column: &'static str,
    /// The sub-key of the values.
    pub label: WrapLabel,
    /// More columns of the row that the associated data binds, after the key. With none, the associated data is the
    /// key as it is; with some, it is [`row_parts`] of the key and these columns, in this order.
    pub bound_columns: &'static [&'static str],
}

/// Each wrapped value that a master key rotation opens with the old key and seals with the new one (spec 10). Tasks 32
/// and 33 add theirs. The family key of each session is here, so the reuse of a token from before a rotation is still
/// detected after it (the ruling after Task 12). The TOTP secrets are here (Task 24): of a complete enrolment
/// (`_totp`), and of an enrolment step that is not complete (`_pending.secret`, bound to the hash of the pending token,
/// its user and its purpose: review 24, item 4). The stored client secret of each provider is here (Task 32; a
/// secret of the environment is not stored). The PKCE verifier of each open provider flow is here (Task 33), bound to
/// the hash of its state. The sealed grace pairs of `_sessions` are not here: a rotation erases them.
pub static WRAPPED: &[Wrapped] = &[
    Wrapped { table: "_signing_keys", key_column: "kid", value_column: "secret", label: WrapLabel::SigningKey, bound_columns: &[] },
    Wrapped { table: "_sessions", key_column: "id", value_column: "family_key", label: WrapLabel::RefreshFamily, bound_columns: &[] },
    Wrapped { table: "_totp", key_column: "user", value_column: "secret", label: WrapLabel::Totp, bound_columns: &[] },
    Wrapped { table: "_pending", key_column: "hash", value_column: "secret", label: WrapLabel::Totp, bound_columns: &["user", "purpose"] },
    Wrapped { table: "_oauth_providers", key_column: "id", value_column: "client_secret", label: WrapLabel::Oauth, bound_columns: &[] },
    Wrapped { table: "_oauth_flows", key_column: "state_hash", value_column: "verifier", label: WrapLabel::Oauth, bound_columns: &[] },
    // The associated data is the table and the key name, so a value cannot move to the row of another key.
    Wrapped { table: "_secrets", key_column: "key", value_column: "value", label: WrapLabel::ConfigSecret, bound_columns: &[] },
    // The associated data is the table and the name (or the directory), so a key or a credential cannot move to another row.
    Wrapped { table: "_tls_certs", key_column: "name", value_column: "key", label: WrapLabel::Tls, bound_columns: &[] },
    Wrapped { table: "_acme_accounts", key_column: "directory", value_column: "credentials", label: WrapLabel::Tls, bound_columns: &[] },
];

/// The associated data of a row from several parts: each part as its length (4 bytes, big endian) and its bytes, so
/// that no two lists of parts give the same bytes.
#[must_use]
pub fn row_parts(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(parts.iter().map(|part| part.len() + 4).sum());
    for part in parts {
        // A part longer than 4 GiB does not occur (a hash, an id, a purpose); its length is cut to the bound.
        let length = u32::try_from(part.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(part);
    }
    out
}

/// The bytes of a row key as associated data: the text or the blob as it is.
fn key_bytes(value: &rusqlite::types::Value) -> AuthResult<Vec<u8>> {
    match value {
        rusqlite::types::Value::Text(text) => Ok(text.as_bytes().to_vec()),
        rusqlite::types::Value::Blob(bytes) => Ok(bytes.clone()),
        _ => Err(AuthError::storage("the key of a row with a wrapped value is not text or a blob")),
    }
}

/// The statements of one wrapped table of a Rust package (ruling 4 of plan mail-1b), from its decl
/// (`ferrobase_packages::rust::wrapped_of`). The texts are static texts of the decl; each runs under a layer of the
/// authorizer that lets it read and write `table` only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageWrapped {
    /// The package: the package part of the label of its sub-key.
    pub package: String,
    /// The private table of the package.
    pub table: &'static str,
    /// The package label of the seal.
    pub label: &'static str,
    /// Gives `(key, aad, value)` for each sealed value.
    pub select: &'static str,
    /// Sets `?1` (the new value) where the key is `?2`.
    pub update: &'static str,
    /// Removes the sealed values (`secrets.reset`).
    pub reset: &'static str,
}

/// The code at the start of the message of a refused statement of a wrapped table.
const WRAPPED_SCOPE: &str = "wrapped_table";

impl PackageWrapped {
    /// The layer of a statement of this table: it reads and writes `table` of the database `main` only, calls no
    /// function of [`ferrobase_data::DENIED_SQL_FUNCTIONS`] (the list of raw SQL), and does nothing else (no other
    /// table, no schema change, no pragma, no transaction). The message names the tables and the function, never a value.
    fn layer(&self) -> authorizer::Layer {
        let (package, table) = (self.package.clone(), self.table);
        Box::new(move |context: &AuthContext<'_>| {
            let reached = match context.action {
                AuthAction::Read { table_name, .. }
                | AuthAction::Insert { table_name }
                | AuthAction::Update { table_name, .. }
                | AuthAction::Delete { table_name } => table_name,
                AuthAction::Select => return Ok(()),
                AuthAction::Function { function_name } => {
                    let denied = ferrobase_data::DENIED_SQL_FUNCTIONS.iter().any(|name| name.eq_ignore_ascii_case(function_name));
                    return if denied {
                        Err(format!(
                            "{WRAPPED_SCOPE}: a statement of the table {table} of the package {package} cannot call the function {function_name}"
                        ))
                    } else {
                        Ok(())
                    };
                }
                _ => {
                    return Err(format!(
                        "{WRAPPED_SCOPE}: a statement of the table {table} of the package {package} can only read and write that table"
                    ));
                }
            };
            let database = context.database_name.unwrap_or_default();
            if database != "main" {
                return Err(format!(
                    "{WRAPPED_SCOPE}: a statement of the table {table} of the package {package} cannot reach the database {database}"
                ));
            }
            if reached.eq_ignore_ascii_case(table) {
                Ok(())
            } else {
                Err(format!(
                    "{WRAPPED_SCOPE}: a statement of the table {table} of the package {package} cannot read or write the table {reached}"
                ))
            }
        })
    }

    /// Runs `work`, which prepares and runs the statements of this table, with [`PackageWrapped::layer`] on the stack of
    /// this thread. A refusal of the layer wins over the result of `work`.
    fn scoped<T>(&self, work: impl FnOnce() -> rusqlite::Result<T>) -> AuthResult<T> {
        authorizer::clear_last_refusal();
        let pushed = authorizer::push(self.layer());
        let result = work();
        drop(pushed);
        match (authorizer::take_last_refusal(), result) {
            (Some(message), _) => Err(AuthError::storage(message)),
            (None, Ok(value)) => Ok(value),
            (None, Err(error)) => Err(AuthError::storage(format!(
                "the sealed values of the table {} of the package {} cannot be read or written: {error}",
                self.table, self.package
            ))),
        }
    }

    /// The sub-key of this table under `master`.
    fn key(&self, master: &MasterKey) -> AuthResult<WrapKey> {
        master.package_wrap(&self.package, self.label).map_err(|error| {
            AuthError::storage(format!("the sub-key of the table {} of the package {} cannot be made: {error}", self.table, self.package))
        })
    }
}

/// True when the table `table` exists (a package that is compiled in may not be installed).
fn table_exists(conn: &rusqlite::Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)", [table], |row| row.get(0))
}

/// Opens each value of the wrapped tables `packages` with `old` and seals it with `new`, in the transaction `tx`, and
/// returns the count. A table that does not exist is skipped.
fn rewrap_packages(tx: &rusqlite::Transaction<'_>, old: &MasterKey, new: &MasterKey, packages: &[PackageWrapped]) -> AuthResult<usize> {
    let failed = |error: rusqlite::Error| AuthError::storage(format!("the wrapped tables cannot be read: {error}"));
    let mut count = 0;
    for wrapped in packages {
        if !table_exists(tx, wrapped.table).map_err(failed)? {
            continue;
        }
        let (old_key, new_key) = (wrapped.key(old)?, wrapped.key(new)?);
        type Found = (rusqlite::types::Value, rusqlite::types::Value, Vec<u8>);
        let rows: Vec<Found> = wrapped.scoped(|| {
            let mut statement = tx.prepare(wrapped.select)?;
            statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect()
        })?;
        for (key, aad, sealed) in rows {
            let aad = key_bytes(&aad)?;
            // The message names the table and the package, never the key, the aad or the value of the row.
            let plain = old_key.open(PACKAGE_TABLE, &aad, &sealed).map_err(|_| {
                AuthError::storage(format!(
                    "a sealed value of the table {} of the package {} does not open with the current master key",
                    wrapped.table, wrapped.package
                ))
            })?;
            let resealed = new_key.seal(PACKAGE_TABLE, &aad, &plain)?;
            let changed = wrapped.scoped(|| tx.execute(wrapped.update, rusqlite::params![resealed, key]))?;
            if changed != 1 {
                return Err(AuthError::storage(format!(
                    "the update of the table {} of the package {} changed {changed} rows for one sealed value",
                    wrapped.table, wrapped.package
                )));
            }
            count += 1;
        }
    }
    Ok(count)
}

/// Runs the `reset` statement of each wrapped table of `packages` that exists, in the transaction `tx`.
///
/// # Errors
///
/// `storage` when a statement is refused or fails.
pub(crate) fn reset_packages(tx: &rusqlite::Transaction<'_>, packages: &[PackageWrapped]) -> AuthResult<()> {
    for wrapped in packages {
        if table_exists(tx, wrapped.table).map_err(|error| AuthError::storage(format!("the wrapped tables cannot be read: {error}")))? {
            wrapped.scoped(|| tx.execute(wrapped.reset, []))?;
        }
    }
    Ok(())
}

/// True when a wrapped table of `packages` exists and its `select` gives a row.
fn has_package_rows(conn: &rusqlite::Connection, packages: &[PackageWrapped]) -> AuthResult<bool> {
    for wrapped in packages {
        if !table_exists(conn, wrapped.table).map_err(|error| AuthError::storage(format!("the wrapped tables cannot be read: {error}")))? {
            continue;
        }
        let found = wrapped.scoped(|| {
            let mut statement = conn.prepare(wrapped.select)?;
            let mut rows = statement.query([])?;
            let found = rows.next()?.is_some();
            Ok(found)
        })?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Opens each value of [`WRAPPED`] with `old` and seals it with `new`, then each value of the wrapped tables of the
/// packages `packages` (ruling 5 of plan mail-1b), in the transaction `tx`, and returns the count. Each statement text
/// of a core row is built from the constants of [`WRAPPED`] only; each of a package is a static text of its decl.
///
/// # Errors
///
/// `storage` when a value does not open (it was changed, or another key sealed it), when the layer of a wrapped table
/// refuses a statement, or on a database error. The caller then rolls the transaction back.
pub fn rewrap_all(tx: &rusqlite::Transaction<'_>, old: &MasterKey, new: &MasterKey, packages: &[PackageWrapped]) -> AuthResult<usize> {
    let core = rewrap_core(tx, old, new)?;
    Ok(core + rewrap_packages(tx, old, new, packages)?)
}

/// [`rewrap_all`] for the rows of [`WRAPPED`].
fn rewrap_core(tx: &rusqlite::Transaction<'_>, old: &MasterKey, new: &MasterKey) -> AuthResult<usize> {
    let failed = |error: rusqlite::Error| AuthError::storage(format!("the wrapped values cannot be read or written: {error}"));
    let mut count = 0;
    for wrapped in WRAPPED {
        let Wrapped { table, key_column, value_column, label, bound_columns } = *wrapped;
        let bound: String = bound_columns.iter().map(|column| format!(", \"{column}\"")).collect();
        let select = format!("SELECT \"{key_column}\", \"{value_column}\"{bound} FROM \"{table}\" WHERE \"{value_column}\" IS NOT NULL");
        type Found = (rusqlite::types::Value, Vec<u8>, Vec<rusqlite::types::Value>);
        let rows: Vec<Found> = tx
            .prepare(&select)
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        let extra = (0..bound_columns.len()).map(|n| row.get(n + 2)).collect::<rusqlite::Result<Vec<_>>>()?;
                        Ok((row.get(0)?, row.get(1)?, extra))
                    })?
                    .collect()
            })
            .map_err(failed)?;
        let update = format!("UPDATE \"{table}\" SET \"{value_column}\" = ?1 WHERE \"{key_column}\" = ?2");
        for (key, sealed, extra) in rows {
            let row = if extra.is_empty() {
                key_bytes(&key)?
            } else {
                let parts = std::iter::once(&key).chain(&extra).map(key_bytes).collect::<AuthResult<Vec<_>>>()?;
                row_parts(&parts.iter().map(Vec::as_slice).collect::<Vec<_>>())
            };
            // The key of a `_secrets` row is a name of the operator, who can then remove that row; the keys of the other
            // tables are ids, which stay out of a message.
            let plain = old.wrap_key(label).open(table, &row, &sealed).map_err(|error| match &key {
                rusqlite::types::Value::Text(name) if table == "_secrets" => {
                    AuthError::storage(format!("the stored secret {name:?} does not open with the current master key: {}", error.message))
                }
                _ => error,
            })?;
            let resealed = new.wrap_key(label).seal(table, &row, &plain)?;
            tx.execute(&update, rusqlite::params![resealed, key]).map_err(failed)?;
            count += 1;
        }
    }
    Ok(count)
}

/// Binds the database of `tx` to `new` in place of `old`: the stored check value must be of `old` (or missing), and
/// becomes the one of `new`.
pub(crate) fn rebind(tx: &rusqlite::Transaction<'_>, old: &MasterKey, new: &MasterKey) -> Result<(), BindError> {
    old.binding().write(tx)?;
    tx.execute("UPDATE _meta SET value = ?1 WHERE key = ?2", rusqlite::params![new.check.as_slice(), KEY_CHECK])?;
    Ok(())
}

/// Writes `key` to `<data>/secret.key.new` with mode 0600 and syncs it and the directory: the first step of a rotation
/// (spec 10). A file of an earlier try that has the name goes first.
///
/// # Errors
///
/// `storage` when the file cannot be written.
#[cfg(unix)]
pub(crate) fn write_new_key_file(data: &Path, key: &[u8; 32]) -> AuthResult<()> {
    let path = data.join(NEW_KEY_FILE);
    let failed =
        |error: &dyn fmt::Display| AuthError::storage(format!("the new master key file {} cannot be written: {error}", path.display()));
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(failed(&error)),
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(&path)
        .and_then(|mut file| {
            file.write_all(key)?;
            file.sync_all()
        })
        .map_err(|error| failed(&error))?;
    std::fs::File::open(data).and_then(|dir| dir.sync_all()).map_err(|error| failed(&error))
}

/// Renames `<data>/secret.key.new` over `<data>/secret.key` and syncs the directory: the step after the commit.
///
/// # Errors
///
/// `storage` when the rename fails; the next start then takes the new file ([`MasterKey::settle`]).
pub(crate) fn install_new_key_file(data: &Path) -> AuthResult<()> {
    let failed = |error: &dyn fmt::Display| {
        AuthError::storage(format!(
            "the new master key is in {}, but it cannot take the name {SECRET_KEY_FILE}: {error}; the next start takes it",
            data.join(NEW_KEY_FILE).display()
        ))
    };
    std::fs::rename(data.join(NEW_KEY_FILE), data.join(SECRET_KEY_FILE)).map_err(|error| failed(&error))?;
    std::fs::File::open(data).and_then(|dir| dir.sync_all()).map_err(|error| failed(&error))
}

/// Removes `<data>/secret.key.new` after a rotation that did not commit. A file that is not there is no error.
pub(crate) fn remove_new_key_file(data: &Path) {
    if let Err(error) = std::fs::remove_file(data.join(NEW_KEY_FILE))
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "the new master key file of a rotation that did not commit cannot be removed; the next start removes it");
    }
}

/// True when `<data>/secret.key` holds the key `master`. A missing file and the marker of a key in the environment are
/// false.
///
/// # Errors
///
/// `storage` when the file exists and cannot be read.
pub(crate) fn key_file_holds(data: &Path, master: &MasterKey) -> AuthResult<bool> {
    let path = data.join(SECRET_KEY_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => match read_key_or_marker(&path)? {
            KeyFile::Key(key) => Ok(bool::from(MasterKey::from_bytes(&key)?.check.ct_eq(&master.check))),
            KeyFile::EnvMarker => Ok(false),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(unreadable(&path, &error)),
    }
}

/// True when `<data>/secret.key` holds a key whose check value is the one that `db` stores (review 12, item 8): that
/// key is not lost. A missing or unreadable file, the marker, or a database with no check value is false.
///
/// # Errors
///
/// `storage` when the check value cannot be read.
pub(crate) fn key_file_fits(data: &Path, db: &Database) -> AuthResult<bool> {
    let stored: Option<Vec<u8>> = db
        .auth_read(|conn| conn.query_row("SELECT value FROM _meta WHERE key = ?1", [KEY_CHECK], |row| row.get(0)).optional())
        .map_err(|error| AuthError::storage(format!("the key check cannot be read: {error}")))?;
    let Some(stored) = stored else { return Ok(false) };
    let Ok(KeyFile::Key(key)) = read_key_or_marker(&data.join(SECRET_KEY_FILE)) else { return Ok(false) };
    Ok(bool::from(MasterKey::from_bytes(&key)?.check.ct_eq(&stored)))
}

/// True when `<data>/secret.key` holds [`ENV_MARKER`] (review 13, item 2), or the pending file of a rotation with
/// `--to-env` is there (review 14, item 2): the key may be in `FERROBASE_SECRET_KEY`, so it is not lost. A missing or
/// unreadable file, or a key, with no pending file, is false.
pub(crate) fn key_file_is_env_marker(data: &Path) -> bool {
    pending_env(data) || matches!(read_key_or_marker(&data.join(SECRET_KEY_FILE)), Ok(KeyFile::EnvMarker))
}

/// True when the pending file of a rotation with `--to-env` ([`PENDING_ENV_FILE`]) is in `data`.
fn pending_env(data: &Path) -> bool {
    std::fs::symlink_metadata(data.join(PENDING_ENV_FILE)).is_ok()
}

/// The error of a start whose master key is in `FERROBASE_SECRET_KEY` and not given: it names the variable and the
/// `--key-out` file of the rotation, and never advises `reset-secrets`.
fn key_in_env(path: &Path) -> AuthError {
    AuthError::storage(format!(
        "the master key of this data directory is in the variable {SECRET_KEY_ENV}: a master key rotation with --to-env \
         moved it there, and {} holds no key. Set {SECRET_KEY_ENV} (in the environment or the .env file) to the value of \
         the --key-out file of that rotation",
        path.display()
    ))
}

/// Writes the pending file of a rotation with `--to-env` before its transaction (review 14, item 2): it holds
/// [`ENV_MARKER`], and says that the key may be in the variable from the commit on. It stays until the marker is in
/// `secret.key`, so a failure of the marker after the commit loses no state: a start and `reset-secrets` read it.
///
/// # Errors
///
/// `storage` when the file cannot be written; nothing changed then.
#[cfg(unix)]
pub(crate) fn write_pending_env(data: &Path) -> AuthResult<()> {
    place_marker(data, PENDING_ENV_FILE).map_err(|error| {
        AuthError::storage(format!("the rotation did not start: {} cannot be written: {error}", data.join(PENDING_ENV_FILE).display()))
    })
}

/// Removes the pending file of a rotation with `--to-env`. A missing file is no error.
///
/// # Errors
///
/// `storage` when the file is there and cannot be removed.
pub(crate) fn remove_pending_env(data: &Path) -> AuthResult<()> {
    let path = data.join(PENDING_ENV_FILE);
    match std::fs::remove_file(&path) {
        Ok(()) => std::fs::File::open(data)
            .and_then(|dir| dir.sync_all())
            .map_err(|error| AuthError::storage(format!("the directory of {} cannot be synced: {error}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AuthError::storage(format!("{} cannot be removed: {error}", path.display()))),
    }
}

/// The length of the nonce of a wrapped value.
const NONCE_BYTES: usize = 24;

/// The length of the tag of a wrapped value.
const TAG_BYTES: usize = 16;

// The env values moved to the config crate; the paths `ferrobase_auth::secrets::EnvValues` keep working.
pub use ferrobase_config::{EnvSource, EnvValues};

/// Where the master key came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// `FERROBASE_SECRET_KEY` of the process environment.
    Env,
    /// `FERROBASE_SECRET_KEY` of the `.env` file.
    EnvFile,
    /// The key file, which existed.
    File(PathBuf),
    /// The key file, which this load made.
    NewFile(PathBuf),
}

/// A use of a sub-key that wraps values (spec section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WrapLabel {
    /// Encrypts the secret part of each signing key.
    SigningKey,
    /// Encrypts TOTP secrets.
    Totp,
    /// Encrypts provider client secrets and the PKCE verifier of a flow.
    Oauth,
    /// Encrypts the pair of tokens of the last rotation of a session for the grace time (spec 8, review 9 item 2).
    RefreshGrace,
    /// Encrypts the family key of a session, from which the secret of each generation of its refresh token comes
    /// (spec 8, the ruling after Task 11).
    RefreshFamily,
    /// Encrypts the configuration secrets of the table `_secrets` (`ferrobase config secret set`).
    ConfigSecret,
    /// Encrypts the private keys of `_tls_certs` and the credentials of `_acme_accounts` (part 1e-8).
    Tls,
}

impl WrapLabel {
    const ALL: [WrapLabel; 7] = [
        WrapLabel::SigningKey,
        WrapLabel::Totp,
        WrapLabel::Oauth,
        WrapLabel::RefreshGrace,
        WrapLabel::RefreshFamily,
        WrapLabel::ConfigSecret,
        WrapLabel::Tls,
    ];

    fn index(self) -> usize {
        match self {
            WrapLabel::SigningKey => 0,
            WrapLabel::Totp => 1,
            WrapLabel::Oauth => 2,
            WrapLabel::RefreshGrace => 3,
            WrapLabel::RefreshFamily => 4,
            WrapLabel::ConfigSecret => 5,
            WrapLabel::Tls => 6,
        }
    }

    /// The HKDF label text of spec section 10.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            WrapLabel::SigningKey => "ferrobase/1/wrap/signing-key",
            WrapLabel::Totp => "ferrobase/1/wrap/totp",
            WrapLabel::Oauth => "ferrobase/1/wrap/oauth",
            WrapLabel::RefreshGrace => "ferrobase/1/wrap/refresh-grace",
            WrapLabel::RefreshFamily => "ferrobase/1/wrap/refresh-family",
            WrapLabel::ConfigSecret => "ferrobase/1/wrap/config-secret",
            WrapLabel::Tls => "ferrobase/1/wrap/tls",
        }
    }
}

/// A use of a sub-key that makes keyed hashes (spec section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MacLabel {
    /// The keyed hash of OTP codes.
    Code,
    /// The keyed hash of names in the throttle maps.
    Throttle,
    /// Reserved for part 1e: the signature of file URLs.
    FileUrl,
    /// The keyed hash of an unknown sign-in name in a log line (review 10, item 8): a log line never holds a value
    /// that also keys the throttle maps.
    LogName,
    /// The MAC of a signed token of a public route (`tokens.sign`, plan 3b ruling 23). A master key rotation makes each
    /// token invalid, as it does for OTP codes: nothing is stored under this key.
    RouteToken,
    /// The keyed hash of a one-time code of a public route (`codes.issue`, plan 3b ruling 23). A master key rotation makes
    /// each live code invalid, as it does for OTP codes (their stored hash is not sealed again).
    RouteCode,
    /// The MAC of the normal form of an app password text (plan dav-1a, ruling 9), stored in `_api_tokens.hash`. A
    /// master key rotation makes each stored MAC invalid.
    AppPassword,
    /// The key of an entry of the credential cache of HTTP Basic (plan dav-1a, ruling 4). Nothing stored uses it.
    BasicCache,
}

impl MacLabel {
    const ALL: [MacLabel; 8] = [
        MacLabel::Code,
        MacLabel::Throttle,
        MacLabel::FileUrl,
        MacLabel::LogName,
        MacLabel::RouteToken,
        MacLabel::RouteCode,
        MacLabel::AppPassword,
        MacLabel::BasicCache,
    ];

    fn index(self) -> usize {
        match self {
            MacLabel::Code => 0,
            MacLabel::Throttle => 1,
            MacLabel::FileUrl => 2,
            MacLabel::LogName => 3,
            MacLabel::RouteToken => 4,
            MacLabel::RouteCode => 5,
            MacLabel::AppPassword => 6,
            MacLabel::BasicCache => 7,
        }
    }

    /// The HKDF label text of spec section 10.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            MacLabel::Code => "ferrobase/1/mac/code",
            MacLabel::Throttle => "ferrobase/1/mac/throttle",
            MacLabel::FileUrl => "ferrobase/1/sign/file-url",
            MacLabel::LogName => "ferrobase/1/mac/log-name",
            MacLabel::RouteToken => "ferrobase/1/mac/route-token",
            MacLabel::RouteCode => "ferrobase/1/mac/route-code",
            MacLabel::AppPassword => "ferrobase/1/mac/app-password",
            MacLabel::BasicCache => "ferrobase/1/mac/basic-cache",
        }
    }
}

/// The 32 bytes of the HKDF output for `label`.
fn derive(master: &[u8; 32], label: &str) -> AuthResult<Zeroizing<[u8; 32]>> {
    let mut okm = Zeroizing::new([0_u8; 32]);
    Hkdf::<Sha256>::new(None, master)
        .expand(label.as_bytes(), okm.as_mut_slice())
        .map_err(|_| AuthError::storage(format!("the sub-key {label} cannot be made")))?;
    Ok(okm)
}

/// True for `^[a-z][a-z0-9-]{0,31}$`: the form of the label of a package sub-key.
#[must_use]
pub fn is_package_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// Why a package sub-key, seal or hash is refused. The text of each is a code, never a key or a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackageKeyError {
    /// The label (or the package name) is not of the allowed form.
    #[error("invalid_label")]
    InvalidLabel,
    /// The value was changed, is of another package, label or row, or was sealed with another key.
    #[error("open_failed")]
    OpenFailed,
    /// The system gives no random bytes or a key cannot be made.
    #[error("storage")]
    Storage,
    /// The master key that the write transaction read does not fit the key check of the database: a rotation changed
    /// the key and did not commit. Nothing is sealed.
    #[error("other_key")]
    OtherKey,
}

/// The HKDF label text of a package sub-key. The package name comes from the context, never from the package's own
/// input; it must hold no `/`, so that two pairs of (package, label) never give one text.
fn package_label_text(kind: &str, package: &str, label: &str) -> Result<String, PackageKeyError> {
    if !is_package_label(label) || package.is_empty() || package.contains('/') {
        return Err(PackageKeyError::InvalidLabel);
    }
    Ok(format!("ferrobase/1/{kind}/pkg/{package}/{label}"))
}

/// The table text of the associated data of a package seal.
const PACKAGE_TABLE: &str = "pkg";

/// A sub-key that seals and opens values.
pub struct WrapKey {
    name: String,
    aead: XChaCha20Poly1305,
}

impl fmt::Debug for WrapKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WrapKey({})", self.name)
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

impl WrapKey {
    fn derive(master: &[u8; 32], label: WrapLabel) -> AuthResult<WrapKey> {
        let okm = derive(master, label.text())?;
        WrapKey::from_okm(label.text(), &okm)
    }

    fn from_okm(name: &str, okm: &[u8; 32]) -> AuthResult<WrapKey> {
        let aead = XChaCha20Poly1305::new_from_slice(okm.as_slice())
            .map_err(|_| AuthError::storage(format!("the sub-key {name} is not a cipher key")))?;
        Ok(WrapKey { name: name.to_owned(), aead })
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

    /// Decrypts a value of [`WrapKey::seal`] for the same table and row.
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
}

/// A sub-key that makes keyed hashes.
pub struct MacKey {
    name: String,
    hmac: Hmac<Sha256>,
}

impl fmt::Debug for MacKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MacKey({})", self.name)
    }
}

impl MacKey {
    fn derive(master: &[u8; 32], label: MacLabel) -> AuthResult<MacKey> {
        let okm = derive(master, label.text())?;
        MacKey::from_okm(label.text(), &okm)
    }

    fn from_okm(name: &str, okm: &[u8; 32]) -> AuthResult<MacKey> {
        let hmac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(okm.as_slice())
            .map_err(|_| AuthError::storage(format!("the sub-key {name} is not a MAC key")))?;
        Ok(MacKey { name: name.to_owned(), hmac })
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

/// The master key: its sub-keys, its check value and the pseudo-random key (PRK) of its HKDF extract, from which a
/// package sub-key is derived at each call (the labels of a package are not known when the key loads). The master key
/// bytes are not kept. The PRK has the power of the master key for HKDF, so it is in `Zeroizing`.
pub struct MasterKey {
    /// One wrapping key for each wrapping label, at the label's index.
    wraps: [WrapKey; WrapLabel::ALL.len()],
    /// One hash key for each hash label, at the label's index.
    macs: [MacKey; MacLabel::ALL.len()],
    check: [u8; 32],
    prk: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey(..)")
    }
}

fn unreadable(path: &Path, error: &dyn fmt::Display) -> AuthError {
    AuthError::storage(format!("the master key file {} cannot be read: {error}", path.display()))
}

/// Reads the key file: one open with `O_NOFOLLOW` (a link is refused) and `O_NONBLOCK` (a FIFO cannot hold the start),
/// then the checks on the open file: a regular file, mode 0600, owned by the effective user of the process, 32 bytes.
#[cfg(unix)]
fn read_key_file(path: &Path) -> AuthResult<Zeroizing<[u8; 32]>> {
    match read_key_or_marker(path)? {
        KeyFile::Key(key) => Ok(key),
        KeyFile::EnvMarker => Err(key_in_env(path)),
    }
}

/// Writes a new master key to `path` as the line `FERROBASE_SECRET_KEY=<base64url>` of a `.env` file, before a rotation
/// with `--to-env` sends it (review 12, item 1): the file must not exist; it is made with mode 0600 (no link is
/// followed), and the file and its directory are synced. So the key is on disk before any database row is sealed with
/// it, and the file opens the data (`--env-file`). Returns the key as the op takes it (base64url).
///
/// # Errors
///
/// `invalid_request` when the file exists; `storage` when it cannot be written.
#[cfg(unix)]
pub fn write_key_out(path: &Path, key: &[u8; 32]) -> AuthResult<Zeroizing<String>> {
    let encoded = Zeroizing::new(BASE64URL_NOPAD.encode(key));
    let line = Zeroizing::new(format!("{SECRET_KEY_ENV}={}\n", encoded.as_str()));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(path)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => AuthError::new(
                "invalid_request",
                400,
                format!("{} exists: --key-out takes a new file, so that no key is lost", path.display()),
            ),
            _ => AuthError::storage(format!("the key file {} cannot be made: {error}", path.display())),
        });
    let written = file.and_then(|mut file| {
        file.write_all(line.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|error| AuthError::storage(format!("the key file {} cannot be written: {error}", path.display())))
    });
    if let Err(error) = written {
        if error.code != "invalid_request" {
            let _ = std::fs::remove_file(path);
        }
        return Err(error);
    }
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    std::fs::File::open(&dir)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| AuthError::storage(format!("the directory of the key file {} cannot be synced: {error}", path.display())))?;
    Ok(encoded)
}

/// The text of `secret.key` after a master key rotation with `--to-env` (review 12, item 5): no key, but where it is.
/// It is not 32 bytes long, so it is never read as a key.
pub const ENV_MARKER: &[u8] = b"ferrobase: this file holds no key. The master key of this data directory is in the variable \
FERROBASE_SECRET_KEY: a rotation with --to-env moved it there.\n";

/// What a key file holds.
enum KeyFile {
    /// A key.
    Key(Zeroizing<[u8; 32]>),
    /// The marker [`ENV_MARKER`].
    EnvMarker,
}

/// The key of a key file, or its marker. The checks of [`read_key_file`] apply to both.
fn read_key_or_marker(path: &Path) -> AuthResult<KeyFile> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(path)
        .map_err(|error| unreadable(path, &error))?;
    let meta = file.metadata().map_err(|error| unreadable(path, &error))?;
    if !meta.is_file() {
        return Err(AuthError::storage(format!("the master key file {} is not a file", path.display())));
    }
    let mode = meta.mode() & 0o777;
    if mode != 0o600 {
        return Err(AuthError::storage(format!("the master key file {} has mode {mode:03o}; its mode must be 0600", path.display())));
    }
    let owner = nix::unistd::geteuid().as_raw();
    if meta.uid() != owner {
        return Err(AuthError::storage(format!(
            "the master key file {} belongs to the user {}, not to the user of this process ({owner})",
            path.display(),
            meta.uid()
        )));
    }
    let longest = ENV_MARKER.len().max(32) + 1;
    let mut bytes = Zeroizing::new(Vec::with_capacity(longest));
    // One byte more than the longest content: a longer file is refused without reading all of it.
    (&mut file).take(longest as u64).read_to_end(&mut bytes).map_err(|error| unreadable(path, &error))?;
    if bytes.as_slice() == ENV_MARKER {
        return Ok(KeyFile::EnvMarker);
    }
    bytes
        .as_slice()
        .try_into()
        .map(|key| KeyFile::Key(Zeroizing::new(key)))
        .map_err(|_| AuthError::storage(format!("the master key file {} does not hold 32 bytes", path.display())))
}

/// Puts [`ENV_MARKER`] in place of `<data>/secret.key` after a rotation with `--to-env` (review 12, item 5): a
/// temporary file (mode 0600, synced) takes the name, then the directory is synced. A crash leaves the old file or the
/// marker, never a short file.
///
/// # Errors
///
/// `storage` when the file cannot be written.
#[cfg(unix)]
pub(crate) fn write_env_marker(data: &Path) -> AuthResult<()> {
    place_marker(data, SECRET_KEY_FILE).map_err(|error| {
        AuthError::storage(format!(
            "the rotation committed and the key is in {SECRET_KEY_ENV}, but {} cannot be replaced by its marker: {error}. \
             The pending file {PENDING_ENV_FILE} stays, so a start without {SECRET_KEY_ENV} says where the key is; set \
             {SECRET_KEY_ENV} before the next start.",
            data.join(SECRET_KEY_FILE).display()
        ))
    })
}

/// Puts [`ENV_MARKER`] at `<data>/<name>`: a temporary file (mode 0600, synced) takes the name, then the directory is
/// synced.
#[cfg(unix)]
fn place_marker(data: &Path, name: &str) -> std::io::Result<()> {
    let temporary = data.join(format!("{SECRET_KEY_FILE}.new-{}", HEXLOWER.encode(&random::bytes::<8>().map_err(std::io::Error::other)?)));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(ENV_MARKER)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, data.join(name)));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    std::fs::File::open(data).and_then(|dir| dir.sync_all())
}

/// Makes the key file from a new key: a temporary file in the same directory (mode 0600, synced), linked to the final
/// name (which fails when the name exists), then the directory synced. A crash leaves no short key file. Returns
/// `None` when another start made the file first: the caller then reads that file.
#[cfg(unix)]
fn make_key_file(data: &Path, path: &Path, key: &[u8; 32]) -> AuthResult<Option<()>> {
    let made = |error: &dyn fmt::Display| AuthError::storage(format!("the master key file {} cannot be made: {error}", path.display()));
    std::fs::create_dir_all(data)
        .map_err(|error| AuthError::storage(format!("the data directory {} cannot be made: {error}", data.display())))?;
    let temporary = data.join(format!("{SECRET_KEY_FILE}.new-{}", HEXLOWER.encode(&random::bytes::<8>()?)));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(key)?;
            file.sync_all()
        });
    let linked = written.and_then(|()| std::fs::hard_link(&temporary, path));
    // The temporary name goes in each case; a failure to remove it leaves a file of no use, which is not an error.
    let _ = std::fs::remove_file(&temporary);
    match linked {
        Ok(()) => {
            std::fs::File::open(data).and_then(|dir| dir.sync_all()).map_err(|error| made(&error))?;
            Ok(Some(()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
        Err(error) => Err(made(&error)),
    }
}

/// Removes the temporary key files (`secret.key.new-*`) that a start which crashed while it made the key file left in
/// `data`; returns the count. Call it only while this process holds the lock of the data directory: a start that makes
/// the key file at the same time could lose its temporary file. A missing directory has none.
///
/// # Errors
///
/// `storage` when the directory cannot be read or a file cannot be removed.
pub fn remove_stale_key_files(data: &Path) -> AuthResult<usize> {
    let failed = |error: &dyn fmt::Display| AuthError::storage(format!("the data directory {} cannot be cleaned: {error}", data.display()));
    let entries = match std::fs::read_dir(data) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(failed(&error)),
    };
    let prefix = format!("{SECRET_KEY_FILE}.new-");
    let mut removed = 0;
    for entry in entries {
        let entry = entry.map_err(|error| failed(&error))?;
        if entry.file_name().to_str().is_some_and(|name| name.starts_with(&prefix)) {
            std::fs::remove_file(entry.path()).map_err(|error| failed(&error))?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Takes the lock of the data directory as `lock_data_dir` of the binary does (exclusive, on `<data>/lock`), for an
/// offline command while it makes the key file: a server that starts then waits for it, and cannot remove the
/// temporary key file as a stale one. `None` when another process holds the lock (a running server). The drop unlocks
/// it before the close (a child's copy of the descriptor cannot keep it).
///
/// The limits of the lock: it is an advisory `flock` (Linux, macOS). It stops only the processes that take it too (a
/// `ferrobase` server or command); a program that opens the files and takes no lock (a shell, a copy, `sqlite3`) is
/// not stopped. On a network file system (NFS, SMB) `flock` can be local to one machine, so two machines can each hold
/// it. A process that ends while it holds the lock frees it at once, also when it leaves a temporary key file.
fn hold_directory(data: &Path) -> AuthResult<Option<ferrobase_spawn::FileLock>> {
    let path = data.join(LOCK_FILE);
    let failed = |error: &dyn fmt::Display| AuthError::storage(format!("the lock {} cannot be taken: {error}", path.display()));
    std::fs::create_dir_all(data)
        .map_err(|error| AuthError::storage(format!("the data directory {} cannot be made: {error}", data.display())))?;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(|error| failed(&error))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(ferrobase_spawn::FileLock::held(file))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(failed(&error)),
    }
}

impl MasterKey {
    /// The master key of `bytes`.
    ///
    /// # Errors
    ///
    /// `storage` when a sub-key cannot be made.
    pub(crate) fn from_bytes(bytes: &[u8; 32]) -> AuthResult<MasterKey> {
        let wraps = WrapLabel::ALL.iter().map(|label| WrapKey::derive(bytes, *label)).collect::<AuthResult<Vec<_>>>()?;
        let macs = MacLabel::ALL.iter().map(|label| MacKey::derive(bytes, *label)).collect::<AuthResult<Vec<_>>>()?;
        let wraps: [WrapKey; WrapLabel::ALL.len()] = wraps.try_into().map_err(|_| AuthError::storage("the sub-keys cannot be made"))?;
        let macs: [MacKey; MacLabel::ALL.len()] = macs.try_into().map_err(|_| AuthError::storage("the sub-keys cannot be made"))?;
        let check = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(bytes)
            .map_err(|_| AuthError::storage("the master key is not a MAC key"))?
            .chain_update(KEY_CHECK_TEXT)
            .finalize()
            .into_bytes()
            .into();
        let mut prk = Zeroizing::new([0_u8; 32]);
        let (mut extracted, _) = Hkdf::<Sha256>::extract(None, bytes);
        prk.copy_from_slice(&extracted);
        zeroize::Zeroize::zeroize(extracted.as_mut_slice());
        Ok(MasterKey { wraps, macs, check, prk })
    }

    /// The HKDF output of `label` for a package sub-key, from the PRK.
    fn package_okm(&self, label: &str) -> Result<Zeroizing<[u8; 32]>, PackageKeyError> {
        let hkdf = Hkdf::<Sha256>::from_prk(self.prk.as_slice()).map_err(|_| PackageKeyError::Storage)?;
        let mut okm = Zeroizing::new([0_u8; 32]);
        hkdf.expand(label.as_bytes(), okm.as_mut_slice()).map_err(|_| PackageKeyError::Storage)?;
        Ok(okm)
    }

    /// The wrap key of `ferrobase/1/wrap/pkg/<package>/<label>`.
    ///
    /// # Errors
    ///
    /// `InvalidLabel` for a label or package name that is not allowed; `Storage` when the key cannot be made.
    pub fn package_wrap(&self, package: &str, label: &str) -> Result<WrapKey, PackageKeyError> {
        let text = package_label_text("wrap", package, label)?;
        let okm = self.package_okm(&text)?;
        WrapKey::from_okm(&text, &okm).map_err(|_| PackageKeyError::Storage)
    }

    /// The hash key of `ferrobase/1/mac/pkg/<package>/<label>`.
    ///
    /// # Errors
    ///
    /// `InvalidLabel` for a label or package name that is not allowed; `Storage` when the key cannot be made.
    pub fn package_mac(&self, package: &str, label: &str) -> Result<MacKey, PackageKeyError> {
        let text = package_label_text("mac", package, label)?;
        let okm = self.package_okm(&text)?;
        MacKey::from_okm(&text, &okm).map_err(|_| PackageKeyError::Storage)
    }

    /// Loads the master key (spec section 10) for the server, which holds the lock of the data directory:
    /// `FERROBASE_SECRET_KEY` of `env`, else `<data>/secret.key`, which it makes with mode 0600 when it does not exist
    /// and the database of the directory holds no keyed row.
    ///
    /// # Errors
    ///
    /// `storage`, with a message that names the variable or the file, when the variable is not base64url of 32 bytes,
    /// or the file is a link, is not a file, does not have mode 0600, belongs to another user, cannot be read, or does
    /// not hold 32 bytes; or when the file is missing and the database holds keyed rows (the message says to restore the
    /// file, and names `reset-secrets` as the last resort). No file is made or changed then. A sealed value in a wrapped
    /// table of `packages` (the compiled-in Rust packages) is a keyed row (ruling 5 of plan mail-1b).
    pub fn load(data: &Path, env: &EnvValues, packages: &[PackageWrapped]) -> AuthResult<(MasterKey, KeySource)> {
        Self::load_with(data, env, false, packages)
    }

    /// As [`MasterKey::load`], for a command that does not hold the lock of the data directory (the CLI with no
    /// server). It makes no key file while another process holds the lock: the key of a running server is in its
    /// environment or its file, and a new file would not be its key.
    ///
    /// # Errors
    ///
    /// As [`MasterKey::load`], and `storage` when it would make the key file while a server holds the directory.
    pub fn load_offline(data: &Path, env: &EnvValues, packages: &[PackageWrapped]) -> AuthResult<(MasterKey, KeySource)> {
        Self::load_with(data, env, true, packages)
    }

    fn load_with(data: &Path, env: &EnvValues, offline: bool, packages: &[PackageWrapped]) -> AuthResult<(MasterKey, KeySource)> {
        if let Some(found) = key_of_env(env)? {
            return Ok(found);
        }
        let path = data.join(SECRET_KEY_FILE);
        // A rotation with --to-env may have committed (review 14, item 2): only a key in the file can still be the key
        // (`settle` decides), and no new key is made.
        if pending_env(data) {
            return match read_key_or_marker(&path) {
                Ok(KeyFile::Key(key)) => Ok((MasterKey::from_bytes(&key)?, KeySource::File(path))),
                Ok(KeyFile::EnvMarker) | Err(_) => Err(key_in_env(&path)),
            };
        }
        match std::fs::symlink_metadata(&path) {
            Ok(_) => Ok((MasterKey::from_bytes(&*read_key_file(&path)?)?, KeySource::File(path))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Offline, the lock is held until the file is made (it drops at the end of this arm).
                let _held = if offline {
                    let Some(held) = hold_directory(data)? else {
                        return Err(AuthError::storage(format!(
                            "a server holds the data directory {}, and there is no master key file: give this command the \
                             key of the server ({SECRET_KEY_ENV}), or run it through the server",
                            data.display()
                        )));
                    };
                    Some(held)
                } else {
                    None
                };
                // A database with keyed rows is bound to the key that is gone (a backup restored without its key
                // file): a new key would not open them, so none is made.
                if database_has_keyed_rows(data, packages)? {
                    return Err(missing_key_file(&path));
                }
                let key = Zeroizing::new(random::bytes::<32>()?);
                match make_key_file(data, &path, &key)? {
                    Some(()) => {
                        tracing::info!(path = %path.display(), "made a new master key file");
                        Ok((MasterKey::from_bytes(&key)?, KeySource::NewFile(path)))
                    }
                    // Another start made the file first: its key is the key.
                    None => Ok((MasterKey::from_bytes(&*read_key_file(&path)?)?, KeySource::File(path))),
                }
            }
            Err(error) => Err(unreadable(&path, &error)),
        }
    }

    /// Checks the key against `_meta('auth_key_check')` of `db`. A database with no row in a table that the key wraps
    /// or keys takes each key; this check writes nothing, and the first keyed write binds the key in its own
    /// transaction.
    ///
    /// # Errors
    ///
    /// `storage` when the database holds such rows and its check value is missing or of another key (the message
    /// names `ferrobase auth reset-secrets`), or on a database error. A sealed value in a wrapped table of `packages`
    /// is such a row (ruling R8 of plan mail-1b).
    pub fn check(&self, db: &Database, packages: &[PackageWrapped]) -> AuthResult<()> {
        let (check, packages) = (self.check, packages.to_vec());
        // The keyed tables are private: the read is in the auth scope (spec 5.5).
        let outcome = db
            .auth_read(move |conn| -> rusqlite::Result<AuthResult<Result<(), bool>>> {
                let stored: Option<Vec<u8>> =
                    conn.query_row("SELECT value FROM _meta WHERE key = ?1", [KEY_CHECK], |row| row.get(0)).optional()?;
                if stored.as_deref().is_some_and(|stored| bool::from(stored.ct_eq(&check))) {
                    return Ok(Ok(Ok(())));
                }
                // A sealed value of a package binds the key as a core keyed row does (ruling R8 of plan mail-1b).
                let keyed = if has_keyed_rows(conn)? { Ok(true) } else { has_package_rows(conn, &packages) };
                Ok(keyed.map(|keyed| if keyed { Err(stored.is_some()) } else { Ok(()) }))
            })
            .map_err(|error| AuthError::storage(format!("the key check cannot run: {error}")))??;
        outcome.map_err(|had_check| {
            let what = if had_check { "its key check was made with another master key" } else { "it has no key check" };
            AuthError::storage(format!(
                "the master key does not fit this database: it holds wrapped secrets, and {what}. Give the right key \
                 ({SECRET_KEY_ENV} or the file {SECRET_KEY_FILE} of the data directory), or run `ferrobase auth reset-secrets` \
                 to start again with a new key (it deletes the wrapped secrets and ends each session)"
            ))
        })
    }

    /// For a start after a crash inside a master key rotation (spec 10): when `<data>/secret.key.new` is beside the key
    /// file, keeps the key that fits the check value of `db`, and leaves one file. Before the commit, that is the key of
    /// `self` (the new file goes); after the commit, the new key (the new file takes the name `secret.key`). A key of
    /// the environment is never changed here.
    ///
    /// # Errors
    ///
    /// `storage` when a file cannot be read, renamed or removed, or the check value cannot be read.
    pub fn settle(self, data: &Path, db: &Database, source: &KeySource) -> AuthResult<MasterKey> {
        if pending_env(data) {
            return self.settle_pending_env(data, db, source);
        }
        if !matches!(source, KeySource::File(_)) {
            return Ok(self);
        }
        let path = data.join(NEW_KEY_FILE);
        let remove = || {
            std::fs::remove_file(&path)
                .and_then(|()| std::fs::File::open(data).and_then(|dir| dir.sync_all()))
                .map_err(|error| AuthError::storage(format!("the new master key file {} cannot be removed: {error}", path.display())))
        };
        match std::fs::symlink_metadata(&path) {
            // The rotation syncs the whole file before its transaction, so a file of another length was cut by a
            // crash before the commit: it cannot be the committed key (review 12, item 2).
            Ok(meta) if meta.is_file() && meta.len() != 32 => {
                remove()?;
                tracing::warn!(path = %path.display(), bytes = meta.len(), "removed a new master key file that does not hold 32 bytes: a rotation stopped before its commit");
                return Ok(self);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(self),
            Err(error) => return Err(unreadable(&path, &error)),
        }
        let new = MasterKey::from_bytes(&*read_key_file(&path)?)?;
        let stored: Option<Vec<u8>> = db
            .auth_read(|conn| conn.query_row("SELECT value FROM _meta WHERE key = ?1", [KEY_CHECK], |row| row.get(0)).optional())
            .map_err(|error| AuthError::storage(format!("the key check cannot be read: {error}")))?;
        if stored.is_some_and(|stored| bool::from(stored.ct_eq(&new.check))) {
            install_new_key_file(data)?;
            tracing::info!(path = %path.display(), "a master key rotation committed before a stop: its new key file is the key file now");
            return Ok(new);
        }
        remove()?;
        tracing::info!(path = %path.display(), "removed the new key file of a master key rotation that did not commit");
        Ok(self)
    }

    /// [`MasterKey::settle`] with the pending file of a rotation with `--to-env` (review 14, item 2). A key that fits
    /// the check value of `db` decides: from the file, the rotation did not commit (the pending file goes); from the
    /// environment, it committed (the marker takes the place of `secret.key`, then the pending file goes). A key of the
    /// file that does not fit means the rotation committed: the start names `FERROBASE_SECRET_KEY` and the `--key-out`
    /// file. A key of the environment that does not fit is left to the key check of `Auth::open`.
    fn settle_pending_env(self, data: &Path, db: &Database, source: &KeySource) -> AuthResult<MasterKey> {
        let stored: Option<Vec<u8>> = db
            .auth_read(|conn| conn.query_row("SELECT value FROM _meta WHERE key = ?1", [KEY_CHECK], |row| row.get(0)).optional())
            .map_err(|error| AuthError::storage(format!("the key check cannot be read: {error}")))?;
        let fits = stored.is_some_and(|stored| bool::from(stored.ct_eq(&self.check)));
        match (source, fits) {
            (KeySource::File(_) | KeySource::NewFile(_), true) => {
                remove_pending_env(data)?;
                tracing::info!("removed the pending file of a rotation with --to-env that did not commit");
                Ok(self)
            }
            (KeySource::File(path) | KeySource::NewFile(path), false) => Err(key_in_env(path)),
            (KeySource::Env | KeySource::EnvFile, true) => {
                write_env_marker(data)?;
                remove_pending_env(data)?;
                tracing::info!("a rotation with --to-env committed before a stop: secret.key holds its marker now");
                Ok(self)
            }
            (KeySource::Env | KeySource::EnvFile, false) => Ok(self),
        }
    }

    /// The binding of this key to a database: its check value, which each keyed write writes in its own transaction,
    /// so the first keyed row and the check value commit together.
    pub(crate) fn binding(&self) -> KeyBinding {
        KeyBinding(self.check)
    }

    /// The sub-key that wraps the values of `label`.
    #[must_use]
    pub fn wrap_key(&self, label: WrapLabel) -> &WrapKey {
        &self.wraps[label.index()]
    }

    /// The sub-key that hashes the values of `label`.
    #[must_use]
    pub fn mac_key(&self, label: MacLabel) -> &MacKey {
        &self.macs[label.index()]
    }
}

/// The check value of a master key, to write in the transaction of a keyed write (it can move into the writer's
/// closure; the value is a keyed hash, not a key).
#[derive(Clone, Copy)]
pub(crate) struct KeyBinding([u8; 32]);

impl KeyBinding {
    /// Writes `_meta('auth_key_check')` when it is missing, and compares it when it is there. Call it in the
    /// transaction of the keyed write: the compare and the write then see the same database.
    ///
    /// # Errors
    ///
    /// [`BindError::OtherKey`] when the stored check value is of another master key (nothing is written), or a database
    /// error.
    pub(crate) fn write(self, conn: &rusqlite::Connection) -> Result<(), BindError> {
        let stored: Option<Vec<u8>> = conn.query_row("SELECT value FROM _meta WHERE key = ?1", [KEY_CHECK], |row| row.get(0)).optional()?;
        match stored {
            Some(stored) if bool::from(stored.ct_eq(&self.0)) => Ok(()),
            Some(_) => Err(BindError::OtherKey),
            None => {
                conn.execute("INSERT INTO _meta (key, value) VALUES (?1, ?2)", rusqlite::params![KEY_CHECK, self.0.as_slice()])?;
                Ok(())
            }
        }
    }
}

/// Why a keyed write did not bind its key.
#[derive(Debug)]
pub(crate) enum BindError {
    /// The database is bound to another master key.
    OtherKey,
    /// A database error.
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for BindError {
    fn from(error: rusqlite::Error) -> Self {
        BindError::Database(error)
    }
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BindError::OtherKey => write!(
                f,
                "the master key does not fit this database: its key check was made with another master key. Give the right \
                 key ({SECRET_KEY_ENV} or the file {SECRET_KEY_FILE} of the data directory), or run `ferrobase auth \
                 reset-secrets` to start again with this key (it deletes the wrapped secrets and ends each session)"
            ),
            BindError::Database(error) => write!(f, "{error}"),
        }
    }
}

/// The directory of the database in the data directory, as the binary opens it.
pub(crate) const DATABASE_DIR: &str = "db";

/// True when the database of the data directory `data` exists and has a row in a table of [`KEYED_TABLES`], or a sealed
/// value in a wrapped table of `packages` (ruling 5 of plan mail-1b). At a start the database is not open yet, so it is
/// read with a connection of its own, which writes nothing (`query_only`).
///
/// # Errors
///
/// `storage` when the database exists and cannot be read, or the layer of a wrapped table refuses its `select`.
fn database_has_keyed_rows(data: &Path, packages: &[PackageWrapped]) -> AuthResult<bool> {
    let file = ferrobase_data::database_file(&data.join(DATABASE_DIR));
    let failed = |error: &dyn fmt::Display| {
        AuthError::storage(format!("the database {} cannot be read to check for wrapped secrets: {error}", file.display()))
    };
    match std::fs::symlink_metadata(&file) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(failed(&error)),
    }
    // Read-write with no create: a read-only connection cannot read a WAL database whose shared-memory file is missing.
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = ferrobase_data::connection::open_with_flags(&file, flags).map_err(|error| failed(&error))?;
    conn.execute_batch("PRAGMA query_only = ON").map_err(|error| failed(&error))?;
    if has_keyed_rows(&conn).map_err(|error| failed(&error))? {
        return Ok(true);
    }
    has_package_rows(&conn, packages).map_err(|error| failed(&error.message))
}

/// The refusal of a start whose key file is gone while the database holds keyed rows: restore the file first;
/// `reset-secrets` only as the last resort.
fn missing_key_file(path: &Path) -> AuthError {
    AuthError::storage(format!(
        "the master key file {} is missing, and the database of this data directory holds secrets that only that key \
         opens; no new key was made. Restore {SECRET_KEY_FILE} from the backup of this data directory that holds this \
         database, or give its key in {SECRET_KEY_ENV}. Only as a last resort: `ferrobase auth reset-secrets` deletes the \
         TOTP and provider secrets, the app passwords, the stored configuration secrets, the signing keys and each session, and starts again \
         with a new key",
        path.display()
    ))
}

/// How the master key of a data directory fits a database file (1e-6 ruling 19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyFit {
    /// The database holds wrapped secrets and its check value is the check value of the key.
    Fits,
    /// The database holds no wrapped secret: each key fits.
    NoWrappedSecrets,
    /// The directory has no usable key (no variable, no file, or the marker of a key in the environment).
    NoKey,
    /// The database holds wrapped secrets, and its check value is the check value of another key.
    OtherKey,
}

/// Compares the master key of `data` (`FERROBASE_SECRET_KEY` of `env`, else `<data>/secret.key`) with
/// `_meta('auth_key_check')` of the database `file`. Makes no file, takes no lock, opens `file` with
/// `connection::open_unchanged`. A sealed value in a wrapped table of `packages` is a wrapped secret (ruling R8 of plan
/// mail-1b).
///
/// # Errors
///
/// `storage` when the key or the file cannot be read (the message holds no key byte).
pub fn key_fits(data: &Path, env: &EnvValues, file: &Path, packages: &[PackageWrapped]) -> AuthResult<KeyFit> {
    let Some(check) = key_check_of(data, env)? else { return Ok(KeyFit::NoKey) };
    let failed = |error: &dyn fmt::Display| AuthError::storage(format!("the database cannot be read to check the master key: {error}"));
    // `open_unchanged` makes no file. The data directory may sit behind a link, so the path is not no-follow.
    let conn = ferrobase_data::connection::open_unchanged(file, false).map_err(|error| failed(&error))?;
    let stored: Option<Vec<u8>> = conn
        .query_row("SELECT value FROM _meta WHERE key = ?1", [KEY_CHECK], |row| row.get(0))
        .optional()
        .map_err(|error| failed(&error))?;
    // A sealed value of a package is a wrapped secret too (ruling R8 of plan mail-1b).
    if !has_keyed_rows(&conn).map_err(|error| failed(&error))?
        && !has_package_rows(&conn, packages).map_err(|error| failed(&error.message))?
    {
        return Ok(KeyFit::NoWrappedSecrets);
    }
    Ok(match stored {
        Some(stored) if bool::from(stored.ct_eq(&check)) => KeyFit::Fits,
        _ => KeyFit::OtherKey,
    })
}

/// The master key of `FERROBASE_SECRET_KEY` of `env`, or `None` when the variable is not set.
///
/// # Errors
///
/// `storage`, with a message that names the variable and holds no key byte, for a value that is not base64url of 32 bytes.
fn key_of_env(env: &EnvValues) -> AuthResult<Option<(MasterKey, KeySource)>> {
    let Some((value, source)) = env.get(SECRET_KEY_ENV) else { return Ok(None) };
    let (place, key_source) = match source {
        EnvSource::Process => ("the process environment", KeySource::Env),
        EnvSource::Supervisor => ("the env file of the supervisor", KeySource::Env),
        EnvSource::File => ("the .env file", KeySource::EnvFile),
    };
    let decoded =
        Zeroizing::new(BASE64URL_NOPAD.decode(value.as_bytes()).map_err(|_| {
            AuthError::storage(format!("{SECRET_KEY_ENV} of {place} is not base64url with no padding; it must be 32 bytes"))
        })?);
    let bytes: Zeroizing<[u8; 32]> = Zeroizing::new(
        decoded
            .as_slice()
            .try_into()
            .map_err(|_| AuthError::storage(format!("{SECRET_KEY_ENV} of {place} holds {} bytes; it must hold 32", decoded.len())))?,
    );
    Ok(Some((MasterKey::from_bytes(&bytes)?, key_source)))
}

/// The check value of the key of `data`: the environment first, then the key file. `None` for no key, and for a file that
/// holds the marker of a key in the environment. It makes and changes no file.
fn key_check_of(data: &Path, env: &EnvValues) -> AuthResult<Option<[u8; 32]>> {
    if let Some(found) = key_of_env(env)? {
        return Ok(Some(found.0.check));
    }
    let path = data.join(SECRET_KEY_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => match read_key_or_marker(&path)? {
            KeyFile::Key(key) => Ok(Some(MasterKey::from_bytes(&key)?.check)),
            KeyFile::EnvMarker => Ok(None),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(unreadable(&path, &error)),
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

/// Seals `plain` with the wrap key of (`package`, `label`) of `master`; the associated data is `associated("pkg", aad)`.
fn seal_package(master: &MasterKey, package: &str, label: &str, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, PackageKeyError> {
    let wrap = master.package_wrap(package, label)?;
    wrap.seal(PACKAGE_TABLE, aad, plain).map_err(|_| PackageKeyError::Storage)
}

/// Opens a value of [`seal_package`].
fn open_package(master: &MasterKey, package: &str, label: &str, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, PackageKeyError> {
    let wrap = master.package_wrap(package, label)?;
    wrap.open(PACKAGE_TABLE, aad, sealed).map_err(|_| PackageKeyError::OpenFailed)
}

/// The master key that one write transaction read on the writer and checked against the key check of its database (plan
/// mail-1b, ruling R10 of Task 3). A rotation changes the key on the writer, so a value that this key seals in that
/// transaction fits the key that commits with it. Use it only in the transaction that gave it.
#[derive(Clone)]
pub struct BoundKey(std::sync::Arc<MasterKey>);

impl BoundKey {
    /// Seals `plain` with the wrap key of (`package`, `label`) of the key of the transaction. The associated data is the
    /// table text `pkg` and `aad`, so a value opens only with the same package, label and `aad`.
    ///
    /// # Errors
    ///
    /// `InvalidLabel` for a label that is not allowed; `Storage` when the system gives no random bytes.
    pub fn package_seal(&self, package: &str, label: &str, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, PackageKeyError> {
        seal_package(&self.0, package, label, aad, plain)
    }

    /// Opens a value as [`Auth::package_open`](crate::service::Auth::package_open) does, with the key of the transaction:
    /// a value that a replaced key sealed does not open.
    ///
    /// # Errors
    ///
    /// `InvalidLabel` for a label that is not allowed; `OpenFailed` when the value does not open with this key.
    pub fn package_open(&self, package: &str, label: &str, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, PackageKeyError> {
        open_package(&self.0, package, label, aad, sealed)
    }
}

impl crate::service::Auth {
    /// Seals `plain` with the wrap key of (`package`, `label`). The associated data is the table text `pkg` and `aad`, so
    /// a value opens only with the same package, label and `aad`. The key is the key of now: a value to store is sealed
    /// with [`Auth::bound_key`](crate::service::Auth::bound_key) in its write transaction. A seal outside a write
    /// transaction is for tests only (ruling R14 of mail-1b), so this function is only in a build with the feature
    /// `test-support`.
    ///
    /// # Errors
    ///
    /// `InvalidLabel` for a label that is not allowed; `Storage` when the system gives no random bytes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn package_seal(&self, package: &str, label: &str, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, PackageKeyError> {
        seal_package(&self.master(), package, label, aad, plain)
    }

    /// Opens a value that the wrap key of (`package`, `label`) sealed with the associated data of `aad`.
    ///
    /// # Errors
    ///
    /// `InvalidLabel` for a label that is not allowed; `OpenFailed` when the value was changed, is shorter than a nonce
    /// and a tag, or was sealed for another package, label or `aad`.
    pub fn package_open(&self, package: &str, label: &str, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, PackageKeyError> {
        open_package(&self.master(), package, label, aad, sealed)
    }

    /// The master key of a keyed write, read in its write transaction `tx` on the writer, as the core keyed writes do:
    /// the key check of the database (`_meta`) is written when it is missing and compared when it is there, so a key
    /// that a rotation swapped in and did not commit is refused.
    ///
    /// # Errors
    ///
    /// `OtherKey` when the key does not fit the key check (nothing is written); `Storage` for a database error.
    pub fn bound_key(&self, tx: &rusqlite::Connection) -> Result<BoundKey, PackageKeyError> {
        let master = self.master();
        master.binding().write(tx).map_err(|error| match error {
            BindError::OtherKey => PackageKeyError::OtherKey,
            BindError::Database(_) => PackageKeyError::Storage,
        })?;
        Ok(BoundKey(master))
    }

    /// The keyed hash of `bytes` with the hash key of (`package`, `label`).
    ///
    /// # Errors
    ///
    /// `InvalidLabel` for a label that is not allowed; `Storage` when the hash key cannot be made.
    pub fn package_mac(&self, package: &str, label: &str, bytes: &[u8]) -> Result<[u8; 32], PackageKeyError> {
        Ok(self.master().package_mac(package, label)?.mac(&[bytes]))
    }
}

#[cfg(test)]
mod tests {
    use chacha20poly1305::{
        KeyInit as _, XChaCha20Poly1305,
        aead::{Aead, Payload},
    };
    use hkdf::Hkdf;
    use hmac::{Hmac, Mac as _};
    use sha2::Sha256;

    use super::{MacLabel, MasterKey, WrapLabel};

    /// A child that holds a copy of the descriptor of the lock does not keep the directory after the drop. A child that
    /// another thread spawns holds such a copy until its exec; here the copy stays until the kill.
    #[test]
    fn a_child_with_a_copy_does_not_keep_the_directory() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
        let data = dir.path().join("data");
        let held = super::hold_directory(&data).expect("the lock").expect("no other holder");
        let child = ferrobase_testlog::ChildWithCopy::start(&held);
        drop(held);
        let again = super::hold_directory(&data).expect("the lock").is_some();
        drop(child);
        assert!(again, "the copy of the descriptor in the child kept the lock after the drop");
    }

    /// K4: the two route labels (3b, ruling 23) are in the label table, follow the naming of the other MAC labels, and give
    /// a key that no other label gives, from one master key.
    #[test]
    fn the_two_labels_are_in_the_label_table_and_differ_from_each_other_label() {
        assert!(MacLabel::ALL.contains(&MacLabel::RouteToken) && MacLabel::ALL.contains(&MacLabel::RouteCode));
        assert_eq!(MacLabel::RouteToken.text(), "ferrobase/1/mac/route-token");
        assert_eq!(MacLabel::RouteCode.text(), "ferrobase/1/mac/route-code");
        // The two labels of HTTP Basic (plan dav-1a, rulings 4 and 9).
        assert_eq!(MacLabel::ALL.len(), 8);
        assert_eq!(MacLabel::AppPassword.text(), "ferrobase/1/mac/app-password");
        assert_eq!(MacLabel::BasicCache.text(), "ferrobase/1/mac/basic-cache");
        for (index, label) in MacLabel::ALL.iter().enumerate() {
            assert_eq!(label.index(), index, "{label:?}: the index is the place in the table");
        }
        let master = MasterKey::from_bytes(&[9; 32]).expect("a master key");
        let macs: Vec<([u8; 32], &str)> = MacLabel::ALL.iter().map(|label| (master.mac_key(*label).mac(&[b"x"]), label.text())).collect();
        for (index, (mac, text)) in macs.iter().enumerate() {
            for (other_mac, other_text) in &macs[index + 1..] {
                assert_ne!(text, other_text, "two labels have one text");
                assert_ne!(mac, other_mac, "{text} and {other_text} give one sub-key");
            }
        }
    }

    const MASTER: [u8; 32] = [7; 32];

    /// The sub-key of `label` as the spec derives it: HKDF-SHA-256 with no salt, straight from the master key.
    fn spec_key(label: &str) -> [u8; 32] {
        let mut okm = [0_u8; 32];
        Hkdf::<Sha256>::new(None, &MASTER).expand(label.as_bytes(), &mut okm).expect("32 bytes");
        okm
    }

    /// The hash of `bytes` as `MacKey::mac` frames it: the length (8 bytes, big endian), then the bytes.
    fn spec_mac(key: &[u8; 32], bytes: &[u8]) -> [u8; 32] {
        let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).expect("a key");
        mac.update(&u64::try_from(bytes.len()).expect("a length").to_be_bytes());
        mac.update(bytes);
        mac.finalize().into_bytes().into()
    }

    /// K5 and B1: the PRK route gives the spec derivation for a package key, and each existing sub-key is as it was
    /// before the change (derived straight from the master key).
    #[test]
    fn the_prk_gives_the_spec_derivation() {
        let master = MasterKey::from_bytes(&MASTER).expect("a master key");
        let expected = spec_mac(&spec_key("ferrobase/1/mac/pkg/mail/profile"), b"x");
        // No failure message of these checks holds a key, a MAC or a plain value.
        assert!(master.package_mac("mail", "profile").expect("a key").mac(&[b"x"]) == expected, "the package MAC");
        // The wrap key of the spec label seals a value that the package wrap key opens.
        let aead = XChaCha20Poly1305::new_from_slice(&spec_key("ferrobase/1/wrap/pkg/mail/profile")).expect("a key");
        let nonce = [3_u8; 24];
        let aad = super::associated("pkg", b"row-1");
        let mut sealed = nonce.to_vec();
        sealed.extend(aead.encrypt((&nonce).into(), Payload { msg: b"secret", aad: &aad }).expect("sealed"));
        let wrap = master.package_wrap("mail", "profile").expect("a key");
        assert!(wrap.open("pkg", b"row-1", &sealed).expect("opens").as_slice() == b"secret", "the package wrap key");
        // B1: the PRK route and the master route agree for each existing label.
        let (_, from_prk) = Hkdf::<Sha256>::extract(None, &MASTER);
        for label in MacLabel::ALL {
            let mut okm = [0_u8; 32];
            from_prk.expand(label.text().as_bytes(), &mut okm).expect("32 bytes");
            assert!(okm == spec_key(label.text()), "{label:?}: the PRK route");
            assert!(master.mac_key(label).mac(&[b"x"]) == spec_mac(&spec_key(label.text()), b"x"), "{label:?}: the MAC key");
        }
        for label in WrapLabel::ALL {
            let aead = XChaCha20Poly1305::new_from_slice(&spec_key(label.text())).expect("a key");
            let aad = super::associated("t", b"r");
            let mut sealed = nonce.to_vec();
            sealed.extend(aead.encrypt((&nonce).into(), Payload { msg: b"v", aad: &aad }).expect("sealed"));
            assert!(master.wrap_key(label).open("t", b"r", &sealed).expect("opens").as_slice() == b"v", "{label:?}: the wrap key");
        }
    }

    /// K6: the debug text of the master key shows no key.
    #[test]
    fn debug_shows_no_key() {
        let master = MasterKey::from_bytes(&MASTER).expect("a master key");
        assert_eq!(format!("{master:?}"), "MasterKey(..)");
        let wrap = master.package_wrap("mail", "profile").expect("a key");
        assert_eq!(format!("{wrap:?}"), "WrapKey(ferrobase/1/wrap/pkg/mail/profile)");
    }
}
