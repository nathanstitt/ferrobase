//! The lock table of the package (spec 13.4; RFC 4918 sections 6, 7, 9.10 and 9.11; plan ruling 14) and the lock check
//! of each write.
//!
//! A lock is on a lock path: the path of the resource below the root that the client used, percent-encoded, with no `/`
//! at the end (`/files/<user>/<entry>/<name>/…`, [`lock_path`]); so each alias of the tree finds the same locks. A lock of
//! a row also holds the `<entry>:<row id>` key of the row: the paths of one row differ for each user (a shared root is
//! a root of the user that it is shared with), and the key makes a lock bind the row at each of its paths. The caller
//! of a check gives the row keys of the folders above a target, read at the time of the check (fix round 1, I1), so a
//! lock of depth infinity binds each row below it at each path. Each lock keeps the chain of the row keys above its own
//! root, read at LOCK time (fix round 3, N4), so a deep target finds the locks below it with no read; the MOVEs and
//! DELETEs of `dav` keep the chains in step ([`LockTable::moved`]). A web write does not see locks (spec 13.4), so a web
//! MOVE of a folder above a lock is not in its chain until the lock ends.
//!
//! The table is a field of the package instance (spec 7.4), behind one `std` mutex that no call holds across an await.
//! A restart loses each lock (owner decision 3). The times are milliseconds of the clock of the state (plan ruling 14);
//! a lock whose time is over is gone at the next call.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::auth::server_error;
use crate::error::{DavError, Precondition};
use crate::if_header::{Condition, IfHeader, Test};
use crate::path::{DavPath, Href, Root};

/// The scope of a write lock (RFC 4918 section 6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockScope {
    /// No other lock can cover the resource.
    Exclusive,
    /// Other shared locks can cover the resource.
    Shared,
}

/// The depth of a lock (RFC 4918 section 9.10.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockDepth {
    /// The resource only.
    Zero,
    /// The resource and each resource below it.
    Infinity,
}

/// A resource of a lock, of a lock check or of a write: its lock path, the key of its row, and whether the write also
/// changes each resource below it (a DELETE or a MOVE of a folder, or the folder at the target of an `Overwrite`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockTarget {
    /// The lock path ([`lock_path`]).
    pub path: String,
    /// The `<entry>:<row id>` key of the row; `None` for a resource with no row (the root folder of an entry, a name
    /// that does not exist).
    pub row: Option<String>,
    /// True when the write also changes each resource below the path.
    pub deep: bool,
    /// The row keys of each folder above the resource, the nearest first, up to the root key of the entry, read at the
    /// time of the check. A lock of depth infinity on one of them covers the resource at each of its paths. A new lock
    /// keeps them as its chain.
    pub ancestors: Vec<String>,
}

impl LockTarget {
    /// The resource at the lock path `path`, with no row.
    #[must_use]
    pub fn at(path: &str) -> LockTarget {
        LockTarget { path: path.to_string(), row: None, deep: false, ancestors: Vec::new() }
    }

    /// The same resource with the row keys of the folders above it.
    #[must_use]
    pub fn with_ancestors(self, ancestors: Vec<String>) -> LockTarget {
        LockTarget { ancestors, ..self }
    }

    /// The same resource with the row key `row`.
    #[must_use]
    pub fn with_row(self, row: &str) -> LockTarget {
        LockTarget { row: Some(row.to_string()), ..self }
    }

    /// The same resource with each resource below it.
    #[must_use]
    pub fn deep(self) -> LockTarget {
        LockTarget { deep: true, ..self }
    }
}

/// The lock path of `path` (see the module text): its href below an empty root, with no `/` at the end.
#[must_use]
pub fn lock_path(path: &DavPath) -> String {
    let href = Href::of(&Root(String::new()), path);
    href.strip_suffix('/').map_or_else(|| href.clone(), str::to_string)
}

/// One write lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    /// The lock token: `urn:uuid:<uuid v4>`.
    pub token: String,
    /// The lock path of the lock root.
    pub path: String,
    /// The row key of the lock root, when it has a row.
    pub row: Option<String>,
    /// The id of the user who holds the lock: only that user can submit its token (RFC 4918 section 6.4).
    pub user: String,
    /// The scope.
    pub scope: LockScope,
    /// The depth.
    pub depth: LockDepth,
    /// The `DAV:owner` XML that the client gave, as the XML reader wrote it back.
    pub owner: Option<String>,
    /// The time in milliseconds when the lock ends.
    pub expires_at: i64,
    /// The row keys of the folders above the lock root, the nearest first, up to the root key (fix round 3, N4): read
    /// at LOCK time and kept in step by the MOVEs and DELETEs of `dav`. A deep target finds the locks below it here,
    /// with no read.
    pub chain: Vec<String>,
}

