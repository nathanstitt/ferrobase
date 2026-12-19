//! Where the TLS service keeps its state: the trait that the binary implements over the sealed tables, and a store in
//! memory for tests.
#[cfg(feature = "test-support")]
pub use memory::MemoryStore;
use zeroize::Zeroizing;

use crate::TlsError;

/// One stored certificate, as the service sees it. `Debug` hides the key.
#[derive(Clone)]
pub struct CertRow {
    /// The domain (the row name).
    pub name: String,
    /// The ACME directory URL that issued the certificate: a change of `tls.acme.directory` orders a new one.
    pub directory: String,
    /// The chain in PEM, leaf first (public).
    pub chain_pem: String,
    /// The private key, DER of PKCS #8. Erased on drop.
    pub key_der: Zeroizing<Vec<u8>>,
    /// The end of the validity of the leaf, in milliseconds.
    pub not_after_ms: i64,
}

impl std::fmt::Debug for CertRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertRow").field("name", &self.name).field("not_after_ms", &self.not_after_ms).finish_non_exhaustive()
    }
}

/// One name that a package asked for at run time (a row of `_tls_names`, ruling 17). No secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameRow {
    /// The name, normalised (ASCII lower case, no trailing `.`): the key of the row.
    pub name: String,
    /// The package that asked for the name: only it can release the name.
    pub package: String,
    /// When the name was asked for, in milliseconds of the clock of the service.
    pub added_at_ms: i64,
}

/// Where the service keeps its state (the binary: the sealed tables of auth). Each method blocks: the service calls it
/// in `spawn_blocking`.
pub trait CertStore: Send + Sync + 'static {
    /// Each stored row that opens, and the names of the rows that do not open.
    ///
    /// # Errors
    /// `Store` when the store cannot be read.
    fn load(&self) -> Result<(Vec<CertRow>, Vec<String>), TlsError>;

    /// Stores one row (insert or replace).
    ///
    /// # Errors
    /// `Store` when the row cannot be written.
    fn save(&self, row: &CertRow) -> Result<(), TlsError>;

    /// The credentials JSON of the account of `directory`.
    ///
    /// # Errors
    /// `Store` when the store cannot be read or the row does not open.
    fn account(&self, directory: &str) -> Result<Option<Zeroizing<String>>, TlsError>;

    /// Stores the credentials JSON of the account of `directory`.
    ///
    /// # Errors
    /// `Store` when the row cannot be written.
    fn save_account(&self, directory: &str, credentials: &str) -> Result<(), TlsError>;

    /// Each name that a package asked for (the rows of `_tls_names`).
    ///
    /// # Errors
    /// `Store` when the store cannot be read.
    fn names(&self) -> Result<Vec<NameRow>, TlsError>;

    /// The row of `name` in `_tls_names`, if there is one.
    ///
    /// # Errors
    /// `Store` when the store cannot be read.
    fn name_row(&self, name: &str) -> Result<Option<NameRow>, TlsError>;

    /// Stores one name. The service adds a name that it does not have yet only.
    ///
    /// # Errors
    /// `Store` when the row cannot be written, also when a row of the name exists.
    fn add_name(&self, row: &NameRow) -> Result<(), TlsError>;

    /// Removes the row of `name` (no error when there is none).
    ///
    /// # Errors
    /// `Store` when the row cannot be removed.
    fn remove_name(&self, name: &str) -> Result<(), TlsError>;

    /// Removes the stored certificate of `name` (no error when there is none): the release of a name.
    ///
    /// # Errors
    /// `Store` when the row cannot be removed.
    fn remove_cert(&self, name: &str) -> Result<(), TlsError>;
}

/// The store in memory: it ships with the feature `test-support` only.
#[cfg(feature = "test-support")]
mod memory {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, PoisonError};

    use zeroize::Zeroizing;

    use super::{CertRow, CertStore, NameRow};
    use crate::TlsError;

    #[derive(Default)]
    struct Rows {
        certificates: BTreeMap<String, CertRow>,
        accounts: BTreeMap<String, Zeroizing<String>>,
        names: BTreeMap<String, NameRow>,
    }

    /// A store in memory (tests and `test-support`).
    #[derive(Default)]
    pub struct MemoryStore {
        rows: Mutex<Rows>,
        saves: AtomicUsize,
        name_writes: AtomicUsize,
    }

    impl MemoryStore {
        fn rows(&self) -> std::sync::MutexGuard<'_, Rows> {
            self.rows.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// The number of `save` calls (a test waits on the store through the service's watch, never by a poll of this).
        #[must_use]
        pub fn saves(&self) -> usize {
            self.saves.load(Ordering::SeqCst)
        }

        /// The number of stored accounts.
        #[must_use]
        pub fn accounts(&self) -> usize {
            self.rows().accounts.len()
        }

        /// The number of `add_name` calls, a refused one included.
        #[must_use]
        pub fn name_writes(&self) -> usize {
            self.name_writes.load(Ordering::SeqCst)
        }
    }

    impl CertStore for MemoryStore {
        fn load(&self) -> Result<(Vec<CertRow>, Vec<String>), TlsError> {
            Ok((self.rows().certificates.values().cloned().collect(), Vec::new()))
        }

        fn save(&self, row: &CertRow) -> Result<(), TlsError> {
            self.rows().certificates.insert(row.name.clone(), row.clone());
            self.saves.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn account(&self, directory: &str) -> Result<Option<Zeroizing<String>>, TlsError> {
            Ok(self.rows().accounts.get(directory).cloned())
        }

        fn save_account(&self, directory: &str, credentials: &str) -> Result<(), TlsError> {
            self.rows().accounts.insert(directory.to_owned(), Zeroizing::new(credentials.to_owned()));
            Ok(())
        }

        fn names(&self) -> Result<Vec<NameRow>, TlsError> {
            Ok(self.rows().names.values().cloned().collect())
        }

        fn name_row(&self, name: &str) -> Result<Option<NameRow>, TlsError> {
            Ok(self.rows().names.get(name).cloned())
        }

        fn add_name(&self, row: &NameRow) -> Result<(), TlsError> {
            self.name_writes.fetch_add(1, Ordering::SeqCst);
            // As the primary key of `_tls_names`: a second row of a name is refused.
            let mut rows = self.rows();
            if rows.names.contains_key(&row.name) {
                return Err(TlsError::Store);
            }
            rows.names.insert(row.name.clone(), row.clone());
            Ok(())
        }

        fn remove_name(&self, name: &str) -> Result<(), TlsError> {
            self.rows().names.remove(name);
            Ok(())
        }

        fn remove_cert(&self, name: &str) -> Result<(), TlsError> {
            self.rows().certificates.remove(name);
            Ok(())
        }
    }
}
