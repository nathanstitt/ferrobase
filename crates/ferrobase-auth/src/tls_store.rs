//! The sealed TLS tables of part 1e-8: `_tls_certs` (the chain in clear, the private key sealed) and `_acme_accounts`
//! (the credentials of an ACME account, sealed). Each sealed value is bound to its table and its row key (the name of
//! the certificate, the directory URL of the account), so it cannot move to another row, and is sealed with the
//! sub-key of [`WrapLabel::Tls`]. The read and write paths are those of `_secrets` (`config_secrets.rs`): a read with
//! a retry when the master key changed under it, and a write that seals on the writer. No log line, error or `Debug`
//! text holds a key, a chain or a credential.
//!
//! `_tls_names` (mail-1a ruling 17) keeps the names that packages asked for at run time. It holds no secret, so it is
//! not sealed and the master key does not bind it.
use std::{fmt, sync::Arc};

use ferrobase_data::WriteError;
use rusqlite::{OptionalExtension as _, params};
use zeroize::{Zeroize as _, Zeroizing};

use crate::{Auth, AuthError, AuthResult, secrets::WrapLabel};

const CERTS: &str = "_tls_certs";
const ACCOUNTS: &str = "_acme_accounts";

/// The most bytes of the PKCS #8 DER of a private key.
const MAX_KEY_BYTES: usize = 16 * 1024;
/// The most bytes of the credentials of an ACME account.
const MAX_CREDENTIALS_BYTES: usize = 64 * 1024;

/// One stored certificate. `Debug` prints the name, the length of the chain and `not_after`, never the key.
pub struct StoredCert {
    /// The domain name: the key of the row.
    pub name: String,
    /// The ACME directory URL that issued the certificate.
    pub directory: String,
    /// The chain, PEM text, leaf first.
    pub chain_pem: String,
    /// The PKCS #8 DER of the private key, opened.
    pub key_der: Zeroizing<Vec<u8>>,
    /// The end of the validity of the leaf, in milliseconds.
    pub not_after_ms: i64,
    /// When the row was written, in milliseconds.
    pub updated_at_ms: i64,
}

impl fmt::Debug for StoredCert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCert")
            .field("name", &self.name)
            .field("chain_len", &self.chain_pem.len())
            .field("not_after_ms", &self.not_after_ms)
            .finish_non_exhaustive()
    }
}

/// A row of `_tls_certs` as it is stored.
struct CertRow {
    name: String,
    directory: String,
    chain: String,
    sealed: Vec<u8>,
    not_after: i64,
    updated_at: i64,
}

fn read_rows(auth: &Auth) -> AuthResult<Vec<CertRow>> {
    auth.db
        .auth_read(|conn| {
            conn.prepare("SELECT name, directory, chain, key, not_after, updated_at FROM _tls_certs ORDER BY name")?
                .query_map([], |row| {
                    Ok(CertRow {
                        name: row.get(0)?,
                        directory: row.get(1)?,
                        chain: row.get(2)?,
                        sealed: row.get(3)?,
                        not_after: row.get(4)?,
                        updated_at: row.get(5)?,
                    })
                })?
                .collect()
        })
        .map_err(|error| AuthError::storage(format!("the stored certificates cannot be read: {error}")))
}

/// Opens each row with `master`: the certificates that open, and the names of the rows that do not.
fn open_rows(auth: &Auth, master: &crate::secrets::MasterKey) -> AuthResult<(Vec<StoredCert>, Vec<String>)> {
    let (mut found, mut bad) = (Vec::new(), Vec::new());
    for row in read_rows(auth)? {
        match master.wrap_key(WrapLabel::Tls).open(CERTS, row.name.as_bytes(), &row.sealed) {
            Ok(key_der) => found.push(StoredCert {
                name: row.name,
                directory: row.directory,
                chain_pem: row.chain,
                key_der,
                not_after_ms: row.not_after,
                updated_at_ms: row.updated_at,
            }),
            Err(_) => bad.push(row.name),
        }
    }
    Ok((found, bad))
}

/// Each stored certificate, opened with the master key. A row that does not open is left out and named in the second
/// list (its name only), so the service orders that name again.
///
/// # Errors
///
/// `storage` when the table cannot be read.
pub fn load_certs(auth: &Auth) -> AuthResult<(Vec<StoredCert>, Vec<String>)> {
    let master = auth.master();
    let mut opened = open_rows(auth, &master)?;
    // A master key rotation that commits between the read of the key and the read of the rows makes a row fail to open;
    // the key has then changed, and one more try uses the new one.
    if !opened.1.is_empty() {
        let current = auth.master();
        if !Arc::ptr_eq(&current, &master) {
            opened = open_rows(auth, &current)?;
        }
    }
    for _ in &opened.1 {
        tracing::warn!(code = "storage", "tls_row_does_not_open");
    }
    Ok(opened)
}