/// A request of a new lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockRequest {
    /// The lock root.
    pub target: LockTarget,
    /// The id of the user.
    pub user: String,
    /// The scope.
    pub scope: LockScope,
    /// The depth.
    pub depth: LockDepth,
    /// The `DAV:owner` XML.
    pub owner: Option<String>,
    /// The time that the client asks for; `None` for `Infinite` or no `Timeout` header.
    pub timeout: Option<Duration>,
}

/// True when the lock path `child` lies below the lock path `parent`.
fn below(child: &str, parent: &str) -> bool {
    child.strip_prefix(parent).is_some_and(|rest| rest.starts_with('/'))
}

/// True when `lock` covers `target`: the lock is on the path, or on a folder above it with depth infinity, or (for a deep
/// target) on a path below it, or on the row of the target at another path; or a lock of depth infinity on a row above
/// the target; or (for a deep target) a lock whose chain holds the target row.
fn covers(lock: &Lock, target: &LockTarget) -> bool {
    let row_in = |rows: &[String]| lock.row.as_ref().is_some_and(|row| rows.contains(row));
    lock.path == target.path
        || (lock.depth == LockDepth::Infinity && below(&target.path, &lock.path))
        || (target.deep && below(&lock.path, &target.path))
        || (lock.row.is_some() && lock.row == target.row)
        || (lock.depth == LockDepth::Infinity && row_in(&target.ancestors))
        || (target.deep && target.row.as_ref().is_some_and(|row| lock.chain.contains(row)))
}

/// True when `lock` covers `target` itself (its `deep` not read): the locks that a condition of the `If` header about
/// the resource can name (RFC 4918 section 10.4).
fn covers_itself(lock: &Lock, target: &LockTarget) -> bool {
    covers(lock, &LockTarget { deep: false, ..target.clone() })
}

/// A new lock token from 16 random bytes of the system (a UUID of version 4, RFC 9562).
fn new_token() -> Result<String, DavError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| {
        tracing::error!(event = "dav_random_failed", "the system gave no random bytes for a lock token");
        server_error()
    })?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut token = String::from("urn:uuid:");
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            token.push('-');
        }
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}

/// 423 `DAV:no-conflicting-lock` (RFC 4918 section 9.10.6).
fn conflict() -> DavError {
    DavError::Status { status: 423, precondition: Some(Precondition::dav("no-conflicting-lock")), code: "dav_lock_conflict" }
}

/// 409 `DAV:lock-token-matches-request-uri` (RFC 4918 section 9.11.1).
fn token_mismatch() -> DavError {
    DavError::Status {
        status: 409,
        precondition: Some(Precondition::dav("lock-token-matches-request-uri")),
        code: "dav_lock_token_mismatch",
    }
}

/// 412 with no precondition element: a failed `If` header (spec 20.1).
fn precondition_failed() -> DavError {
    DavError::Status { status: 412, precondition: None, code: "precondition_failed" }
}

/// The locks of one package instance (spec 7.4: a field of the state, not a process-wide value), by token.
#[derive(Debug)]
pub struct LockTable {
    locks: Mutex<BTreeMap<String, Lock>>,
    max: usize,
    per_user: usize,
    max_duration: Duration,
}

impl LockTable {
    /// An empty table that holds at most `max` locks, each for at most `max_duration`; one user may hold all of them
    /// until [`LockTable::with_per_user`] sets a bound.
    #[must_use]
    pub fn new(max: usize, max_duration: Duration) -> LockTable {
        LockTable { locks: Mutex::new(BTreeMap::new()), max, per_user: max, max_duration }
    }

    /// The same table where one user holds at most `per_user` live locks (`pkg.dav.maxLocksPerUser`).
    #[must_use]
    pub fn with_per_user(self, per_user: usize) -> LockTable {
        LockTable { per_user, ..self }
    }

    /// The most live locks of one user.
    #[must_use]
    pub fn per_user(&self) -> usize {
        self.per_user
    }

    /// The most locks at one time (`pkg.dav.maxLocks`).
    #[must_use]
    pub fn max(&self) -> usize {
        self.max
    }

    /// The longest lock timeout (`pkg.dav.lockMaxDuration`).
    #[must_use]
    pub fn max_duration(&self) -> Duration {
        self.max_duration
    }

