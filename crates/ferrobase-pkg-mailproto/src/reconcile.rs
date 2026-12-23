//! The reconciler (spec 11.3 and 20.4; plan rulings 10, 11, 28 and 29): it makes the profile and the personal mailbox of
//! each user who is not a guest, it makes and removes the `rule` addresses of the coverage of each domain, it keeps the
//! old address of a user whose `email_name` changed as a `manual` address, and it logs each shared mailbox with no owner.
//! It makes the six special folders of each mailbox, personal and shared, and it deletes the orphan drafts (a draft whose
//! author is not a writer of its mailbox, or has no author). Each run does these steps: the start, the hourly run, a
//! follow batch and the route. At the route `POST /api/mailproto/reconcile` it also computes the counters of each
//! mailbox again.
//!
//! At most one run is in progress for an instance at one time. A request that comes during a run waits for one more run,
//! which starts after the run in progress ends; each request that comes during that same run waits for that run too, so
//! many requests during one run give one more run, not one each (security T9). When a `Route` request is among them, that
//! one more run also computes the counters again, whatever the reason of the request that started it. A stop of the
//! instance ends a run before its next step.
//!
//! A user who becomes a guest keeps the profile and the personal mailbox, because a change of role must not destroy mail;
//! only the `rule` addresses of the user are removed. An `email_name` that a manager set to a reserved name or to a form
//! that [`email_name`] never gives gets no address: the reconciler logs the id of the profile and keeps the old `rule`
//! addresses of the user on each domain whose coverage still has the user. When the coverage gives the same address to
//! another user, the row moves to the mailbox of that user.
//!
//! A deleted user (core spec 6a) is no user of mail, as a guest is not: the reconciler makes no profile and no personal
//! mailbox for the user, removes the `rule` addresses of the user, and does not count the user's owner row as an owner.
//! It also clears the `email_name` of the user's profile and does not count the user's `rule` addresses as taken, so a
//! new user can get the name at once. The profile, the personal mailbox, its owner row, its `manual` addresses and the
//! mail stay: the rows of a package that name the user stay (a later core part hands them over or cleans them up).
//!
//! Each write is a `system()` write. The rows that the reconciler writes are derived from rows that were already
//! validated: the users (the core collection), the profiles, the domains, their groups and the core group members. A
//! `manual` row is never removed or changed (spec 11.3), except that the reconciler itself turns an old `rule` row into a
//! `manual` row when the `email_name` of its user changed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ferrobase_data::{Expr, Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};
use ferrobase_packages::rust_package::PackageError;
use tokio::sync::{Mutex, watch};

use crate::folders::ensure_special;
use crate::ids::{ClockIds, RowIds};
use crate::instance::MailInstance;
use crate::members::{group_users, mailbox_users};
use crate::model::{Direction, MemberRole, SpecialFolder};
use crate::rows::{
    ADDRESSES, DOMAIN_GROUPS, DOMAINS, FOLDERS, MAILBOXES, MEMBERS, MESSAGES, PROFILES, USERS, each_page, eq, every_row, field, find_all,
    find_in, int, no_mail_user, text,
};
use crate::store::deliver::{MAX_RETRIES, StoreError, delete_draft, row_of, version_of};

/// Why a run starts. Each reason runs the same steps, with two exceptions: only [`ReconcileReason::Route`] computes the
/// counters of each mailbox again, and only [`ReconcileReason::Start`] and [`ReconcileReason::Hourly`] sweep the orphan
/// drafts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileReason {
    /// The start of the package.
    Start,
    /// The hourly run (the database clock).
    Hourly,
    /// A follow batch of mail or group rows (Task 8b).
    Changes,
    /// The route `POST /api/mailproto/reconcile` of a manager.
    Route,
    /// The first mail sign-in of a user (mail-6).
    SignIn {
        /// The id of the user.
        user: String,
    },
}

/// What one run did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileCount {
    /// The profiles that the run made.
    pub profiles: usize,
    /// The personal mailboxes that the run made.
    pub mailboxes: usize,
    /// The `rule` addresses that the run added.
    pub added: usize,
    /// The `rule` addresses that the run removed.
    pub removed: usize,
    /// The `rule` addresses of an old `email_name` that the run kept as `manual` addresses.
    pub moved: usize,
    /// The mailboxes whose `used_bytes` or `message_count` the run corrected.
    pub counters: usize,
    /// The orphan drafts that the run deleted (see [`sweep_drafts`]).
    pub drafts: usize,
}

/// The highest number that [`email_name`] appends to a taken name: past it the user gets no profile.
pub const MAX_NAME_SUFFIX: usize = 1000;

/// The local parts that a profile never gets: they get the mail of the domain (the catch-all) or of its admins.
const RESERVED_NAMES: [&str; 3] = ["*", "postmaster", "abuse"];

/// The rows of message counts of one read: a message row holds its search text, so a large read holds much memory.
const MESSAGE_READ: usize = 100;

/// [`email_name`] found no free name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("mail_no_free_name: each name up to the suffix {MAX_NAME_SUFFIX} is taken")]
pub struct NoFreeName;

