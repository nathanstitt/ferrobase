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
}

/// The store in memory: it ships with the feature `test-support` only.
#[cfg(feature = "test-support")]
mod memory {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, PoisonError};

    use zeroize::Zeroizing;

    use super::{CertRow, CertStore};
    use crate::TlsError;

    #[derive(Default)]
    struct Rows {
        certificates: BTreeMap<String, CertRow>,
        accounts: BTreeMap<String, Zeroizing<String>>,
    }

    /// A store in memory (tests and `test-support`).
    #[derive(Default)]
    pub struct MemoryStore {
        rows: Mutex<Rows>,
        saves: AtomicUsize,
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
    }
}