    /// Runs `work` on the live locks at `now`: the locks whose time is over are removed first. The mutex is held only for
    /// `work`, which does not wait.
    fn with_live<T>(&self, now: i64, work: impl FnOnce(&mut BTreeMap<String, Lock>) -> T) -> T {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, lock| lock.expires_at > now);
        work(&mut locks)
    }

    /// The end of a lock that starts at `now` with the asked `timeout`: at most `lockMaxDuration` (also for `Infinite`
    /// and for no header), at least one second.
    fn expiry(&self, now: i64, timeout: Option<Duration>) -> i64 {
        let duration = timeout.map_or(self.max_duration, |asked| asked.min(self.max_duration)).max(Duration::from_secs(1));
        now.saturating_add(i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
    }

    /// 423 `no-conflicting-lock` when a live lock conflicts with `request` at `now`: a lock that covers its root (or, for
    /// depth infinity, a resource below it), where one of the two is exclusive.
    ///
    /// It also checks the places of the user and of the table, so a new name gets no row for a lock that cannot be made.
    ///
    /// # Errors
    /// 423 as above; 503 `dav_user_locks_full` and `dav_locks_full` as for [`LockTable::lock`].
    pub fn can_lock(&self, now: i64, request: &LockRequest) -> Result<(), DavError> {
        self.with_live(now, |locks| self.admit(locks, request))
    }

    /// The checks of a new lock on the live `locks`: a conflict (423), the places of the user (503
    /// `dav_user_locks_full`) and of the table (503 `dav_locks_full`).
    fn admit(&self, locks: &BTreeMap<String, Lock>, request: &LockRequest) -> Result<(), DavError> {
        conflicts(locks, request)?;
        if locks.len() >= self.max {
            tracing::warn!(event = "dav_locks_full", max = self.max, "the lock table is full");
            return Err(DavError::Status { status: 503, precondition: None, code: "dav_locks_full" });
        }
        if locks.values().filter(|lock| lock.user == request.user).count() >= self.per_user {
            tracing::warn!(event = "dav_user_locks_full", user = %request.user, max = self.per_user, "a user holds the most locks");
            return Err(DavError::Status { status: 503, precondition: None, code: "dav_user_locks_full" });
        }
        Ok(())
    }

    /// The live locks at `now` that hold a row key: the locks that a check by row ancestry can need.
    #[must_use]
    pub fn row_locks(&self, now: i64) -> Vec<Lock> {
        self.with_live(now, |locks| locks.values().filter(|lock| lock.row.is_some()).cloned().collect())
    }

    /// A new lock of `request` at `now` (RFC 4918 section 9.10).
    ///
    /// # Errors
    /// 423 `no-conflicting-lock` for a conflict ([`LockTable::can_lock`]); 503 `dav_user_locks_full` when the user holds
    /// `maxLocksPerUser` live locks; 503 `dav_locks_full` when the table holds `maxLocks` live locks; 500 when the system
    /// gives no random bytes for the token.
    pub fn lock(&self, now: i64, request: LockRequest) -> Result<Lock, DavError> {
        let token = new_token()?;
        let expires_at = self.expiry(now, request.timeout);
        self.with_live(now, |locks| {
            self.admit(locks, &request)?;
            let lock = Lock {
                token: token.clone(),
                path: request.target.path,
                row: request.target.row,
                user: request.user,
                scope: request.scope,
                depth: request.depth,
                owner: request.owner,
                expires_at,
                chain: request.target.ancestors,
            };
            locks.insert(token, lock.clone());
            Ok(lock)
        })
    }

    /// A refresh of the lock `token` of `user` that covers `target` (RFC 4918 section 9.10.2): its time starts again
    /// from `now`.
    ///
    /// # Errors
    /// 412 when no live lock of the user with that token covers the target.
    pub fn refresh(&self, now: i64, target: &LockTarget, user: &str, token: &str, timeout: Option<Duration>) -> Result<Lock, DavError> {
        let expires_at = self.expiry(now, timeout);
        self.with_live(now, |locks| {
            let lock = locks.get_mut(token).filter(|lock| lock.user == user && covers(lock, target)).ok_or_else(precondition_failed)?;
            lock.expires_at = expires_at;
            Ok(lock.clone())
        })
    }

    /// The removal of the lock `token` (RFC 4918 section 9.11): `target` must be in its scope and `user` must hold it.
    ///
    /// # Errors
    /// 409 `lock-token-matches-request-uri` for a token of no live lock or a lock whose scope does not hold the target;
    /// 403 `dav_lock_not_owned` for a lock of another user.
    pub fn unlock(&self, now: i64, target: &LockTarget, user: &str, token: &str) -> Result<(), DavError> {
        self.with_live(now, |locks| {
            let lock = locks.get(token).filter(|lock| covers(lock, &LockTarget { deep: false, ..target.clone() }));
            let Some(lock) = lock else { return Err(token_mismatch()) };
            if lock.user != user {
                return Err(DavError::Status { status: 403, precondition: None, code: "dav_lock_not_owned" });
            }
            locks.remove(token);
            Ok(())
        })
    }

    /// The live locks at `now` that cover `target` (its `deep` is not read): the locks on it, the locks of depth infinity
    /// on each folder above it, and the locks of its row at another path; by lock path, then token.
    #[must_use]
    pub fn locks_on(&self, now: i64, target: &LockTarget) -> Vec<Lock> {
        let target = LockTarget { deep: false, ..target.clone() };
        let mut found: Vec<Lock> = self.with_live(now, |locks| locks.values().filter(|lock| covers(lock, &target)).cloned().collect());
        found.sort_by(|a, b| (&a.path, &a.token).cmp(&(&b.path, &b.token)));
        found
    }

    /// The live locks at `now` (a copy).
    fn live(&self, now: i64) -> Vec<Lock> {
        self.with_live(now, |locks| locks.values().cloned().collect())
    }

    /// After a MOVE (with its target `to`) or a DELETE (`to` is `None`) of `from`, for each lock of the table (at most
    /// `maxLocks`):
    /// - A lock at `from` or on its row is dropped (RFC 4918 section 9.9.4: a lock does not move with its resource).
    /// - DELETE: each lock below `from` (by path, or by a chain that holds the row of `from`) is dropped too.
    /// - MOVE (fix round 3, N4): each lock below `from` stays with its row. A path below `from` gets the path of `to` in
    ///   its place, and a chain that holds the row of `from` gets the rows above `to` after it. Each lock at the path of
    ///   `to` stays, and from now on binds the row of `to` (the moved row joins the lock of the target).
    pub fn moved(&self, from: &LockTarget, to: Option<&LockTarget>) {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        let holds_from = |lock: &Lock| from.row.as_ref().is_some_and(|row| lock.chain.contains(row));
        locks.retain(|_, lock| {
            let at = lock.path == from.path || (from.row.is_some() && lock.row == from.row);
            let under = below(&lock.path, &from.path) || holds_from(lock);
            !(at || (to.is_none() && under))
        });
        let Some(to) = to else { return };
        for lock in locks.values_mut() {
            if lock.path == to.path {
                lock.row.clone_from(&to.row);
            }
            if let Some(rest) = lock.path.strip_prefix(&from.path).filter(|rest| rest.starts_with('/')) {
                lock.path = format!("{}{rest}", to.path);
            }
            let at_from = from.row.as_ref().and_then(|row| lock.chain.iter().position(|key| key == row));
            if let Some(index) = at_from {
                lock.chain.truncate(index + 1);
                lock.chain.extend(to.ancestors.iter().cloned());
            }
        }
    }
}

