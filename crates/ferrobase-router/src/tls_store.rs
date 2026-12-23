//! The store of the TLS service of the router (plan 9-3, ruling 6): the certificates, the ACME accounts and the names
//! that the router asked for, in the tables `certs`, `acme_accounts` and `tls_names` of the control database.
//!
//! The rows are in plain form: the control directory is 0700 of the router's uid and `router.sqlite` is 0600. The core
//! seals its own tables with the `secret.key` of an org, which the router does not have; a second key in the same
//! directory protects nothing more. So a copy of `router.sqlite` holds the TLS keys and the ACME account key.
//!
//! The TLS service calls each method of [`CertStore`] in `spawn_blocking`. Each method uses the blocking path of the
//! [`Store`] ([`Store::write_blocking`], [`Store::read_blocking`]): the write is a job of the one writer thread, whose
//! connection has `synchronous = FULL` (checklist 25), and the caller's blocking thread waits for its answer. A second
//! connection that writes would break the rule of one writer of the store. No key, no account and no SQL value goes to
//! a log line or an error text (checklist 36).
use rusqlite::{OptionalExtension as _, params};
use zeroize::Zeroizing;

use ferrobase_tls::{
    TlsError,
    store::{CertRow, CertStore, NameRow},
};

use crate::store::{Store, StoreError};

/// The certificate rows.
const CERTS: &str = "SELECT name, directory, chain_pem, key_der, not_after_ms FROM certs ORDER BY name";
/// Stores one certificate row: `?1` name, `?2` directory, `?3` chain, `?4` key, `?5` end.
const SAVE_CERT: &str = "INSERT INTO certs (name, directory, chain_pem, key_der, not_after_ms) VALUES (?1, ?2, ?3, ?4, ?5) \
     ON CONFLICT (name) DO UPDATE SET directory = excluded.directory, chain_pem = excluded.chain_pem, \
     key_der = excluded.key_der, not_after_ms = excluded.not_after_ms";
/// Removes the certificate of `?1`.
const REMOVE_CERT: &str = "DELETE FROM certs WHERE name = ?1";
/// The credentials of the account of the directory `?1`.
const ACCOUNT: &str = "SELECT directory, credentials FROM acme_accounts WHERE directory = ?1";
/// Stores the credentials `?2` of the account of the directory `?1`.
const SAVE_ACCOUNT: &str = "INSERT INTO acme_accounts (directory, credentials) VALUES (?1, ?2) \
     ON CONFLICT (directory) DO UPDATE SET credentials = excluded.credentials";
/// The names.
const NAMES: &str = "SELECT name, owner, added_at_ms FROM tls_names ORDER BY name";
/// The name `?1`.
const NAME: &str = "SELECT name, owner, added_at_ms FROM tls_names WHERE name = ?1";
/// Adds a name; a second row of the name fails on the primary key.
const ADD_NAME: &str = "INSERT INTO tls_names (name, owner, added_at_ms) VALUES (?1, ?2, ?3)";
/// Removes the name `?1`.
const REMOVE_NAME: &str = "DELETE FROM tls_names WHERE name = ?1";

/// One row of `acme_accounts`. `Debug` shows the directory and hides the credentials (they hold the account key).
pub struct AccountRow {
    /// The ACME directory URL.
    pub directory: String,
    /// The credentials JSON of the account, with its private key. Erased on drop.
    pub credentials: Zeroizing<String>,
}

impl std::fmt::Debug for AccountRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountRow").field("directory", &self.directory).finish_non_exhaustive()
    }
}

/// The [`CertStore`] of the router over its control [`Store`]. A clone shares the store.
#[derive(Clone)]
pub struct RouterCertStore {
    store: Store,
}

impl std::fmt::Debug for RouterCertStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouterCertStore").finish_non_exhaustive()
    }
}

impl RouterCertStore {
    /// The TLS store over `store`.
    #[must_use]
    pub fn new(store: Store) -> RouterCertStore {
        RouterCertStore { store }
    }

