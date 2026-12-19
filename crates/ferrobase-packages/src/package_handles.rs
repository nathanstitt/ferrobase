//! The key handles of a Rust package (plan mail-1b, ruling 6): [`PackageSeal`] seals and opens values with the package's
//! own sub-keys of the master key, and [`PackageMac`] makes and checks keyed hashes. The package name comes from the
//! context, never from the package's input, so a package cannot use the label of another package.

use std::sync::Arc;

use ferrobase_auth::secrets::{BoundKey, PackageKeyError};
use ferrobase_auth::service::Auth;
use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::{PackageName, WriteError};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

/// The length of a MAC of [`PackageMac::sign`].
const MAC_BYTES: usize = 32;

/// The seal handle of one package: XChaCha20-Poly1305 with the sub-key `ferrobase/1/wrap/pkg/<package>/<label>`. The
/// associated data is `aad` (bound to the table text `pkg`), so a value opens only with the same package, label and `aad`.
#[derive(Clone)]
pub struct PackageSeal {
    package: PackageName,
    auth: Arc<Auth>,
}

impl PackageSeal {
    /// The seal handle of `package`.
    #[must_use]
    pub fn new(package: PackageName, auth: Arc<Auth>) -> PackageSeal {
        PackageSeal { package, auth }
    }

    /// Seals `bytes` with the key of now.
    ///
    /// **A value to store is not sealed here.** A master key rotation seals each stored value again, in its write
    /// transaction. A value that this call seals just before a rotation and that a write stores after the rotation commits
    /// carries the old key: it never opens again, and each later rotation stops on it. To store a sealed value, seal it
    /// in the write with [`PackageSeal::write`] and [`SealIn::seal`]. A value that was sealed before its write (for
    /// example a value that a client sent back) is opened with [`SealIn::open`] in the write before it is stored: a value
    /// of a replaced key then fails, and nothing stale is stored.
    ///
    /// # Errors
    /// `InvalidLabel` for a label that is not `^[a-z][a-z0-9-]{0,31}$`; `Storage` when the system gives no random bytes.
    pub fn seal(&self, label: &str, aad: &[u8], bytes: &[u8]) -> Result<Vec<u8>, PackageKeyError> {
        self.auth.package_seal(self.package.as_str(), label, aad, bytes)
    }

    /// Opens a value of [`PackageSeal::seal`] or [`SealIn::seal`] with the key of now.
    ///
    /// # Errors
    /// `InvalidLabel` for a label that is not allowed; `OpenFailed` when the value was changed or is of another package,
    /// label, `aad` or key.
    pub fn open(&self, label: &str, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, PackageKeyError> {
        self.auth.package_open(self.package.as_str(), label, aad, sealed)
    }

    /// A write of `db` (the database of this package) whose `work` seals with the key of its own transaction: the key is
    /// read on the writer, in the transaction, and checked against the key check of the database before `work` runs. A
    /// rotation changes the key on the writer, so a value that `work` seals and stores fits the key that commits with it.
    ///
    /// # Errors
    /// `WriteError::Storage` when the key does not fit the database (`other_key`) or cannot be read, and the errors of
    /// `work` and of [`PackageDb::write`].
    pub fn write<T: Send + 'static>(
        &self,
        db: &PackageDb,
        work: impl FnOnce(&rusqlite::Transaction<'_>, &SealIn) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<T, WriteError> {
        let (auth, package) = (self.auth.clone(), self.package.clone());
        db.write_after_core(
            move |tx| {
                let key = auth.bound_key(tx).map_err(|error| WriteError::Storage(format!("the key of the seal: {error}")))?;
                Ok(SealIn { package, key })
            },
            move |tx, seal| work(tx, &seal),
        )
    }
}

/// The seals of one write transaction of [`PackageSeal::write`], with the key of that transaction.
pub struct SealIn {
    package: PackageName,
    key: BoundKey,
}

impl SealIn {
    /// Seals `bytes` with the key of the transaction, to store in it.
    ///
    /// # Errors
    /// As [`PackageSeal::seal`].
    pub fn seal(&self, label: &str, aad: &[u8], bytes: &[u8]) -> Result<Vec<u8>, PackageKeyError> {
        self.key.package_seal(self.package.as_str(), label, aad, bytes)
    }

    /// Opens `sealed` with the key of the transaction. A value that a replaced key sealed gives `OpenFailed`.
    ///
    /// # Errors
    /// As [`PackageSeal::open`].
    pub fn open(&self, label: &str, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, PackageKeyError> {
        self.key.package_open(self.package.as_str(), label, aad, sealed)
    }
}

/// The keyed hash handle of one package: HMAC-SHA-256 with the sub-key `ferrobase/1/mac/pkg/<package>/<label>`.
#[derive(Clone)]
pub struct PackageMac {
    package: PackageName,
    auth: Arc<Auth>,
}

impl PackageMac {
    /// The keyed hash handle of `package`.
    #[must_use]
    pub fn new(package: PackageName, auth: Arc<Auth>) -> PackageMac {
        PackageMac { package, auth }
    }

    /// The MAC of `bytes` under `label`. A master key rotation changes it: a stored MAC is not made again.
    ///
    /// # Errors
    /// `InvalidLabel` for a label that is not allowed.
    pub fn sign(&self, label: &str, bytes: &[u8]) -> Result<[u8; 32], PackageKeyError> {
        self.auth.package_mac(self.package.as_str(), label, bytes)
    }

    /// True when `mac` is the MAC of `bytes` under `label`. Constant time: a MAC of 32 bytes is compared with
    /// `subtle::ConstantTimeEq`; a MAC of another length is false with no compare.
    ///
    /// # Errors
    /// `InvalidLabel` for a label that is not allowed.
    pub fn verify(&self, label: &str, bytes: &[u8], mac: &[u8]) -> Result<bool, PackageKeyError> {
        let expected = self.sign(label, bytes)?;
        if mac.len() != MAC_BYTES {
            return Ok(false);
        }
        Ok(bool::from(expected.as_slice().ct_eq(mac)))
    }
}
