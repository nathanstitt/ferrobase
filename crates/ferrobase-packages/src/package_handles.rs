//! The key handles of a Rust package (plan mail-1b, ruling 6, changed by review I2 of Task 3): [`PackageSeal`] seals values
//! with the package's own sub-keys of the master key, in a write only, and opens them; [`PackageMac`] makes and checks
//! keyed hashes. The package name comes from the context, never from the package's input, so a package cannot use the
//! label of another package. [`PackageUsers`] (Task 4) disables a user with a reason and lists the managers, with the
//! actor `package:<name>`. [`Follow`] (Task 6) gives the changes of the package's own collections and of the core groups.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use ferrobase_auth::secrets::{BoundKey, PackageKeyError};
use ferrobase_auth::service::{Actor, Auth};
use ferrobase_js::push::{AppPush, AppPushCounts, AppPushRefusal, AppPushRequest};

use crate::rust_package::PackageError;
use ferrobase_data::package_scope::{PackageScope, write_after_core};
use ferrobase_data::{CollectionName, Database, FollowError, PackageName, Row, Schema, WriteError};
use rusqlite::types::{ToSql, ToSqlOutput, ValueRef};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

/// The length of a MAC of [`PackageMac::sign`].
const MAC_BYTES: usize = 32;

/// The seal handle of one package: XChaCha20-Poly1305 with the sub-key `ferrobase/1/wrap/pkg/<package>/<label>`. The
/// associated data is `aad` (bound to the table text `pkg`), so a value opens only with the same package, label and `aad`.
///
/// A value is sealed only in a write ([`PackageSeal::write`]), with the key of that transaction: a master key rotation
/// seals each stored value again on the writer, so a value sealed in an earlier transaction and stored after a rotation
/// would carry the old key, never open again, and stop each later rotation (ruling R10). The handle has no seal outside a
/// write:
///
/// ```compile_fail,E0599
/// fn early(seal: &ferrobase_packages::package_handles::PackageSeal) {
///     let _ = seal.seal("sealed", b"aad", b"value");
/// }
/// ```
///
/// A seal of a write cannot leave its write, so it cannot be bound into another write later. The error is E0521: the
/// `Sealed` borrows the `SealIn` of the write and cannot escape the closure. A return of it from the closure is refused
/// too, but with an error that has no code, so this test puts it in a slot:
///
/// ```compile_fail,E0521
/// use std::sync::{Arc, Mutex};
/// use ferrobase_packages::package_handles::{PackageSeal, Sealed};
///
/// fn smuggle(seal: &PackageSeal) {
///     let slot: Arc<Mutex<Option<Sealed<'static>>>> = Arc::new(Mutex::new(None));
///     let kept = slot.clone();
///     let _ = seal.write(move |_tx, keys| {
///         let sealed = keys.seal("sealed", b"aad", b"value").expect("a seal");
///         *kept.lock().expect("the slot") = Some(sealed);
///         Ok(())
///     });
/// }
/// ```
///
/// The package's own database handle has no write with a step before its scope (review I1):
///
/// ```compile_fail,E0599
/// fn bypass(db: &ferrobase_data::package_scope::PackageDb) {
///     let _ = db.write_after_core(|_tx| Ok(()), |_tx, ()| Ok(()));
/// }
/// ```
///
/// The twin: a seal bound in the write that made it compiles.
///
/// ```
/// fn store(seal: &ferrobase_packages::package_handles::PackageSeal) {
///     let _ = seal.write(|tx, keys| {
///         let sealed = keys.seal("sealed", b"aad", b"value").map_err(|error| ferrobase_data::WriteError::Storage(error.to_string()))?;
///         tx.execute("INSERT INTO _demo_sealed (value) VALUES (?1)", [sealed])?;
///         Ok(())
///     });
/// }
/// ```
#[derive(Clone)]
pub struct PackageSeal {
    package: PackageName,
    auth: Arc<Auth>,
    database: Arc<Database>,
    scope: Arc<PackageScope>,
}

/// Why a write of [`PackageSeal::write`] did not commit.
#[derive(Debug, thiserror::Error)]
pub enum SealWriteError {
    /// The key of the transaction: `other_key` when the master key does not fit the key check of the database (a
    /// rotation swapped it and did not commit). Nothing was written.
    #[error("{0}")]
    Key(PackageKeyError),
    /// The write failed: an error of the work, of the scope or of the database.
    #[error(transparent)]
    Write(WriteError),
}