    /// The row of the account of `directory`. Blocks: call it on a blocking thread.
    ///
    /// # Errors
    /// `Store` when the store cannot be read.
    pub fn account_row(&self, directory: &str) -> Result<Option<AccountRow>, TlsError> {
        let directory = directory.to_owned();
        self.store
            .read_blocking(move |conn| {
                let row = conn
                    .query_row(ACCOUNT, params![directory], |row| {
                        Ok(AccountRow { directory: row.get(0)?, credentials: Zeroizing::new(row.get(1)?) })
                    })
                    .optional()?;
                Ok(row)
            })
            .map_err(failed)
    }

    /// One write of `statement` with `values`, on the writer thread.
    fn execute(&self, statement: &'static str, values: Vec<rusqlite::types::Value>) -> Result<(), TlsError> {
        self.store
            .write_blocking(move |conn| {
                conn.execute(statement, rusqlite::params_from_iter(values))?;
                Ok(())
            })
            .map_err(failed)
    }
}

/// The error of the service for a failure of the store. The line names the kind of the failure only: no value of a row.
fn failed(error: StoreError) -> TlsError {
    let kind = match &error {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(failure, _)) => format!("{:?}", failure.code),
        StoreError::Closed => "closed".to_owned(),
        _ => "other".to_owned(),
    };
    tracing::error!(event = "tls_store_failed", kind = kind.as_str(), "the TLS store of the router failed");
    TlsError::Store
}

/// A name row from the columns name, owner, added_at_ms.
fn name_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NameRow> {
    Ok(NameRow { name: row.get(0)?, package: row.get(1)?, added_at_ms: row.get(2)? })
}

impl CertStore for RouterCertStore {
    fn load(&self) -> Result<(Vec<CertRow>, Vec<String>), TlsError> {
        self.store
            .read_blocking(|conn| {
                let mut statement = conn.prepare(CERTS)?;
                let rows = statement
                    .query_map([], |row| {
                        Ok(CertRow {
                            name: row.get(0)?,
                            directory: row.get(1)?,
                            chain_pem: row.get(2)?,
                            key_der: Zeroizing::new(row.get(3)?),
                            not_after_ms: row.get(4)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                // The rows are not sealed: each row opens.
                Ok((rows, Vec::new()))
            })
            .map_err(failed)
    }

    fn save(&self, row: &CertRow) -> Result<(), TlsError> {
        let (name, directory, chain, not_after) = (row.name.clone(), row.directory.clone(), row.chain_pem.clone(), row.not_after_ms);
        // The key goes to the writer thread in a buffer that is erased on drop, and is bound by reference.
        let key = row.key_der.clone();
        self.store
            .write_blocking(move |conn| {
                conn.execute(SAVE_CERT, params![name, directory, chain, key.as_slice(), not_after])?;
                Ok(())
            })
            .map_err(failed)
    }

    fn account(&self, directory: &str) -> Result<Option<Zeroizing<String>>, TlsError> {
        Ok(self.account_row(directory)?.map(|row| row.credentials))
    }

    fn save_account(&self, directory: &str, credentials: &str) -> Result<(), TlsError> {
        let directory = directory.to_owned();
        // The credentials hold the account key: a buffer that is erased on drop, bound by reference.
        let credentials = Zeroizing::new(credentials.to_owned());
        self.store
            .write_blocking(move |conn| {
                conn.execute(SAVE_ACCOUNT, params![directory, credentials.as_str()])?;
                Ok(())
            })
            .map_err(failed)
    }

    fn names(&self) -> Result<Vec<NameRow>, TlsError> {
        self.store
            .read_blocking(|conn| {
                let mut statement = conn.prepare(NAMES)?;
                let rows = statement.query_map([], name_row)?.collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .map_err(failed)
    }

    fn name_row(&self, name: &str) -> Result<Option<NameRow>, TlsError> {
        let name = name.to_owned();
        self.store.read_blocking(move |conn| Ok(conn.query_row(NAME, params![name], name_row).optional()?)).map_err(failed)
    }

    fn add_name(&self, row: &NameRow) -> Result<(), TlsError> {
        self.execute(ADD_NAME, vec![row.name.clone().into(), row.package.clone().into(), row.added_at_ms.into()])
    }

    fn remove_name(&self, name: &str) -> Result<(), TlsError> {
        self.execute(REMOVE_NAME, vec![name.to_owned().into()])
    }

    fn remove_cert(&self, name: &str) -> Result<(), TlsError> {
        self.execute(REMOVE_CERT, vec![name.to_owned().into()])
    }
}