/// Stores (insert or replace) one certificate: sealed on the writer, with the key binding, in one write.
///
/// # Errors
///
/// `invalid_request` for an empty name, directory or chain, or a key of more than 16 KiB; `storage`.
pub fn save_cert(auth: &Auth, name: &str, directory: &str, chain_pem: &str, key_der: &[u8], not_after_ms: i64) -> AuthResult<()> {
    if name.is_empty() || directory.is_empty() || chain_pem.is_empty() || key_der.is_empty() || key_der.len() > MAX_KEY_BYTES {
        return Err(AuthError::new(
            "invalid_request",
            400,
            format!("a certificate has a name and a chain, and a key of 1 to {MAX_KEY_BYTES} bytes"),
        ));
    }
    let service = auth.arc()?;
    let (name_owned, directory, chain, key, now) =
        (name.to_string(), directory.to_string(), chain_pem.to_string(), Zeroizing::new(key_der.to_vec()), auth.timer.now_ms());
    auth.db
        .system_write(Vec::new(), move |tx| {
            // Sealed on the writer with the key of this moment: a rotation cannot commit between the seal and the write.
            let master = service.master();
            let sealed = master
                .wrap_key(WrapLabel::Tls)
                .seal(CERTS, name_owned.as_bytes(), &key)
                .map_err(|error| WriteError::Storage(error.message))?;
            master.binding().write(tx).map_err(|error| WriteError::Storage(error.to_string()))?;
            tx.execute(
                "INSERT INTO _tls_certs (name, directory, chain, key, not_after, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT (name) DO UPDATE SET directory = excluded.directory, chain = excluded.chain, key = excluded.key, \
                 not_after = excluded.not_after, updated_at = excluded.updated_at",
                params![name_owned, directory, chain, sealed, not_after_ms, now],
            )?;
            Ok(())
        })
        .map_err(|error| AuthError::storage(format!("the certificate cannot be stored: {error}")))?;
    tracing::info!(name, "tls_certificate_stored");
    Ok(())
}

/// Deletes the certificate of `name` (no error when there is none): the release of a name that a package asked for.
///
/// # Errors
///
/// `storage`.
pub fn delete_cert(auth: &Auth, name: &str) -> AuthResult<()> {
    let name = name.to_string();
    auth.db
        .system_write(Vec::new(), move |tx| {
            tx.execute("DELETE FROM _tls_certs WHERE name = ?1", params![name])?;
            Ok(())
        })
        .map_err(|error| AuthError::storage(format!("the certificate cannot be deleted: {error}")))?;
    Ok(())
}

/// The sealed credentials of the account of `directory`, if the row exists.
fn read_account(auth: &Auth, directory: &str) -> AuthResult<Option<Vec<u8>>> {
    let directory = directory.to_string();
    auth.db
        .auth_read(move |conn| {
            conn.query_row("SELECT credentials FROM _acme_accounts WHERE directory = ?1", [directory], |row| row.get(0)).optional()
        })
        .map_err(|error| AuthError::storage(format!("the stored ACME account cannot be read: {error}")))
}

fn does_not_open() -> AuthError {
    AuthError::storage("the stored ACME account does not open with the master key")
}

/// The stored credentials (the JSON text) of the account of `directory`, opened; `None` when there is no row.
///
/// # Errors
///
/// `storage` when the row cannot be read or does not open.
pub fn load_account(auth: &Auth, directory: &str) -> AuthResult<Option<Zeroizing<String>>> {
    // One more try when the master key changed between the read of the key and of the row (see `load_certs`).
    for _ in 0..2 {
        let master = auth.master();
        let Some(sealed) = read_account(auth, directory)? else { return Ok(None) };
        match master.wrap_key(WrapLabel::Tls).open(ACCOUNTS, directory.as_bytes(), &sealed) {
            Ok(mut plain) => {
                let bytes = std::mem::take(&mut *plain);
                return match String::from_utf8(bytes) {
                    Ok(text) => Ok(Some(Zeroizing::new(text))),
                    Err(error) => {
                        error.into_bytes().zeroize();
                        Err(does_not_open())
                    }
                };
            }
            Err(_) if !Arc::ptr_eq(&auth.master(), &master) => {}
            Err(_) => break,
        }
    }
    Err(does_not_open())
}