impl PackageSeal {
    /// The seal handle of `package`: its writes run on `database` in `scope`, the scope of its `PackageDb`.
    #[must_use]
    pub fn new(package: PackageName, auth: Arc<Auth>, database: Arc<Database>, scope: PackageScope) -> PackageSeal {
        PackageSeal { package, auth, database, scope: Arc::new(scope) }
    }
    /// Opens a value of [`SealIn::seal`] with the key of now.
    ///
    /// # Errors
    /// `InvalidLabel` for a label that is not allowed; `OpenFailed` when the value was changed or is of another package,
    /// label, `aad` or key.
    pub fn open(&self, label: &str, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, PackageKeyError> {
        self.auth.package_open(self.package.as_str(), label, aad, sealed)
    }

    /// A write of the package (as `PackageDb::write`, in the same scope) whose `work` seals with the key of its own
    /// transaction: the key is read on the writer, in the transaction, and checked against the key check of the database
    /// before `work` runs. A rotation changes the key on the writer, so a value that `work` seals and stores fits the key
    /// that commits with it. To store again a value that was sealed earlier, `work` opens it with [`SealIn::open`] and
    /// seals the plain value again: a value of a replaced key does not open. The call blocks the calling thread until the
    /// write ends, as `PackageDb::write` does: an async package calls it in `tokio::task::spawn_blocking`.
    ///
    /// # Errors
    /// `SealWriteError::Key(OtherKey)` when the key does not fit the database (nothing is written); `SealWriteError::Write`
    /// for an error of `work`, of the scope or of the database (the write rolls back).
    pub fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Transaction<'_>, &SealIn) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<T, SealWriteError> {
        let (auth, package) = (self.auth.clone(), self.package.clone());
        let written = write_after_core(
            &self.database,
            &self.scope,
            move |tx| match auth.bound_key(tx) {
                Ok(key) => Ok(Ok(SealIn { package, key })),
                // The key check did not fit, so nothing was written: the empty write commits no change.
                Err(PackageKeyError::OtherKey) => Ok(Err(PackageKeyError::OtherKey)),
                Err(error) => Err(WriteError::Storage(format!("the key of the seal: {error}"))),
            },
            move |tx, seal| match seal {
                Ok(seal) => work(tx, &seal).map(Ok),
                Err(error) => Ok(Err(error)),
            },
        );
        match written {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(SealWriteError::Key(error)),
            Err(error) => Err(SealWriteError::Write(error)),
        }
    }
}

/// The seals of one write transaction of [`PackageSeal::write`], with the key of that transaction.
pub struct SealIn {
    package: PackageName,
    key: BoundKey,
}

impl SealIn {
    /// Seals `bytes` with the key of the transaction. The value can only be bound into a statement of this write: it
    /// borrows the `SealIn`, which lives as long as the work of the write, and it gives no bytes.
    ///
    /// # Errors
    /// `InvalidLabel` for a label that is not `^[a-z][a-z0-9-]{0,31}$`; `Storage` when the system gives no random bytes.
    pub fn seal(&self, label: &str, aad: &[u8], bytes: &[u8]) -> Result<Sealed<'_>, PackageKeyError> {
        let bytes = self.key.package_seal(self.package.as_str(), label, aad, bytes)?;
        Ok(Sealed { bytes, _write: PhantomData })
    }

    /// Opens `sealed` with the key of the transaction. A value that a replaced key sealed gives `OpenFailed`.
    ///
    /// # Errors
    /// As [`PackageSeal::open`].
    pub fn open(&self, label: &str, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, PackageKeyError> {
        self.key.package_open(self.package.as_str(), label, aad, sealed)
    }
}

/// A value that [`SealIn::seal`] sealed in one write: a SQL value (a blob) of that write only. It has no byte accessor
/// and does not outlive the work of its write.
pub struct Sealed<'write> {
    bytes: Vec<u8>,
    _write: PhantomData<&'write SealIn>,
}

impl ToSql for Sealed<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Blob(&self.bytes)))
    }
}

impl fmt::Debug for Sealed<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sealed(..)")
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
    /// `InvalidLabel` for a label that is not allowed; `Storage` when the hash key cannot be made.
    pub fn sign(&self, label: &str, bytes: &[u8]) -> Result<[u8; 32], PackageKeyError> {
        self.auth.package_mac(self.package.as_str(), label, bytes)
    }

    /// True when `mac` is the MAC of `bytes` under `label`. Constant time: a MAC of 32 bytes is compared with
    /// `subtle::ConstantTimeEq`; a MAC of another length is false with no compare.
    ///
    /// # Errors
    /// `InvalidLabel` for a label that is not allowed; `Storage` when the hash key cannot be made.
    pub fn verify(&self, label: &str, bytes: &[u8], mac: &[u8]) -> Result<bool, PackageKeyError> {
        let expected = Zeroizing::new(self.sign(label, bytes)?);
        if mac.len() != MAC_BYTES {
            return Ok(false);
        }
        Ok(bool::from(expected.as_slice().ct_eq(mac)))
    }
}