/// The base of an email name (ruling 28): `text` in lower case with each character outside `[a-z0-9._-]` removed, and the
/// dots at the two ends removed (a local part does not start or end with a dot); `None` when nothing is left.
fn name_part(text: &str) -> Option<String> {
    let kept: String = text
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(*c))
        .collect();
    let trimmed = kept.trim_matches('.');
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// The email name of a new profile (ruling 28): the local part of `email`, else `username`, else `user`, as
/// [`name_part`] gives it. When `taken` holds the name, or the name is a reserved name, the first free name of the name
/// with `2`, `3`, … appended up to [`MAX_NAME_SUFFIX`].
///
/// # Errors
/// [`NoFreeName`] when each name up to the last suffix is taken.
pub fn email_name(email: Option<&str>, username: Option<&str>, taken: &dyn Fn(&str) -> bool) -> Result<String, NoFreeName> {
    let local = email.map(|email| email.rsplit_once('@').map_or(email, |(local, _)| local));
    let base = local.and_then(name_part).or_else(|| username.and_then(name_part)).unwrap_or_else(|| "user".to_string());
    let free = |name: &str| !taken(name) && !RESERVED_NAMES.contains(&name);
    if free(&base) {
        return Ok(base);
    }
    (2..=MAX_NAME_SUFFIX).map(|suffix| format!("{base}{suffix}")).find(|name| free(name)).ok_or(NoFreeName)
}

/// True when `name` has a form that [`email_name`] gives: not reserved, in lower case, with only `[a-z0-9._-]`, and no
/// dot at its ends. A manager can write any text into a profile; only such a name gets a `rule` address.
#[must_use]
pub fn is_email_name(name: &str) -> bool {
    name_part(name).as_deref() == Some(name) && !RESERVED_NAMES.contains(&name)
}

/// The row of the new personal mailbox `id` of `user`, with the email name `name` and the display name of the user. The
/// reconciler and the seed make it.
pub(crate) fn personal_mailbox_row(id: &str, user: &str, name: &str, display_name: Option<&str>) -> Row {
    row_of(vec![
        ("id", Value::Text(id.to_string())),
        ("kind", Value::Text("personal".to_string())),
        ("owner", Value::Text(user.to_string())),
        ("name", Value::Text(name.to_string())),
        ("display_name", display_name.map_or(Value::Null, |text| Value::Text(text.to_string()))),
    ])
}

/// The `owner` member row `id` of `user` in `mailbox`. The reconciler and the seed make it.
pub(crate) fn owner_member_row(id: &str, mailbox: &str, user: &str) -> Row {
    member_row(id, mailbox, MemberTarget::User(user), MemberRole::Owner)
}

/// Who a member row names: a user or a core group.
#[derive(Debug, Clone, Copy)]
pub(crate) enum MemberTarget<'a> {
    /// A user, by id.
    User(&'a str),
    /// A core group, by id.
    Group(&'a str),
}

/// The member row `id` of `who` in `mailbox` with `role`.
pub(crate) fn member_row(id: &str, mailbox: &str, who: MemberTarget<'_>, role: MemberRole) -> Row {
    let (user, group) = match who {
        MemberTarget::User(user) => (Value::Text(user.to_string()), Value::Null),
        MemberTarget::Group(group) => (Value::Null, Value::Text(group.to_string())),
    };
    row_of(vec![
        ("id", Value::Text(id.to_string())),
        ("mailbox", Value::Text(mailbox.to_string())),
        ("user", user),
        ("group_id", group),
        ("role", Value::Text(role.as_str().to_string())),
    ])
}

/// The new profile row `id` of `user`, with the email name `name` and the inbox `mailbox`. The reconciler and the seed
/// make it.
pub(crate) fn profile_row(id: &str, user: &str, name: &str, mailbox: &str) -> Row {
    row_of(vec![
        ("id", Value::Text(id.to_string())),
        ("user", Value::Text(user.to_string())),
        ("email_name", Value::Text(name.to_string())),
        ("inbox", Value::Text(mailbox.to_string())),
    ])
}

/// The run state of an instance (a field of [`MailInstance`]): see the module text.
pub struct ReconcileGate {
    /// Held during a run. `covered` is the last request number that a run which started after it covers.
    runs: Arc<Mutex<Covered>>,
    /// The number of requests so far.
    requested: watch::Sender<u64>,
    /// The request number of the last [`ReconcileReason::Route`] request. It changes only while the write lock of
    /// `requested` is held, so a run that reads the two under the read lock sees a pair that agrees.
    route: AtomicU64,
    /// The request number of the last [`ReconcileReason::Start`] or [`ReconcileReason::Hourly`] request (the requests
    /// that sweep the orphan drafts). It changes only while the write lock of `requested` is held, as `route`.
    sweep: AtomicU64,
    /// A test seam (feature `test-support`): it runs at the start of each run, on the blocking thread of the run.
    #[cfg(feature = "test-support")]
    hook: std::sync::Mutex<Option<Hook>>,
    /// A test seam (feature `test-support`): it runs in the sweep between the two reads of the writers.
    #[cfg(feature = "test-support")]
    sweep_hook: std::sync::Mutex<Option<SweepHook>>,
}

/// The test seam of a run: an error ends the run with that error (a fault that writes nothing).
#[cfg(feature = "test-support")]
type Hook = Arc<dyn Fn() -> Result<(), PackageError> + Send + Sync>;

/// The sweep seam: it gets the id of a draft that the first read of the writers found orphan.
#[cfg(feature = "test-support")]
pub type SweepHook = Arc<dyn Fn(&str) + Send + Sync>;

/// The last run that ended: the last request number that it covers, the last `Route` request number whose counters a run
/// computed, and its answer.
#[derive(Default)]
struct Covered {
    through: u64,
    counters_through: u64,
    sweep_through: u64,
    last: Option<Result<ReconcileCount, PackageError>>,
}

impl Default for ReconcileGate {
    fn default() -> ReconcileGate {
        let (requested, _) = watch::channel(0);
        ReconcileGate {
            runs: Arc::default(),
            requested,
            route: AtomicU64::new(0),
            sweep: AtomicU64::new(0),
            #[cfg(feature = "test-support")]
            hook: std::sync::Mutex::new(None),
            #[cfg(feature = "test-support")]
            sweep_hook: std::sync::Mutex::new(None),
        }
    }
}

impl std::fmt::Debug for ReconcileGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReconcileGate").finish_non_exhaustive()
    }
}