/// Stores the credentials of the account of `directory` (insert or replace), sealed, with the key binding.
///
/// # Errors
///
/// `invalid_request` for an empty directory or credentials of more than 64 KiB; `storage`.
pub fn save_account(auth: &Auth, directory: &str, credentials: &str) -> AuthResult<()> {
    if directory.is_empty() || credentials.is_empty() || credentials.len() > MAX_CREDENTIALS_BYTES {
        return Err(AuthError::new(
            "invalid_request",
            400,
            format!("an ACME account has a directory and credentials of 1 to {MAX_CREDENTIALS_BYTES} bytes"),
        ));
    }
    let service = auth.arc()?;
    let (directory, credentials, now) = (directory.to_string(), Zeroizing::new(credentials.to_string()), auth.timer.now_ms());
    auth.db
        .system_write(Vec::new(), move |tx| {
            let master = service.master();
            let sealed = master
                .wrap_key(WrapLabel::Tls)
                .seal(ACCOUNTS, directory.as_bytes(), credentials.as_bytes())
                .map_err(|error| WriteError::Storage(error.message))?;
            master.binding().write(tx).map_err(|error| WriteError::Storage(error.to_string()))?;
            tx.execute(
                "INSERT INTO _acme_accounts (directory, credentials, updated_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (directory) DO UPDATE SET credentials = excluded.credentials, updated_at = excluded.updated_at",
                params![directory, sealed, now],
            )?;
            Ok(())
        })
        .map_err(|error| AuthError::storage(format!("the ACME account cannot be stored: {error}")))?;
    tracing::info!("acme_account_stored");
    Ok(())
}

/// One row of `_tls_names`: a name that a package asked for at run time (no secret, so not sealed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredName {
    /// The name: the key of the row.
    pub name: String,
    /// The package that asked for it.
    pub package: String,
    /// When it was asked for, in milliseconds.
    pub added_at_ms: i64,
}

/// Each row of `_tls_names`, in the order that the names were asked for.
///
/// # Errors
///
/// `storage` when the table cannot be read.
pub fn load_names(auth: &Auth) -> AuthResult<Vec<StoredName>> {
    auth.db
        .auth_read(|conn| {
            conn.prepare("SELECT name, package, added_at FROM _tls_names ORDER BY added_at, name")?
                .query_map([], |row| Ok(StoredName { name: row.get(0)?, package: row.get(1)?, added_at_ms: row.get(2)? }))?
                .collect()
        })
        .map_err(|error| AuthError::storage(format!("the TLS names cannot be read: {error}")))
}

/// The row of `name` in `_tls_names`, if there is one.
///
/// # Errors
///
/// `storage` when the table cannot be read.
pub fn load_name(auth: &Auth, name: &str) -> AuthResult<Option<StoredName>> {
    let name = name.to_string();
    auth.db
        .auth_read(move |conn| {
            conn.query_row("SELECT name, package, added_at FROM _tls_names WHERE name = ?1", [name], |row| {
                Ok(StoredName { name: row.get(0)?, package: row.get(1)?, added_at_ms: row.get(2)? })
            })
            .optional()
        })
        .map_err(|error| AuthError::storage(format!("the TLS name cannot be read: {error}")))
}

/// Stores one name. A name that is stored already is an error: the service adds a new name only.
///
/// # Errors
///
/// `invalid_request` for an empty name or package; `storage`.
pub fn save_name(auth: &Auth, name: &str, package: &str, added_at_ms: i64) -> AuthResult<()> {
    if name.is_empty() || package.is_empty() {
        return Err(AuthError::new("invalid_request", 400, "a TLS name has a name and a package"));
    }
    let (name, package) = (name.to_string(), package.to_string());
    auth.db
        .system_write(Vec::new(), move |tx| {
            tx.execute("INSERT INTO _tls_names (name, package, added_at) VALUES (?1, ?2, ?3)", params![name, package, added_at_ms])?;
            Ok(())
        })
        .map_err(|error| AuthError::storage(format!("the TLS name cannot be stored: {error}")))?;
    Ok(())
}

/// Deletes the row of `name` (no error when there is none).
///
/// # Errors
///
/// `storage`.
pub fn delete_name(auth: &Auth, name: &str) -> AuthResult<()> {
    let name = name.to_string();
    auth.db
        .system_write(Vec::new(), move |tx| {
            tx.execute("DELETE FROM _tls_names WHERE name = ?1", params![name])?;
            Ok(())
        })
        .map_err(|error| AuthError::storage(format!("the TLS name cannot be deleted: {error}")))?;
    Ok(())
}