/// The users handle of one package (plan mail-1b, rulings 7-9; spec 8.4, "a narrow write"): a disable of a user with a
/// reason, and the list of the managers. Each call has the actor `package:<name>` with the name of the context, which
/// passes the act `Disable` and no other: the handle cannot enable, delete or change a role. The core keeps the last
/// enabled user of the owner role (`auth.firstRole`): its disable is `last_owner`.
#[derive(Clone)]
pub struct PackageUsers {
    package: PackageName,
    auth: Arc<Auth>,
}

impl PackageUsers {
    /// The users handle of `package`.
    #[must_use]
    pub fn new(package: PackageName, auth: Arc<Auth>) -> PackageUsers {
        PackageUsers { package, auth }
    }

    /// Disables the user `user` (an id), with `reason` in the event `user.disabled`. True when it disabled the user,
    /// false when the user was disabled already (no write, no event). The sessions of the user end.
    ///
    /// # Errors
    /// The code of the auth error: `invalid_request` (a reason that is empty, longer than 200 characters or has a
    /// control character (Cc) or a format character (Cf)), `not_found`, `last_owner`, `last_superuser`, `storage`.
    pub async fn disable(&self, user: &str, reason: &str) -> Result<bool, PackageError> {
        let actor = Actor::Package { name: self.package.as_str().to_string() };
        self.auth.disable_with_reason(&actor, user, reason).await.map_err(|error| PackageError { code: error.code, message: error.message })
    }

    /// The ids of the enabled users whose role is in `auth.managerRoles`, by id. Empty when the setting is empty.
    ///
    /// # Errors
    /// `storage`.
    pub async fn admins(&self) -> Result<Vec<String>, PackageError> {
        self.auth.manager_ids().await.map_err(|error| PackageError { code: error.code, message: error.message })
    }
}

/// One send of a package: the same value as one send of server code.
pub type PushRequest = AppPushRequest;
/// The answer of one send: the same value as for server code.
pub type PushCount = AppPushCounts;
/// The entries of `PushCount::devices` and their result.
pub use ferrobase_js::push::{AppPushDevice, PushResult};

/// The push handle of a package (plan mail-1b, ruling 10): it holds the one push service of the backend, so a send of a
/// package is in the same window of `push.sendsPerMinute` as a send of server code. A busy package can spend the budget of
/// server code. No title, body or data value is in a `Debug` output or an error message of this handle.
#[derive(Clone)]
pub struct PackagePush {
    push: Arc<dyn AppPush>,
}

impl fmt::Debug for PackagePush {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PackagePush(..)")
    }
}

impl PackagePush {
    /// The handle over `push`, the one push service of the backend.
    #[must_use]
    pub fn new(push: Arc<dyn AppPush>) -> PackagePush {
        PackagePush { push }
    }

    /// Sends one message to the devices of users or to devices.
    ///
    /// # Errors
    /// The refusal of the push service: `invalid_request`, `limit_exceeded`, `rate_limited`, `unavailable_here`.
    pub async fn send(&self, request: PushRequest) -> Result<PushCount, AppPushRefusal> {
        self.push.send(request).await
    }
}

/// The core collections that a follow covers next to the package's own collections (ruling 11; G203): the groups, their
/// members and `users`. The rows hold no secret, and a Rust package reads them with full authority already.
pub const FOLLOWED_CORE: [&str; 3] = ["user_groups", "group_members", "users"];

/// The changes of one [`Follow::next`].
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeBatch {
    /// The sequence number to which the batch is complete; the next batch starts after it.
    pub through: u64,
    /// The changes, in commit order. Never empty.
    pub changes: Vec<FollowChange>,
}

/// One change of a [`ChangeBatch`]: the newest state of one row. A row that changed two times in the window is there one
/// time, at its newest sequence number. No old value is given.
#[derive(Debug, Clone, PartialEq)]
pub struct FollowChange {
    /// The collection of the row.
    pub collection: CollectionName,
    /// The id of the row.
    pub id: String,
    /// The sequence number of the commit of the change.
    pub seq: u64,
    /// The newest row, read with full authority; `None` when the row was deleted.
    pub row: Option<Row>,
}

/// A follow of a package (ruling 11): the changes of its own collections and of the core collections of
/// [`FOLLOWED_CORE`], after a sequence number. The rows are read with full authority: the package decides what to do with
/// them.
pub struct Follow {
    database: Arc<Database>,
    package: PackageName,
    collections: Vec<CollectionName>,
    /// The writer generation (`Database::write_generation`) of `schema`.
    generation: u64,
    /// The schema whose definitions of the followed collections this follow reads with.
    schema: Arc<Schema>,
    after: u64,
    wake: tokio::sync::watch::Receiver<u64>,
    /// How many times `next` began to wait for a commit: a test sees by it that a follow waits. Only in a build with the
    /// feature `test-support`.
    #[cfg(any(test, feature = "test-support"))]
    waits: tokio::sync::watch::Sender<u64>,
}

