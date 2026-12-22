//! The reconciler (spec 11.3 and 20.4; plan rulings 10, 11, 28 and 29): it makes the profile and the personal mailbox of
//! each user who is not a guest, it makes and removes the `rule` addresses of the coverage of each domain, it keeps the
//! old address of a user whose `email_name` changed as a `manual` address, and it logs each shared mailbox with no owner.
//! At the route `POST /api/mailproto/reconcile` it also computes the counters of each mailbox again.
//!
//! At most one run is in progress for an instance at one time. A request that comes during a run waits for one more run,
//! which starts after the run in progress ends; each request that comes during that same run waits for that run too, so
//! many requests during one run give one more run, not one each (security T9).
//!
//! Each write is a `system()` write. The rows that the reconciler writes are derived from rows that were already
//! validated: the users (the core collection), the profiles, the domains, their groups and the core group members. A
//! `manual` row is never removed or changed (spec 11.3), except that the reconciler itself turns an old `rule` row into a
//! `manual` row when the `email_name` of its user changed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ferrobase_data::Value;
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};
use ferrobase_packages::rust_package::PackageError;
use tokio::sync::{Mutex, watch};

use crate::folders::ensure_special;
use crate::ids::{ClockIds, RowIds};
use crate::instance::MailInstance;
use crate::members::group_users;
use crate::model::MemberRole;
use crate::rows::{
    ADDRESSES, DOMAIN_GROUPS, DOMAINS, MAILBOXES, MEMBERS, MESSAGES, PROFILES, USERS, each_page, eq, every_row, find_all, int, text,
};
use crate::store::deliver::{MAX_RETRIES, row_of, version_of};

/// Why a run starts. Each reason runs the same steps; only [`ReconcileReason::Route`] computes the counters of each
/// mailbox again.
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
}

/// The highest number that [`email_name`] appends to a taken name: past it the user gets no profile.
pub const MAX_NAME_SUFFIX: usize = 1000;

/// The local parts that a profile never gets: they get the mail of the domain (the catch-all) or of its admins.
const RESERVED_NAMES: [&str; 3] = ["*", "postmaster", "abuse"];

/// The core role of a guest.
const GUEST: &str = "guest";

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

/// The run state of an instance (a field of [`MailInstance`]): see the module text.
pub struct ReconcileGate {
    /// Held during a run. `covered` is the last request number that a run which started after it covers.
    runs: Arc<Mutex<Covered>>,
    /// The number of requests so far.
    requested: watch::Sender<u64>,
    /// A test seam (feature `test-support`): it runs at the start of each run, on the blocking thread of the run.
    #[cfg(feature = "test-support")]
    hook: std::sync::Mutex<Option<Hook>>,
}

/// The test seam of a run.
#[cfg(feature = "test-support")]
type Hook = Arc<dyn Fn() + Send + Sync>;

/// The last run that ended: the last request number that it covers, and its answer.
#[derive(Default)]
struct Covered {
    through: u64,
    last: Option<Result<ReconcileCount, PackageError>>,
}

impl Default for ReconcileGate {
    fn default() -> ReconcileGate {
        let (requested, _) = watch::channel(0);
        ReconcileGate {
            runs: Arc::default(),
            requested,
            #[cfg(feature = "test-support")]
            hook: std::sync::Mutex::new(None),
        }
    }
}

impl std::fmt::Debug for ReconcileGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReconcileGate").finish_non_exhaustive()
    }
}

impl ReconcileGate {
    /// Sets the test seam (feature `test-support`): `hook` runs at the start of each later run.
    #[cfg(feature = "test-support")]
    pub fn set_hook(&self, hook: Hook) {
        *self.hook.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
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
    });
    let mut covered = Arc::clone(&gate.runs).lock_owned().await;
    if covered.through >= ticket
        && let Some(last) = &covered.last
    {
        return last.clone();
    }
    let through = *gate.requested.borrow();
    let instance = Arc::clone(inst);
    // The run is a task of its own, which holds the run lock: when the caller stops waiting, the run still ends, and no
    // second run starts before it ends.
    let run = ferrobase_spawn::spawn(async move {
        let blocking = Arc::clone(&instance);
        let answer = match ferrobase_spawn::spawn_blocking(move || run_blocking(&blocking, &reason)).await {
            Ok(answer) => answer,
            Err(_) => Err(PackageError { code: "mail_reconcile_failed", message: "the run ended with a panic".to_string() }),
        };
        covered.through = through;
        covered.last = Some(answer.clone());
        answer
    });
    run.await.unwrap_or_else(|_| Err(PackageError { code: "mail_reconcile_failed", message: "the run ended with a panic".to_string() }))
}

/// Blocking. One run of the reconciler.
fn run_blocking(inst: &MailInstance, reason: &ReconcileReason) -> Result<ReconcileCount, PackageError> {
    #[cfg(feature = "test-support")]
    if let Some(hook) = inst.reconcile.hook() {
        hook();
    }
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
    world.coverage(&data, &ids, &mut count).map_err(failed)?;
    shared_with_no_owner(&data).map_err(failed)?;
    if *reason == ReconcileReason::Route {
        count.counters = counters(&data).map_err(failed)?;
    }
    Ok(count)
}

/// A user of the `users` collection.
struct UserInfo {
    id: String,
    guest: bool,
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
                    guest: text(row, "role") == Some(GUEST),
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

