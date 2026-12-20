//! The lock table of the package (spec 13.4; RFC 4918 sections 6, 7, 9.10 and 9.11; plan ruling 14) and the lock check
//! of each write.
//!
//! A lock is on a lock path: the path of the resource below the root that the client used, percent-encoded, with no `/`
//! at the end (`/files/<user>/<entry>/<name>/…`, [`lock_path`]); so each alias of the tree finds the same locks. A lock of
//! a row also holds the `<entry>:<row id>` key of the row: the paths of one row differ for each user (a shared root is
//! a root of the user that it is shared with), and the key makes a lock bind the row at each of its paths.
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
}

impl LockTarget {
    /// The resource at the lock path `path`, with no row.
    #[must_use]
    pub fn at(path: &str) -> LockTarget {
        LockTarget { path: path.to_string(), row: None, deep: false }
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
/// target) on a path below it, or on the row of the target at another path.
fn covers(lock: &Lock, target: &LockTarget) -> bool {
    lock.path == target.path
        || (lock.depth == LockDepth::Infinity && below(&target.path, &lock.path))
        || (target.deep && below(&lock.path, &target.path))
        || (lock.row.is_some() && lock.row == target.row)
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
    max_duration: Duration,
}

impl LockTable {
    /// An empty table that holds at most `max` locks, each for at most `max_duration`.
    #[must_use]
    pub fn new(max: usize, max_duration: Duration) -> LockTable {
        LockTable { locks: Mutex::new(BTreeMap::new()), max, max_duration }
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
    /// # Errors
    /// 423 as above.
    pub fn can_lock(&self, now: i64, request: &LockRequest) -> Result<(), DavError> {
        self.with_live(now, |locks| conflicts(locks, request))
    }

    /// A new lock of `request` at `now` (RFC 4918 section 9.10).
    ///
    /// # Errors
    /// 423 `no-conflicting-lock` for a conflict ([`LockTable::can_lock`]); 503 `dav_locks_full` when the table holds
    /// `maxLocks` live locks; 500 when the system gives no random bytes for the token.
    pub fn lock(&self, now: i64, request: LockRequest) -> Result<Lock, DavError> {
        let token = new_token()?;
        let expires_at = self.expiry(now, request.timeout);
        self.with_live(now, |locks| {
            conflicts(locks, &request)?;
            if locks.len() >= self.max {
                tracing::warn!(event = "dav_locks_full", max = self.max, "the lock table is full");
                return Err(DavError::Status { status: 503, precondition: None, code: "dav_locks_full" });
            }
            let lock = Lock {
                token: token.clone(),
                path: request.target.path,
                row: request.target.row,
                user: request.user,
                scope: request.scope,
                depth: request.depth,
                owner: request.owner,
                expires_at,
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

    /// After a MOVE (with its target `to`) or a DELETE (`to` is `None`) of `from`: each lock at `from`, below it, or on
    /// its row is dropped (RFC 4918 section 9.9.4: a lock does not move with its resource). Each lock at the path of `to`
    /// stays, and from now on binds the row of `to` (the moved row joins the lock of the target).
    pub fn moved(&self, from: &LockTarget, to: Option<&LockTarget>) {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, lock| !(lock.path == from.path || below(&lock.path, &from.path) || (from.row.is_some() && lock.row == from.row)));
        if let Some(to) = to {
            for lock in locks.values_mut().filter(|lock| lock.path == to.path) {
                lock.row.clone_from(&to.row);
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
///    with no true list is 412. A state token holds when a live lock with that token covers the resource; an entity tag
///    holds when it is the current ETag (a strong comparison: a weak tag never holds); `Not` inverts a condition.
/// 2. Each live lock that covers a target needs its token in the header (in a condition with no `Not`), and the lock
///    must be of the signed-in user: the token of another user's lock does not unlock a write. Else 423
///    `DAV:lock-token-submitted` with the href of the lock root (for a lock of another user, the href of the target: the
///    refusal names no path of another user).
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
        for lock in live.iter().filter(|lock| covers(lock, target)) {
            let own = lock.user == check.user;
            if own && submitted.contains(lock.token.as_str()) {
                continue;
            }
            let href = format!("{}{}", check.root, if own { &lock.path } else { &target.path });
            if !hrefs.contains(&href) {
                hrefs.push(href);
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
                Test::Token(token) => live.iter().any(|lock| lock.token == *token && covers(lock, &target)),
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