impl fmt::Debug for Follow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Follow")
            .field("package", &self.package)
            .field("collections", &self.collections)
            .field("after", &self.after)
            .finish_non_exhaustive()
    }
}

/// The followed collections of `package` in the schema of now: its own collections (by the package of their address) and
/// the core collections of [`FOLLOWED_CORE`], in the order of the schema.
fn followed(schema: &Schema, package: &PackageName) -> Vec<CollectionName> {
    schema
        .collections
        .keys()
        .filter(|name| match name.package() {
            Some(owner) => owner == package,
            None => FOLLOWED_CORE.contains(&name.short()),
        })
        .cloned()
        .collect()
}

impl Follow {
    /// A follow of `package` on `database` from `after`, with the collections of `followed`. Only
    /// `PackageContext::follow` makes one, so the package name is always the one of the context.
    #[must_use]
    pub(crate) fn new(database: Arc<Database>, package: &PackageName, after: u64) -> Follow {
        // The generation first: a schema of a later generation only makes the first `next` compare again.
        let generation = database.write_generation();
        let schema = database.schema();
        let collections = followed(&schema, package);
        let wake = database.commit_wake();
        Follow {
            database,
            package: package.clone(),
            collections,
            generation,
            schema,
            after,
            wake,
            #[cfg(any(test, feature = "test-support"))]
            waits: tokio::sync::watch::Sender::new(0),
        }
    }

    /// Whether the followed collections are still the ones of this follow (fix rounds 1 and 2): the same set in the schema
    /// of now, and, after an operation (a new writer generation), the same definition of each. An operation writes its
    /// backfill with no `_seq`, so a changed field is never in a batch: the package must read its state again.
    fn same_collections(&mut self) -> bool {
        let generation = self.database.write_generation();
        let schema = self.database.schema();
        if followed(&schema, &self.package) != self.collections {
            return false;
        }
        if generation != self.generation {
            let same = self.collections.iter().all(|name| self.schema.collections.get(name) == schema.collections.get(name));
            if !same {
                return false;
            }
            self.generation = generation;
            self.schema = schema;
        }
        true
    }

    /// The count of the waits of `next` for a commit, as a watch: a test waits on it to know that a follow waits.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn waits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.waits.subscribe()
    }

    /// The followed collections.
    #[must_use]
    pub fn collections(&self) -> &[CollectionName] {
        &self.collections
    }

    /// The sequence number after which the next batch starts.
    #[must_use]
    pub fn after(&self) -> u64 {
        self.after
    }

    /// The next changes (ruling 12): at most `FOLLOW_LIMIT` changes after [`Follow::after`], or the whole first commit
    /// when it is larger. With no change, it waits for a commit and reads again. A future that is dropped loses nothing.
    /// Before each read it takes the followed collections from the schema again (fix round 1, I2), and after an operation
    /// it compares their definitions (fix round 2). An operation wakes a follow that waits.
    ///
    /// The sender of the commit watch lives as long as the `Database`, and the follow holds the database: on a shutdown a
    /// task that waits here does not end by itself. The task that calls `next` must be aborted (or dropped) at the stop of
    /// the package.
    ///
    /// # Errors
    /// `FollowError::BelowHorizon { horizon }` when [`Follow::after`] is below the horizon of the database: the package
    /// keeps `horizon`, reads its state again from the rows, and follows from `horizon`. `FollowError::CollectionsChanged`
    /// when an operation added or removed a followed collection, or changed the definition of one: the package makes a new
    /// follow (`PackageContext::follow`) and reads its state again from the rows; this follow gives the same error again.
    /// `FollowError::Storage` for a failed read.
    pub async fn next(&mut self) -> Result<ChangeBatch, FollowError> {
        loop {
            // Marked as seen before the read: a commit after this point wakes the wait below, so no commit is lost.
            self.wake.borrow_and_update();
            if !self.same_collections() {
                return Err(FollowError::CollectionsChanged);
            }
            let (database, collections, after) = (self.database.clone(), self.collections.clone(), self.after);
            let read = ferrobase_spawn::spawn_blocking(move || database.follow_read(&collections, after))
                .await
                .map_err(|error| FollowError::Storage(format!("the read of the follow did not end: {error}")))??;
            self.after = self.after.max(read.through);
            if !read.changes.is_empty() {
                let changes =
                    read.changes.into_iter().map(|(collection, id, seq, row)| FollowChange { collection, id, seq, row }).collect();
                return Ok(ChangeBatch { through: read.through, changes });
            }
            #[cfg(any(test, feature = "test-support"))]
            self.waits.send_modify(|count| *count += 1);
            if self.wake.changed().await.is_err() {
                // The sender is a field of the database, which this follow holds: this path is not expected.
                return Err(FollowError::Storage("the commit watch is gone".to_string()));
            }
        }
    }
}