    /// The names that a new profile cannot take: the email name of each profile and the local part of each address.
    fn taken(&self) -> BTreeSet<String> {
        let names = self.profiles.values().filter_map(|profile| profile.email_name.clone());
        names.chain(self.addresses.keys().map(|(local, _)| local.clone())).collect()
    }

    /// Makes the profile and the personal mailbox of each user who is not a guest and has none. A failure of one user is
    /// logged with its id, and the run goes on.
    fn profiles(&mut self, data: &PackageData, ids: &dyn RowIds, count: &mut ReconcileCount) {
        let users: Vec<usize> = (0..self.users.len()).filter(|index| !self.users[*index].guest).collect();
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
    /// `owner` member row and the six special folders.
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
        if has_profile && mailbox.is_some() {
            return Ok(());
        }
        let name = match self.profiles.get(&user_id).and_then(|profile| profile.email_name.clone()) {
            Some(name) => name,
            None => email_name(user.email.as_deref(), user.username.as_deref(), &|name| taken.contains(name))
                .map_err(|_| "mail_no_free_name".to_string())?,
        };
        let mut ops = Vec::new();
        let mailbox = match mailbox {
            Some(mailbox) => mailbox,
            None => {
                let mailbox = ids.new_id().map_err(code)?;
                ops.push(DataOp::Insert {
                    collection: MAILBOXES.to_string(),
                    row: row_of(vec![
                        ("id", Value::Text(mailbox.clone())),
                        ("kind", Value::Text("personal".to_string())),
                        ("owner", Value::Text(user_id.clone())),
                        ("name", Value::Text(name.clone())),
                        ("display_name", user.name.clone().map_or(Value::Null, Value::Text)),
                    ]),
                });
                ops.push(DataOp::Insert {
                    collection: MEMBERS.to_string(),
                    row: row_of(vec![
                        ("id", Value::Text(ids.new_id().map_err(code)?)),
                        ("mailbox", Value::Text(mailbox.clone())),
                        ("user", Value::Text(user_id.clone())),
                        ("role", Value::Text(MemberRole::Owner.as_str().to_string())),
                    ]),
                });
                mailbox
            }
        };
        let new_profile = !has_profile;
        if let Some(profile) = self.profiles.get(&user_id) {
            ops.push(DataOp::Update {
                collection: PROFILES.to_string(),
                id: profile.id.clone(),
                set: row_of(vec![("inbox", Value::Text(mailbox.clone()))]),
                version: profile.version,
            });
        } else {
            ops.push(DataOp::Insert {
                collection: PROFILES.to_string(),
                row: row_of(vec![
                    ("id", Value::Text(ids.new_id().map_err(code)?)),
                    ("user", Value::Text(user_id.clone())),
                    ("email_name", Value::Text(name.clone())),
                    ("inbox", Value::Text(mailbox.clone())),
                ]),
            });
        }
        let new_mailbox = !self.personal.contains_key(&user_id);
        let written = data.batch(ops).map_err(code)?;
        if new_profile {
            let profile_id = written.last().and_then(|row| text(row, "id")).unwrap_or_default().to_string();
            let version = written.last().and_then(|row| int(row, "_version"));
            taken.insert(name.clone());
            self.profiles.insert(user_id.clone(), Profile { id: profile_id, email_name: Some(name), version });
            count.profiles += 1;
        }
        if new_mailbox {
            self.personal.insert(user_id.clone(), mailbox.clone());
            count.mailboxes += 1;
        }
        ensure_special(data, ids, &user_id, &mailbox).map_err(code)?;
        Ok(())
    }

    /// The `rule` addresses of the coverage of each domain (spec 11.3): see the module text. Each write is its own, so a
    /// failure of one address (a row that a client changed meanwhile) is logged with its id, and the run goes on; the
    /// next run tries it again.
    fn coverage(&mut self, data: &PackageData, ids: &dyn RowIds, count: &mut ReconcileCount) -> Result<(), DataError> {
        let wanted = self.wanted(data)?;
        let mut deleted = BTreeSet::new();
        for (key, address) in self.addresses.iter().filter(|(_, address)| address.rule) {
            let mailbox = address.mailbox.as_deref();
            if mailbox.is_some() && wanted.get(key).map(String::as_str) == mailbox {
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
    /// user who is not a guest and has a profile with an email name and a personal mailbox.
    fn wanted(&self, data: &PackageData) -> Result<BTreeMap<(String, String), String>, DataError> {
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
        for user in self.users.iter().filter(|user| !user.guest) {
            let Some(name) = self.profiles.get(&user.id).and_then(|profile| profile.email_name.clone()) else { continue };
            let Some(mailbox) = self.personal.get(&user.id) else { continue };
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
                if covered {
                    wanted.insert((name.clone(), domain.clone()), mailbox.clone());
                }
            }
        }
        Ok(wanted)
    }
}

/// The `warn` line of an address write that failed: its code and the id of the row (or of its mailbox), no address.
fn address_failed(error: &DataError, id: &str) {
    tracing::warn!(event = "mail_coverage_failed", code = error.code(), id, "a coverage address write failed");
}

/// Logs each shared mailbox with no `owner` member row (ruling 10): one `warn` line `mail_shared_no_owner` with the id of
/// the mailbox, for each run. A cascade from a deleted user can remove the last owner row.
fn shared_with_no_owner(data: &PackageData) -> Result<(), DataError> {
    let owned: BTreeSet<String> = find_all(data, MEMBERS, eq("role", MemberRole::Owner.as_str()))?
        .iter()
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
