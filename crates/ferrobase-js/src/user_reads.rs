//! The reads with SQL as a user of one call (`ctx.db.read`, plan user-sql-read, Task 11): the open reads of the call
//! (`UserReads`, at most four), the cancels of their statements (`ReadCancels`, which the side request `read.cancel`
//! uses), and the schema names that the JS half checks a name against before it sends a request (`SchemaNames`).
//!
//! Rust is the authority: each check of the JS half is an early error only. The data core checks each name, each peer and
//! each limit again (`ferrobase_data::user_read`).
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ferrobase_data::{CollectionName, DbError, HookLimits, PackageAccess, PackageName, ReadCancel, Schema, UserId, UserRead};

/// The most reads of one call that are open at one time.
pub(crate) const MAX_OPEN_READS: usize = 4;

/// The names of the schema of a pool and what each package can address, for the early checks of `read.table`,
/// `read.field` and `read.alias` (ruling 1), and the longest hold of a read (`HookLimits::read_hold_max`). The schema and
/// the peers of a pool do not change in its life (a swap that changes the peers is refused).
pub(crate) struct SchemaNames {
    /// `None` for a runtime with no pool (a test of the engine): no name is known.
    schema: Option<Arc<Schema>>,
    access: Arc<PackageAccess>,
    /// The tables of the collections, in lower case.
    tables: BTreeSet<String>,
    hold_max: Duration,
}

impl Default for SchemaNames {
    fn default() -> SchemaNames {
        SchemaNames { schema: None, access: Arc::default(), tables: BTreeSet::new(), hold_max: HookLimits::default().read_hold_max }
    }
}

/// The answer of [`SchemaNames::has`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NameCheck {
    /// The collection (and the field) exists, and the package can address it.
    Known,
    /// The package cannot address the collection: `collection_not_a_peer`.
    NotAPeer,
    /// The collection or the field is unknown: `invalid_request`.
    Unknown,
}

impl NameCheck {
    /// The text that the native `schemaHas` gives.
    pub(crate) fn text(self) -> &'static str {
        match self {
            NameCheck::Known => "known",
            NameCheck::NotAPeer => "not_a_peer",
            NameCheck::Unknown => "unknown",
        }
    }
}

impl SchemaNames {
    /// The names of `schema`, the peers of `access`, and the hold limit of `limits`.
    pub(crate) fn new(schema: Arc<Schema>, access: Arc<PackageAccess>, limits: &HookLimits) -> SchemaNames {
        let tables = schema.collections.keys().map(|name| name.table().to_ascii_lowercase()).collect();
        SchemaNames { schema: Some(schema), access, tables, hold_max: limits.read_hold_max }
    }

    /// Whether code of `package` can name the collection `collection` and, when `field` is given, its field `field`. The
    /// peer check comes first, as in the data core: a package learns nothing of a package that is not its peer.
    pub(crate) fn has(&self, package: &PackageName, collection: &str, field: Option<&str>) -> NameCheck {
        let Ok(name) = CollectionName::parse(collection) else { return NameCheck::Unknown };
        if !self.access.can_address(package, name.package()) {
            return NameCheck::NotAPeer;
        }
        let Some(found) = self.schema.as_ref().and_then(|schema| schema.collections.get(&name)) else { return NameCheck::Unknown };
        match field {
            Some(field) if !found.fields.contains_key(field) => NameCheck::Unknown,
            _ => NameCheck::Known,
        }
    }

    /// True when `name`, in ASCII case, is the table of a collection.
    pub(crate) fn is_table(&self, name: &str) -> bool {
        self.tables.contains(&name.to_ascii_lowercase())
    }

    /// The longest hold of a read, in milliseconds.
    pub(crate) fn hold_max_ms(&self) -> f64 {
        // A hold limit is far below 2^32 ms (49 days); a larger one is cut there, and the data core checks the hold again.
        u32::try_from(self.hold_max.as_millis()).map_or(f64::from(u32::MAX), f64::from)
    }
}

/// The cancels of the open reads of one call, by the number of the read. The side request `read.cancel` uses it at once,
/// also while a request of the read waits (ruling 2); `UserReads` adds and removes the entries.
#[derive(Clone, Default)]
pub(crate) struct ReadCancels(Arc<Mutex<HashMap<u64, ReadCanceller>>>);

/// The package of the code that began a read and the user that it reads as: a request names a read of the call, and only
/// the same package as the same user reaches it.
#[derive(Clone, Debug)]
struct Owner {
    package: PackageName,
    user: UserId,
}