/// 423 `no-conflicting-lock` when a lock of `locks` conflicts with `request`.
fn conflicts(locks: &BTreeMap<String, Lock>, request: &LockRequest) -> Result<(), DavError> {
    let target = LockTarget { deep: request.depth == LockDepth::Infinity, ..request.target.clone() };
    let exclusive = request.scope == LockScope::Exclusive;
    if locks.values().any(|lock| covers(lock, &target) && (exclusive || lock.scope == LockScope::Exclusive)) {
        return Err(conflict());
    }
    Ok(())
}

/// The parts of the lock check of one write (spec 13.4).
pub struct WriteCheck<'a> {
    /// The id of the signed-in user.
    pub user: &'a str,
    /// The root that the client used: the hrefs of a refusal start with it.
    pub root: &'a str,
    /// The resource of the request URI: an untagged list of the `If` header is about it.
    pub request: &'a LockTarget,
    /// The resources that the write changes: the resource, and the folder of a new or a removed member (a bind or an
    /// unbind, RFC 4918 section 7.4).
    pub targets: &'a [LockTarget],
    /// The parsed `If` header of the request.
    pub header: Option<&'a IfHeader>,
    /// The lock path of a resource tag of the header; `None` for a tag that names no resource of this tree (its lists
    /// are not judged, RFC 4918 section 10.4.2).
    pub tag_path: &'a dyn Fn(&str) -> Option<String>,
    /// The current ETag (with its quotes) of the resource at a lock path; `None` when it has none or the caller does not
    /// know it.
    pub etag_of: &'a dyn Fn(&str) -> Option<String>,
}