impl ReconcileGate {
    /// Sets the test seam (feature `test-support`): `hook` runs at the start of each later run, and an error that it
    /// gives ends the run with that error.
    #[cfg(feature = "test-support")]
    pub fn set_hook(&self, hook: Hook) {
        *self.hook.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// Sets the sweep seam (feature `test-support`): `hook` gets the id of each draft that the sweep found orphan at its
    /// first read of the writers, before the second read and the delete.
    #[cfg(feature = "test-support")]
    pub fn set_sweep_hook(&self, hook: SweepHook) {
        *self.sweep_hook.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// The sweep seam, when one is set.
    #[cfg(feature = "test-support")]
    fn sweep_hook(&self) -> Option<SweepHook> {
        self.sweep_hook.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The number of requests so far (feature `test-support`): a test waits on it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn requests(&self) -> watch::Receiver<u64> {
        self.requested.subscribe()
    }

    /// The test seam, when one is set.
    #[cfg(feature = "test-support")]
    fn hook(&self) -> Option<Hook> {
        self.hook.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

/// One reconcile for `reason` (spec 11.3): it ends when a run that started after this call ends, and gives the count of
/// that run. At most one run at a time; a request during a run sets a flag for one more run, and each request of the
/// same wait gets that one run. A run that the caller stops waiting for (a dropped future) still ends, and its answer
/// goes to the requests that it covers.
///
/// # Errors
/// `mail_reconcile_failed` when the reads of a run fail (the message has the code of the fault, never an address);
/// `mail_reconcile_no_data` when the context has no data handle. A failure of one user or one address is logged with
/// its id, and the run goes on.
pub async fn reconcile(inst: &Arc<MailInstance>, reason: ReconcileReason) -> Result<ReconcileCount, PackageError> {
    let gate = &inst.reconcile;
    let mut ticket = 0;
    gate.requested.send_modify(|requested| {
        *requested = requested.saturating_add(1);
        ticket = *requested;
        if reason == ReconcileReason::Route {
            gate.route.fetch_max(ticket, Ordering::SeqCst);
        }
        if matches!(reason, ReconcileReason::Start | ReconcileReason::Hourly) {
            gate.sweep.fetch_max(ticket, Ordering::SeqCst);
        }
    });
    let mut covered = Arc::clone(&gate.runs).lock_owned().await;
    if covered.through >= ticket
        && let Some(last) = &covered.last
    {
        return last.clone();
    }
    // The two numbers under one read lock: a `Route` request that this run covers is in `route` (see the field text).
    let (through, route, sweep_ticket) = {
        let requested = gate.requested.borrow();
        (*requested, gate.route.load(Ordering::SeqCst), gate.sweep.load(Ordering::SeqCst))
    };
    // A run computes the counters when a `Route` request that it covers is not covered yet, whatever reason the caller
    // of this run had: a `Route` request that waits behind a run never loses its counters (security T9).
    let counters = route > covered.counters_through;
    // In the same way, a run sweeps the orphan drafts when a `Start` or `Hourly` request that it covers is not swept yet.
    // A run that only the follow, the route or a sign-in asked for does not sweep: a remove and a re-add of a member in a
    // short time do not cost the drafts of that member (sweep fix (a)).
    let sweep = sweep_ticket > covered.sweep_through;
    let instance = Arc::clone(inst);
    // The run is a task of its own, which holds the run lock: when the caller stops waiting, the run still ends, and no
    // second run starts before it ends.
    let run = ferrobase_spawn::spawn(async move {
        let blocking = Arc::clone(&instance);
        let answer = match ferrobase_spawn::spawn_blocking(move || run_blocking(&blocking, counters, sweep)).await {
            Ok(answer) => answer,
            Err(_) => Err(PackageError { code: "mail_reconcile_failed", message: "the run ended with a panic".to_string() }),
        };
        covered.through = through;
        if counters {
            covered.counters_through = route;
        }
        if sweep {
            covered.sweep_through = sweep_ticket;
        }
        covered.last = Some(answer.clone());
        answer
    });
    run.await.unwrap_or_else(|_| Err(PackageError { code: "mail_reconcile_failed", message: "the run ended with a panic".to_string() }))
}

/// Blocking. One run of the reconciler; `counters` computes the counters of each mailbox again, and `sweep` deletes the
/// orphan drafts. The stop of the instance is read before each step: a stopped run ends with `mail_reconcile_stopped`.
fn run_blocking(inst: &MailInstance, counters_wanted: bool, sweep: bool) -> Result<ReconcileCount, PackageError> {
    #[cfg(feature = "test-support")]
    if let Some(hook) = inst.reconcile.hook() {
        hook()?;
    }
    let step = || {
        if inst.stopped() {
            return Err(PackageError { code: "mail_reconcile_stopped", message: "the instance stopped".to_string() });
        }
        Ok(())
    };
    step()?;
    // A system() handle: the rows of a run are derived from rows that were already validated (the module text). The
    // caller is the package itself (its start, its hourly task, its follow, a mail sign-in that the package checked) or
    // the route, which checks the bearer and the manager role of the caller before it calls `reconcile`.
    let Some(data) = inst.cx.system() else {
        return Err(PackageError { code: "mail_reconcile_no_data", message: "the context has no data handle".to_string() });
    };
    let ids = ClockIds::new(inst.cx.clock());
    let failed = |error: DataError| PackageError { code: "mail_reconcile_failed", message: format!("a read failed: {}", error.code()) };
    let mut count = ReconcileCount::default();
    let mut world = World::read(&data).map_err(failed)?;
    world.profiles(&data, &ids, &mut count);
    step()?;
    specials(&data, &ids).map_err(failed)?;
    step()?;
    world.coverage(&data, &ids, &mut count).map_err(failed)?;
    shared_with_no_owner(&data).map_err(failed)?;
    if sweep {
        step()?;
        count.drafts = sweep_drafts(&data, &inst.reconcile).map_err(failed)?;
    }
    if counters_wanted {
        step()?;
        count.counters = counters(&data).map_err(failed)?;
    }
    Ok(count)
}

/// A user of the `users` collection.
struct UserInfo {
    id: String,
    /// A user of mail: not a guest and not deleted ([`no_mail_user`]).
    mail: bool,
    /// The user is deleted (core spec 6a): its email name is freed.
    deleted: bool,
    name: Option<String>,
    email: Option<String>,
    username: Option<String>,
}

/// A profile.
struct Profile {
    id: String,
    email_name: Option<String>,
    version: Option<i64>,
}

/// An address row.
#[derive(Clone)]
struct Address {
    id: String,
    mailbox: Option<String>,
    rule: bool,
    version: Option<i64>,
}

/// The rows that a run reads at its start, with the rows that it made so far.
struct World {
    users: Vec<UserInfo>,
    /// The profile of each user, by user id.
    profiles: BTreeMap<String, Profile>,
    /// The personal mailbox of each user, by user id.
    personal: BTreeMap<String, String>,
    /// Each address, by (local part, domain id).
    addresses: BTreeMap<(String, String), Address>,
}

impl World {
    /// Reads the users, the profiles, the personal mailboxes and the addresses.
    fn read(data: &PackageData) -> Result<World, DataError> {
        let users = find_all(data, USERS, every_row())?
            .iter()
            .filter_map(|row| {
                Some(UserInfo {
                    id: text(row, "id")?.to_string(),
                    mail: !no_mail_user(row),
                    deleted: row.get("deleted") == Some(&Value::Bool(true)),
                    name: text(row, "name").map(str::to_string),
                    email: text(row, "email").map(str::to_string),
                    username: text(row, "username").map(str::to_string),
                })
            })
            .collect();
        let profiles = find_all(data, PROFILES, every_row())?
            .iter()
            .filter_map(|row| {
                let profile = Profile {
                    id: text(row, "id")?.to_string(),
                    email_name: text(row, "email_name").map(str::to_string),
                    version: int(row, "_version"),
                };
                Some((text(row, "user")?.to_string(), profile))
            })
            .collect();
        let personal = find_all(data, MAILBOXES, eq("kind", "personal"))?
            .iter()
            .filter_map(|row| Some((text(row, "owner")?.to_string(), text(row, "id")?.to_string())))
            .collect();
        let addresses = find_all(data, ADDRESSES, every_row())?
            .iter()
            .filter_map(|row| {
                let key = (text(row, "local_part")?.to_string(), text(row, "domain")?.to_string());
                let address = Address {
                    id: text(row, "id")?.to_string(),
                    mailbox: text(row, "mailbox").map(str::to_string),
                    rule: text(row, "source") == Some("rule"),
                    version: int(row, "_version"),
                };
                Some((key, address))
            })
            .collect();
        Ok(World { users, profiles, personal, addresses })
    }

    /// The personal mailboxes of the deleted users.
    fn deleted_mailboxes(&self) -> BTreeSet<&str> {
        self.users.iter().filter(|user| user.deleted).filter_map(|user| self.personal.get(&user.id)).map(String::as_str).collect()
    }

    /// The addresses that hold their local part: each address but a `rule` address of the personal mailbox of a deleted
    /// user, which the coverage step of this run removes before it adds an address.
    fn holding(&self) -> impl Iterator<Item = (&(String, String), &Address)> {
        let freed = self.deleted_mailboxes();
        self.addresses
            .iter()
            .filter(move |(_, address)| !(address.rule && address.mailbox.as_deref().is_some_and(|mailbox| freed.contains(mailbox))))
    }

    /// The names that a new profile cannot take: the email name of each profile and the local part of each address that
    /// holds it ([`World::holding`]).
    fn taken(&self) -> BTreeSet<String> {
        let names = self.profiles.values().filter_map(|profile| profile.email_name.clone());
        names.chain(self.holding().map(|((local, _), _)| local.clone())).collect()
    }

    /// Clears the email name of the profile of each deleted user (core spec 6a), so a new user can take it at once. The
    /// profile stays. A failure is logged with the id of the profile, and the name stays taken until a run clears it.
    fn free_names(&mut self, data: &PackageData) {
        for user in self.users.iter().filter(|user| user.deleted) {
            let Some(profile) = self.profiles.get_mut(&user.id) else { continue };
            if profile.email_name.is_none() {
                continue;
            }
            match data.update(PROFILES, &profile.id, row_of(vec![("email_name", Value::Null)]), profile.version) {
                Ok(written) => {
                    profile.email_name = None;
                    profile.version = int(&written, "_version");
                }
                Err(error) => {
                    tracing::warn!(
                        event = "mail_name_free_failed",
                        code = error.code(),
                        id = profile.id.as_str(),
                        "the email name of a deleted user stays"
                    );
                }
            }
        }
    }

    /// Makes the profile and the personal mailbox of each user of mail ([`no_mail_user`]) who has none, after it frees
    /// the email names of the deleted users. A failure of one user is logged with its id, and the run goes on.
    fn profiles(&mut self, data: &PackageData, ids: &dyn RowIds, count: &mut ReconcileCount) {
        self.free_names(data);
        let users: Vec<usize> = (0..self.users.len()).filter(|index| self.users[*index].mail).collect();
        let mut taken = self.taken();
        for index in users {
            let id = self.users[index].id.clone();
            let made = self.profile_of(data, ids, index, &mut taken, count);
            if let Err(code) = made {
                tracing::warn!(event = "mail_profile_failed", code, id = id.as_str(), "the profile of a user was not made");
            }
        }
    }

    /// The profile and the personal mailbox of the user at `index`, made when they do not exist. The mailbox gets its
    /// `owner` member row; the next step of the run ([`specials`]) makes its six special folders.
    fn profile_of(
        &mut self,
        data: &PackageData,
        ids: &dyn RowIds,
        index: usize,
        taken: &mut BTreeSet<String>,
        count: &mut ReconcileCount,
    ) -> Result<(), String> {
        let code = |error: DataError| error.code().to_string();
        let user = &self.users[index];
        let user_id = user.id.clone();
        let has_profile = self.profiles.contains_key(&user_id);
        let mailbox = self.personal.get(&user_id).cloned();
        let profile_name = self.profiles.get(&user_id).and_then(|profile| profile.email_name.clone());
        if has_profile && mailbox.is_some() && profile_name.is_some() {
            return Ok(());
        }
        let name = match &profile_name {
            Some(name) => name.clone(),
            // A profile with no email name (a client cleared it) gets the name again; the addresses of its own mailbox
            // do not count as taken, so the user gets the old name back and keeps its addresses.
            None if has_profile => {
                email_name(user.email.as_deref(), user.username.as_deref(), &|name| self.taken_by_other(name, &user_id, mailbox.as_deref()))
                    .map_err(|_| "mail_no_free_name".to_string())?
            }
            None => email_name(user.email.as_deref(), user.username.as_deref(), &|name| taken.contains(name))
                .map_err(|_| "mail_no_free_name".to_string())?,
        };
        let mut ops = Vec::new();
        let mailbox = match mailbox {
            Some(mailbox) => mailbox,
            None => {
                let mailbox = ids.new_id().map_err(code)?;
                let row = personal_mailbox_row(&mailbox, &user_id, &name, user.name.as_deref());
                ops.push(DataOp::Insert { collection: MAILBOXES.to_string(), row });
                let row = owner_member_row(&ids.new_id().map_err(code)?, &mailbox, &user_id);
                ops.push(DataOp::Insert { collection: MEMBERS.to_string(), row });
                mailbox
            }
        };
        let new_profile = !has_profile;
        if let Some(profile) = self.profiles.get(&user_id) {
            let mut set = vec![("inbox", Value::Text(mailbox.clone()))];
            if profile_name.is_none() {
                set.push(("email_name", Value::Text(name.clone())));
            }
            ops.push(DataOp::Update {
                collection: PROFILES.to_string(),
                id: profile.id.clone(),
                set: row_of(set),
                version: profile.version,
            });
        } else {
            let row = profile_row(&ids.new_id().map_err(code)?, &user_id, &name, &mailbox);
            ops.push(DataOp::Insert { collection: PROFILES.to_string(), row });
        }
        let new_mailbox = !self.personal.contains_key(&user_id);
        let written = data.batch(ops).map_err(code)?;
        let profile_id = written.last().and_then(|row| text(row, "id")).unwrap_or_default().to_string();
        let version = written.last().and_then(|row| int(row, "_version"));
        taken.insert(name.clone());
        self.profiles.insert(user_id.clone(), Profile { id: profile_id, email_name: Some(name), version });
        if new_profile {
            count.profiles += 1;
        }
        if new_mailbox {
            self.personal.insert(user_id.clone(), mailbox.clone());
            count.mailboxes += 1;
        }
        Ok(())
    }

    /// The `rule` addresses of the coverage of each domain (spec 11.3): see the module text. Each write is its own, so a
    /// failure of one address (a row that a client changed meanwhile) is logged with its id, and the run goes on; the
    /// next run tries it again.
    fn coverage(&mut self, data: &PackageData, ids: &dyn RowIds, count: &mut ReconcileCount) -> Result<(), DataError> {
        let (wanted, held) = self.wanted(data)?;
        let mut deleted = BTreeSet::new();
        let mut given = BTreeSet::new();
        for (key, address) in self.addresses.iter().filter(|(_, address)| address.rule) {
            let mailbox = address.mailbox.as_deref();
            if mailbox.is_some() && wanted.get(key).map(String::as_str) == mailbox {
                continue;
            }
            let is_held = mailbox.is_some_and(|mailbox| held.contains(&(mailbox.to_string(), key.1.clone())));
            if is_held {
                // A wanted address wins over a held row: the row moves to the mailbox that the coverage gives the name
                // to, in one write, so the address is never missing and the run after this one sees no clash.
                if let Some(owner) = wanted.get(key) {
                    let set = row_of(vec![("mailbox", Value::Text(owner.clone()))]);
                    match data.update(ADDRESSES, &address.id, set, address.version) {
                        Ok(_) => {
                            count.added += 1;
                            count.removed += 1;
                            given.insert(key.clone());
                        }
                        Err(error) => address_failed(&error, &address.id),
                    }
                }
                continue;
            }
            // A row of a mailbox that the coverage of the same domain still wants, under another name: the email name of
            // its user changed. The row stays as a `manual` address, so mail to the old name still arrives (spec 11.3).
            let renamed = wanted.iter().any(|((_, domain), wanted_box)| domain == &key.1 && Some(wanted_box.as_str()) == mailbox);
            if renamed {
                let set = row_of(vec![("source", Value::Text("manual".to_string()))]);
                match data.update(ADDRESSES, &address.id, set, address.version) {
                    Ok(_) => count.moved += 1,
                    Err(error) => address_failed(&error, &address.id),
                }
                continue;
            }
            match data.delete(ADDRESSES, &address.id, address.version) {
                Ok(()) => {
                    count.removed += 1;
                    deleted.insert(key.clone());
                }
                Err(error) => address_failed(&error, &address.id),
            }
        }
        for ((local, domain), mailbox) in &wanted {
            let key = (local.clone(), domain.clone());
            if given.contains(&key) {
                continue;
            }
            if let Some(held) = self.addresses.get(&key).filter(|_| !deleted.contains(&key)) {
                if held.mailbox.as_ref() != Some(mailbox) {
                    // Another row (a manual address, a group) holds the name: the user gets no address on that domain.
                    tracing::warn!(
                        event = "mail_address_taken",
                        code = "mail_address_taken",
                        id = held.id.as_str(),
                        "a coverage address is taken"
                    );
                }
                continue;
            }
            let row = row_of(vec![
                ("id", Value::Text(ids.new_id()?)),
                ("local_part", Value::Text(local.clone())),
                ("domain", Value::Text(domain.clone())),
                ("mailbox", Value::Text(mailbox.clone())),
                ("source", Value::Text("rule".to_string())),
            ]);
            match data.insert(ADDRESSES, row) {
                Ok(_) => count.added += 1,
                Err(error) => address_failed(&error, mailbox),
            }
        }
        Ok(())
    }

    /// The `rule` addresses that the coverage gives: (email name, domain id) to the personal mailbox of the user, for each
    /// user of mail (not a guest, not deleted) who has a profile with an email name and a personal mailbox. Also the held
    /// pairs (personal mailbox, domain id) whose `rule` rows stay as they are: for each user of mail whose profile has no
    /// email name or one that [`is_email_name`] refuses (logged with the id of the profile, never the name), each domain
    /// whose coverage still has the user. A guest or a deleted user is in neither, so its `rule` rows go.
    fn wanted(&self, data: &PackageData) -> Result<Wanted, DataError> {
        let domains: Vec<(String, String)> = find_all(data, DOMAINS, every_row())?
            .iter()
            .filter_map(|row| Some((text(row, "id")?.to_string(), text(row, "coverage")?.to_string())))
            .collect();
        let mut groups_of_domain: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in find_all(data, DOMAIN_GROUPS, every_row())? {
            if let (Some(domain), Some(group)) = (text(&row, "domain"), text(&row, "group_id")) {
                groups_of_domain.entry(domain.to_string()).or_default().push(group.to_string());
            }
        }
        let groups: Vec<String> = groups_of_domain.values().flatten().cloned().collect::<BTreeSet<_>>().into_iter().collect();
        let in_groups = group_users(data, &groups)?;
        let mut wanted = BTreeMap::new();
        let mut held = BTreeSet::new();
        for user in self.users.iter().filter(|user| user.mail) {
            let Some(mailbox) = self.personal.get(&user.id) else { continue };
            let Some(profile) = self.profiles.get(&user.id) else { continue };
            let name = match &profile.email_name {
                Some(name) if is_email_name(name) => Some(name.clone()),
                Some(_) => {
                    tracing::warn!(
                        event = "mail_email_name_invalid",
                        code = "mail_email_name_invalid",
                        id = profile.id.as_str(),
                        "the email name of a profile gets no address"
                    );
                    None
                }
                // The profile step failed for this user and logged it: its addresses stay until a run names it.
                None => None,
            };
            for (domain, coverage) in &domains {
                let covered = match coverage.as_str() {
                    "everyone" => true,
                    "groups" => groups_of_domain
                        .get(domain)
                        .into_iter()
                        .flatten()
                        .any(|group| in_groups.get(group).is_some_and(|users| users.contains(&user.id))),
                    _ => false,
                };
                // A held row stays only on a domain whose coverage still has the user: on another domain it would be a
                // grant that the coverage no longer gives.
                match (&name, covered) {
                    (Some(name), true) => {
                        wanted.insert((name.clone(), domain.clone()), mailbox.clone());
                    }
                    (None, true) => {
                        held.insert((mailbox.clone(), domain.clone()));
                    }
                    (_, false) => {}
                }
            }
        }
        Ok((wanted, held))
    }

    /// True when `name` is the email name of the profile of another user than `user`, or the local part of an address that
    /// holds it ([`World::holding`]) of another mailbox than `mailbox` (the personal mailbox of `user`, when it has one).
    fn taken_by_other(&self, name: &str, user: &str, mailbox: Option<&str>) -> bool {
        let profile = self.profiles.iter().any(|(owner, profile)| owner != user && profile.email_name.as_deref() == Some(name));
        let address =
            self.holding().any(|((local, _), address)| local == name && (mailbox.is_none() || address.mailbox.as_deref() != mailbox));
        profile || address
    }
}

/// The `rule` addresses that the coverage wants, by (local part, domain id), to their mailbox; and the (mailbox, domain
/// id) pairs whose `rule` rows stay as they are.
type Wanted = (BTreeMap<(String, String), String>, BTreeSet<(String, String)>);

/// The `warn` line of an address write that failed: its code and the id of the row (or of its mailbox), no address.
fn address_failed(error: &DataError, id: &str) {
    tracing::warn!(event = "mail_coverage_failed", code = error.code(), id, "a coverage address write failed");
}

/// Logs each shared mailbox with no owner (ruling 10): one `warn` line `mail_shared_no_owner` with the id of the mailbox,
/// for each run. An owner is an `owner` member row of a group, or of a user of mail (not a guest, not deleted). The
/// owner row of a deleted user stays (core spec 6a), and it counts neither here nor for the last-owner guard of the
/// rules, so the last live owner cannot step down and this line names a mailbox whose only owners were deleted. A
/// guest's owner row still counts for the last-owner guard of the rules, so a mailbox can have only guest owners: this
/// line then tells a manager to act. The users of a group are not read: a group row counts as an owner.
fn shared_with_no_owner(data: &PackageData) -> Result<(), DataError> {
    let rows = find_all(data, MEMBERS, eq("role", MemberRole::Owner.as_str()))?;
    let users: Vec<String> = rows.iter().filter_map(|row| text(row, "user")).map(str::to_string).collect();
    let out: BTreeSet<String> = find_in(data, USERS, "id", &users)?
        .iter()
        .filter(|row| no_mail_user(row))
        .filter_map(|row| text(row, "id"))
        .map(str::to_string)
        .collect();
    let owned: BTreeSet<String> = rows
        .iter()
        .filter(|row| text(row, "user").is_none_or(|user| !out.contains(user)))
        .filter_map(|row| text(row, "mailbox"))
        .map(str::to_string)
        .collect();
    for mailbox in find_all(data, MAILBOXES, eq("kind", "shared"))? {
        let Some(id) = text(&mailbox, "id") else { continue };
        if !owned.contains(id) {
            tracing::warn!(event = "mail_shared_no_owner", code = "mail_shared_no_owner", id, "a shared mailbox has no owner");
        }
    }
    Ok(())
}

/// Makes the six special folders of each mailbox that does not have them all, personal and shared (task S5): a new
/// shared mailbox gets them at the next run. A mailbox that fails is logged with its id, and the step goes on.
fn specials(data: &PackageData, ids: &dyn RowIds) -> Result<(), DataError> {
    let mut held: BTreeMap<String, usize> = BTreeMap::new();
    for folder in find_all(data, FOLDERS, Expr::Not(Box::new(Expr::IsNull(field("special")))))? {
        if let Some(mailbox) = text(&folder, "mailbox") {
            *held.entry(mailbox.to_string()).or_default() += 1;
        }
    }
    for mailbox in find_all(data, MAILBOXES, every_row())? {
        let Some(id) = text(&mailbox, "id") else { continue };
        if held.get(id).copied().unwrap_or(0) >= SpecialFolder::ALL.len() {
            continue;
        }
        if let Err(error) = ensure_special(data, ids, id) {
            tracing::warn!(event = "mail_specials_failed", code = error.code(), id, "the special folders of a mailbox failed");
        }
    }
    Ok(())
}

/// A draft that the sweep read: its id, its mailbox, its author and its `_version`.
struct Draft {
    id: String,
    mailbox: String,
    author: Option<String>,
    version: i64,
}

/// The writers of `mailbox`: each user with the role `owner` or `member`, by a direct row or by a group, who is not a
/// guest and is not deleted ([`mailbox_users`]).
fn writers_of(data: &PackageData, mailbox: &str) -> Result<BTreeSet<String>, DataError> {
    Ok(mailbox_users(data, mailbox)?
        .into_iter()
        .filter(|(_, role)| matches!(role, MemberRole::Owner | MemberRole::Member))
        .map(|(user, _)| user)
        .collect())
}

/// The sweep of orphan drafts (task S5; ruling F3 of the S2 review): it deletes each draft whose author is not a writer
/// (an `owner` or a `member`, not a guest, not deleted) of its mailbox, and each draft with no author (`sent_by` null:
/// the row of the user was purged). The read rules already hide such a draft from everyone; the sweep frees its quota. It deletes through
/// [`delete_draft`], so the counters go down in the same write. It gives the number of drafts that it deleted. Only a
/// `Start` or an `Hourly` run sweeps (see [`reconcile`]).
///
/// Security T-S5: only a row whose `direction` is `draft` is deleted. The read filters on it, each row is checked again,
/// and [`delete_draft`] refuses a row that is no longer a draft or that changed after the read. The writers of the
/// mailbox are read once for each mailbox, and again just before each delete, so an author who became a writer again
/// meanwhile keeps the draft. A draft that fails is logged with its id, and the sweep goes on.
///
/// `data` is the `system()` handle of the run: the deletes are derived from the member rows, which were already
/// validated, and no user acts, so no user rule applies.
fn sweep_drafts(data: &PackageData, gate: &ReconcileGate) -> Result<usize, DataError> {
    #[cfg(not(feature = "test-support"))]
    let _ = gate;
    let draft = Direction::Draft.as_str();
    let mut drafts = Vec::new();
    each_page(data, MESSAGES, &eq("direction", draft), MESSAGE_READ, &mut |page| {
        for message in &page {
            if text(message, "direction") != Some(draft) {
                continue;
            }
            if let (Some(id), Some(mailbox), Some(version)) = (text(message, "id"), text(message, "mailbox"), int(message, "_version")) {
                let author = text(message, "sent_by").map(str::to_string);
                drafts.push(Draft { id: id.to_string(), mailbox: mailbox.to_string(), author, version });
            }
        }
        Ok(true)
    })?;
    let mut writers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut deleted = 0;
    for draft in drafts {
        if !writers.contains_key(&draft.mailbox) {
            writers.insert(draft.mailbox.clone(), writers_of(data, &draft.mailbox)?);
        }
        let is_writer = |author: &String| writers.get(&draft.mailbox).is_some_and(|users| users.contains(author));
        if draft.author.as_ref().is_some_and(is_writer) {
            continue;
        }
        #[cfg(feature = "test-support")]
        if let Some(hook) = gate.sweep_hook() {
            hook(&draft.id);
        }
        // The member rows can change after the first read (a remove and a re-add): the delete needs a writer set that is
        // read now.
        let now = writers_of(data, &draft.mailbox)?;
        if draft.author.as_ref().is_some_and(|author| now.contains(author)) {
            writers.insert(draft.mailbox.clone(), now);
            continue;
        }
        match delete_draft(data, &draft.id, draft.version) {
            Ok(()) => deleted += 1,
            // Another writer deleted it first: nothing is left to do.
            Err(StoreError::Data(DataError::NotFound)) => {}
            // It changed after the read: the next sweep reads it again. The line shows a draft that changes at each sweep.
            Err(StoreError::DraftChanged) => {
                tracing::info!(event = "mail_draft_sweep_changed", id = draft.id.as_str(), "an orphan draft changed before its delete");
            }
            Err(error) => {
                tracing::warn!(event = "mail_draft_sweep_failed", code = %error, id = draft.id.as_str(), "an orphan draft was not deleted");
            }
        }
    }
    Ok(deleted)
}

/// Computes `used_bytes` and `message_count` of each mailbox again from its messages, and writes the ones that differ with
/// the `_version` that was read; a mailbox that changed meanwhile is read and counted again, at most [`MAX_RETRIES`]
/// times. It gives the number of mailboxes that it corrected. A mailbox that fails is logged with its id.
fn counters(data: &PackageData) -> Result<usize, DataError> {
    let mut corrected = 0;
    for mailbox in find_all(data, MAILBOXES, every_row())? {
        let Some(id) = text(&mailbox, "id") else { continue };
        match counters_of(data, id) {
            Ok(true) => corrected += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(event = "mail_counters_failed", code = error.code(), id, "the counters of a mailbox failed"),
        }
    }
    Ok(corrected)
}

/// The counters of `mailbox` (see [`counters`]); `true` when it wrote them.
fn counters_of(data: &PackageData, mailbox: &str) -> Result<bool, DataError> {
    for _ in 0..MAX_RETRIES {
        let Some(row) = data.get(MAILBOXES, mailbox)? else { return Ok(false) };
        let (mut bytes, mut messages) = (0_i64, 0_i64);
        each_page(data, MESSAGES, &eq("mailbox", mailbox), MESSAGE_READ, &mut |page| {
            for message in &page {
                bytes = bytes.saturating_add(int(message, "size").unwrap_or(0));
                messages = messages.saturating_add(1);
            }
            Ok(true)
        })?;
        if int(&row, "used_bytes") == Some(bytes) && int(&row, "message_count") == Some(messages) {
            return Ok(false);
        }
        let set = row_of(vec![("used_bytes", Value::Int(bytes)), ("message_count", Value::Int(messages))]);
        match data.update(MAILBOXES, mailbox, set, version_of(&row)?) {
            Ok(_) => return Ok(true),
            Err(DataError::Stale) => {}
            Err(error) => return Err(error),
        }
    }
    Err(DataError::Stale)
}