impl Owner {
    /// True when `package` began the read as `user`.
    fn is(&self, package: &PackageName, user: &UserId) -> bool {
        &self.package == package && &self.user == user
    }
}

/// The cancel of one open read, with its owner (as `UserReads::get` checks it).
#[derive(Clone)]
struct ReadCanceller {
    owner: Owner,
    cancel: ReadCancel,
}

impl ReadCancels {
    fn lock(&self) -> MutexGuard<'_, HashMap<u64, ReadCanceller>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Interrupts the statement of the read `read` that works now, when `package` began the read as `user`. A read that
    /// is not open, a read of another package or another user, and a read with no statement that works, are not an
    /// error: nothing stops.
    pub(crate) fn cancel(&self, read: u64, package: &PackageName, user: &UserId) {
        let found = self.lock().get(&read).cloned();
        if let Some(found) = found.filter(|found| found.owner.is(package, user)) {
            found.cancel.cancel();
        }
    }
}

/// One open read of a call: the handle, the package of the code that began it and the user that it reads as.
struct OpenRead {
    read: UserRead,
    owner: Owner,
}

/// The open reads of one call (ruling 3). They live in the call loop beside the writer scope; their drop at the end of
/// the attempt ends each read (the drop of a `UserRead` rolls its reader back and gives it to the pool).
pub(crate) struct UserReads {
    open: HashMap<u64, OpenRead>,
    next: u64,
    cancels: ReadCancels,
}

impl UserReads {
    /// No open read; `cancels` is the table that the side requests of the call use.
    pub(crate) fn new(cancels: ReadCancels) -> UserReads {
        UserReads { open: HashMap::new(), next: 1, cancels }
    }

    /// `invalid_request` when the call holds `MAX_OPEN_READS` open reads: checked before a reader is taken.
    pub(crate) fn check_room(&self, name: &str) -> Result<(), DbError> {
        if self.open.len() >= MAX_OPEN_READS {
            return Err(invalid(format!("{name}: a call has at most {MAX_OPEN_READS} open reads")));
        }
        Ok(())
    }

    /// Keeps the read `read` that `package` began as `user`, and gives its number in the call.
    pub(crate) fn add(&mut self, read: UserRead, package: PackageName, user: UserId) -> u64 {
        let number = self.next;
        self.next += 1;
        let owner = Owner { package, user };
        self.cancels.lock().insert(number, ReadCanceller { owner: owner.clone(), cancel: read.canceller() });
        self.open.insert(number, OpenRead { read, owner });
        number
    }

    /// The open read `number`, when `package` began it as `user`; else `invalid_request` (a read that ended, or one that
    /// another package or another user holds).
    pub(crate) fn get(&self, number: u64, package: &PackageName, user: &UserId, name: &str) -> Result<&UserRead, DbError> {
        match self.open.get(&number) {
            Some(open) if open.owner.is(package, user) => Ok(&open.read),
            _ => Err(ended(name)),
        }
    }

    /// Takes the open read `number` out of the call, as `get` checks it.
    pub(crate) fn take(&mut self, number: u64, package: &PackageName, user: &UserId, name: &str) -> Result<UserRead, DbError> {
        self.get(number, package, user, name)?;
        self.cancels.lock().remove(&number);
        self.open.remove(&number).map(|open| open.read).ok_or_else(|| ended(name))
    }
}

impl Drop for UserReads {
    fn drop(&mut self) {
        self.cancels.lock().clear();
    }
}

fn invalid(message: String) -> DbError {
    DbError { code: "invalid_request", message, field: None, reason: None }
}

/// The refusal of a request on a read that is not open in the call.
fn ended(name: &str) -> DbError {
    invalid(format!("{name}: the read has ended, or it is not a read of this call"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(name: &str) -> PackageName {
        PackageName::parse(name).unwrap()
    }

    /// Only the package that began a read, as the same user, reaches it: another package as the same user, and the same
    /// package as another user (the user of a `read.cancel` is a text of the request), reach nothing.
    #[test]
    fn only_the_same_package_as_the_same_user_owns_a_read() {
        let owner = Owner { package: package("books"), user: UserId::from("alice") };
        assert!(owner.is(&package("books"), &UserId::from("alice")));
        assert!(!owner.is(&package("crm"), &UserId::from("alice")), "another package");
        assert!(!owner.is(&package("books"), &UserId::from("bob")), "another user");
        assert!(!owner.is(&package("crm"), &UserId::from("bob")), "another package and another user");
    }
}