/// The lock check of a write (spec 13.4; RFC 4918 sections 7.5 and 10.4).
///
/// 1. The `If` header: the lists of each resource are judged on it (the untagged lists on the request URI); a resource
///    with no true list is 412. A state token holds when a live lock with that token covers the resource itself (not a
///    lock below it); an entity tag holds when it is the current ETag (a strong comparison: a weak tag never holds);
///    `Not` inverts a condition.
/// 2. The live locks that cover a target, in groups: the locks of the resource itself, and the locks of each lock root
///    below a deep target. A group of shared locks passes with one token of a lock of the signed-in user in the header
///    (in a condition with no `Not`); each exclusive lock needs its own token, and must be of the signed-in user. The
///    token of another user's lock never unlocks a write. Else 423 `DAV:lock-token-submitted` with the href of each lock
///    root of the group (for a lock of another user, the href of the target: the refusal names no path of another
///    user).
///
/// # Errors
/// 412 and 423 as above.
pub fn check_write(table: &LockTable, now: i64, check: &WriteCheck<'_>) -> Result<(), DavError> {
    let live = table.live(now);
    if let Some(header) = check.header {
        judge(&live, check, header)?;
    }
    let submitted: BTreeSet<&str> = check.header.map(IfHeader::tokens).unwrap_or_default().into_iter().collect();
    let mut hrefs: Vec<String> = Vec::new();
    for target in check.targets {
        // The locks of the resource itself make one group; each lock root below a deep target makes its own group.
        let mut groups: Vec<(Option<&str>, Vec<&Lock>)> = Vec::new();
        for lock in live.iter().filter(|lock| covers(lock, target)) {
            let key = if covers_itself(lock, target) { None } else { Some(lock.row.as_deref().unwrap_or(lock.path.as_str())) };
            match groups.iter_mut().find(|(known, _)| *known == key) {
                Some((_, locks)) => locks.push(lock),
                None => groups.push((key, vec![lock])),
            }
        }
        for (_, locks) in groups {
            let unlocked = |lock: &&Lock| lock.user == check.user && submitted.contains(lock.token.as_str());
            // A shared lock is a write permit that many hold (RFC 4918 section 6.2): one submitted token of the user's
            // own is enough. An exclusive lock is the only lock of its resources, and needs its own token.
            let exclusive: Vec<&&Lock> = locks.iter().filter(|lock| lock.scope == LockScope::Exclusive).collect();
            let passes = if exclusive.is_empty() { locks.iter().any(unlocked) } else { exclusive.into_iter().all(unlocked) };
            if passes {
                continue;
            }
            for lock in locks {
                let own = lock.user == check.user;
                let href = format!("{}{}", check.root, if own { &lock.path } else { &target.path });
                if !hrefs.contains(&href) {
                    hrefs.push(href);
                }
            }
        }
    }
    if hrefs.is_empty() {
        return Ok(());
    }
    Err(DavError::Status {
        status: 423,
        precondition: Some(Precondition { hrefs, ..Precondition::dav("lock-token-submitted") }),
        code: "dav_locked",
    })
}

/// 412 when a resource of the header has no true list.
fn judge(live: &[Lock], check: &WriteCheck<'_>, header: &IfHeader) -> Result<(), DavError> {
    let mut groups: Vec<(String, Vec<&[Condition]>)> = Vec::new();
    for (tag, conditions) in &header.lists {
        let path = match tag {
            None => Some(check.request.path.clone()),
            Some(tag) => (check.tag_path)(tag),
        };
        let Some(path) = path else { continue };
        match groups.iter_mut().find(|(known, _)| *known == path) {
            Some((_, lists)) => lists.push(conditions),
            None => groups.push((path, vec![conditions])),
        }
    }
    for (path, lists) in groups {
        let target = std::iter::once(check.request)
            .chain(check.targets)
            .find(|target| target.path == path)
            .cloned()
            .unwrap_or_else(|| LockTarget::at(&path));
        let holds = |condition: &Condition| {
            let matched = match &condition.test {
                Test::Token(token) => live.iter().any(|lock| lock.token == *token && covers_itself(lock, &target)),
                Test::Etag(etag) => !etag.starts_with("W/") && (check.etag_of)(&target.path).as_deref() == Some(etag.as_str()),
            };
            matched != condition.not
        };
        if !lists.iter().any(|list| list.iter().all(holds)) {
            return Err(precondition_failed());
        }
    }
    Ok(())
}
