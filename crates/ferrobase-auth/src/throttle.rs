//! The limits of spec 14.2: counters in memory, in sliding windows on the clock of the [`Timer`]. A restart forgets
//! them. There is no hard lock, except the lock of the setup route (class S).
//!
//! A window is [`BUCKETS`] buckets of equal length. A count stays in its window until the clock reaches the end of its
//! bucket plus the window: a window can open up to one bucket (1/30 of the window) before its exact end, and never later
//! than it. When the clock goes back, each counter keeps its newest bucket as "now", so a window never opens early and
//! nothing panics (Review Focus 4).
//!
//! Each map holds at most [`MAX_KEYS`] keys. When a map is full, it drops the key that counted the longest time ago. The
//! failures of names that belong to no user ([`ThrottleKey::UnknownName`]) are in a map of their own, so that a flood
//! of junk names never drops the counter of a known name.
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ferrobase_sync::time::Timer;
use ipnet::IpNet;

use crate::{AuthError, AuthResult, settings::AuthSettings};

/// The most keys of one map (spec 14.2).
pub const MAX_KEYS: usize = 100_000;

/// The buckets of one window.
pub const BUCKETS: usize = 30;

/// [`BUCKETS`] as a bucket index.
const BUCKETS_INDEX: i64 = 30;

/// The classes of spec 14.2. Each route also has class G.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LimitClass {
    /// Credentials (R2, R8, R23): failures, by account name and by client address.
    A,
    /// Mail (R13, R15, R17, R22, R40, R41, R45): each request, by target address and by client address.
    M,
    /// Opaque tokens (R3, R14, R16, R18, R19, R20, R34 to R37): failures, by client address.
    T,
    /// The second factor (R24, R25, R26): wrong codes of one pending step.
    P,
    /// Setup (R21): wrong tokens, by client address; then the route is locked for that address for 10 minutes. Not for
    /// the server as a whole: a stranger could then keep the first setup closed (owner ruling, 2026-12-22). The token
    /// has 128 random bits, so a global count adds no protection.
    S,
    /// Each route: each request, by client address.
    G,
    /// Each request of a route of server code (part 3b), by client address. A class of its own, so that route traffic
    /// never spends the budget of sign-in and refresh (class G).
    R,
    /// Each accepted connection of a package listener (mail-1a, spec ruling 34), by address.
    L,
    /// Package sessions (G10, R18 and T5): each proof-code mail, `ensure` and `start`, by client address
    /// (`auth.throttle.packageSessions` in 15 minutes); each proof-code mail by the normal-form email
    /// (`auth.throttle.packageCodesPerEmail` in `auth.throttle.windowMinutes`); each email-proof start by the target
    /// user ([`crate::package_sessions::PACKAGE_STARTS_PER_TARGET`] in 15 minutes, counted just before the insert).
    K,
}

/// What a counter counts.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum ThrottleKey {
    /// A client address, as [`crate::http::address::limit_key`] gives it (/32, or /64 for IPv6).
    Address(IpNet),
    /// The keyed hash of the normal form of a name or of a mail address (sub-key `ferrobase/1/mac/throttle`).
    Name([u8; 32]),
    /// As [`ThrottleKey::Name`], for a name that belongs to no user. These count in their own map, so that a flood of
    /// junk names can never drop the counter of a known name (review of Task 7, item 4).
    UnknownName([u8; 32]),
    /// The hash of a pending step.
    Pending([u8; 32]),
    /// The id of a user: the server call `ctx.auth.events` counts in class G by the caller's user id, because server code
    /// may not have the client address.
    User(String),
    /// A key of [`Throttle::check_ceiling`], whose limit and window the caller gives at each call.
    Ceiling(String),
}

impl std::fmt::Debug for ThrottleKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A hash is not a secret, but it names a person: it is not printed.
        match self {
            ThrottleKey::Address(net) => write!(f, "Address({net})"),
            ThrottleKey::Name(_) => f.write_str("Name(..)"),
            ThrottleKey::UnknownName(_) => f.write_str("UnknownName(..)"),
            ThrottleKey::Pending(_) => f.write_str("Pending(..)"),
            ThrottleKey::User(_) => f.write_str("User(..)"),
            ThrottleKey::Ceiling(_) => f.write_str("Ceiling(..)"),
        }
    }
}

/// The kind of a key: each (class, kind) has its own map and its own limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum KeyKind {
    Address,
    Name,
    UnknownName,
    Pending,
    User,
    Ceiling,
}

impl ThrottleKey {
    fn kind(&self) -> KeyKind {
        match self {
            ThrottleKey::Address(_) => KeyKind::Address,
            ThrottleKey::Name(_) => KeyKind::Name,
            ThrottleKey::UnknownName(_) => KeyKind::UnknownName,
            ThrottleKey::Pending(_) => KeyKind::Pending,
            ThrottleKey::User(_) => KeyKind::User,
            ThrottleKey::Ceiling(_) => KeyKind::Ceiling,
        }
    }
}

/// The limit of one (class, kind).
#[derive(Debug, Clone, Copy)]
struct Rule {
    /// The count at which a check is refused.
    limit: u32,
    /// The length of the window.
    window: Duration,
    /// True when each request counts (`check` counts); false when only failures count (`fail` counts).
    each_request: bool,
    /// A lock that starts when the count reaches the limit (class S).
    lock: Option<Duration>,
}

/// The counts of one key.
struct Counter {
    /// The count of each bucket; bucket `i` is at `i % BUCKETS`.
    counts: [u32; BUCKETS],
    /// The newest bucket index that this counter has seen.
    newest: i64,
    /// The end of a lock, in milliseconds (class S).
    locked_until: Option<i64>,
    /// The order of the last count, for the bound of the map.
    touched: u64,
}

impl Counter {
    /// Moves the counter to bucket `index` (never back) and clears the buckets that left the window. Returns the
    /// index that the counter now treats as "now".
    fn advance(&mut self, index: i64) -> i64 {
        if index <= self.newest {
            return self.newest;
        }
        let steps = index - self.newest;
        if steps >= BUCKETS_INDEX {
            self.counts = [0; BUCKETS];
        } else {
            for step in 1..=steps {
                self.counts[slot(self.newest + step)] = 0;
            }
        }
        self.newest = index;
        index
    }

    fn total(&self) -> u64 {
        self.counts.iter().map(|count| u64::from(*count)).sum()
    }
}

fn slot(index: i64) -> usize {
    // `rem_euclid` of a positive modulus is in 0..BUCKETS.
    usize::try_from(index.rem_euclid(BUCKETS_INDEX)).unwrap_or(0)
}

/// One map of counters, bounded at [`MAX_KEYS`].
#[derive(Default)]
struct Map {
    counters: HashMap<ThrottleKey, Counter>,
    /// The keys by the order of their last count: the first is the one to drop.
    order: BTreeMap<u64, ThrottleKey>,
    next: u64,
}

impl Map {
    fn touch(&mut self, key: &ThrottleKey, start_index: i64) -> &mut Counter {
        let touched = self.next;
        self.next += 1;
        if let Some(counter) = self.counters.get(key) {
            self.order.remove(&counter.touched);
        } else {
            while self.counters.len() >= MAX_KEYS {
                let Some((_, oldest)) = self.order.pop_first() else { break };
                self.counters.remove(&oldest);
            }
        }
        self.order.insert(touched, key.clone());
        let counter = self.counters.entry(key.clone()).or_insert_with(|| Counter {
            counts: [0; BUCKETS],
            newest: start_index,
            locked_until: None,
            touched,
        });
        counter.touched = touched;
        counter
    }

    fn remove(&mut self, key: &ThrottleKey) {
        if let Some(counter) = self.counters.remove(key) {
            self.order.remove(&counter.touched);
        }
    }
}

/// Whether the auth service counts the limits of spec 14.2 ([`Throttles::Counted`], each server) or holds them
/// ([`Throttles::Held`], only a start of `ferrobase test-server` by default, plan test-e2e Task 5c): one Playwright worker
/// is one client address, and a long suite of it passes the limits of one address.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Throttles {
    /// Each class counts.
    #[default]
    Counted,
    /// Each class of auth allows each request and counts nothing: A, M, T, P, S, G, R and K, and the ceilings of
    /// [`Throttle::check_ceiling`] (the demo ceiling of a package). Class L (the connections of the
    /// package listeners) is no limit of auth and still counts. The limits that the database holds (the wrong codes of a
    /// second factor, `auth.mfa.*`) are not in the throttle and still apply.
    Held,
}

/// The counters of the limits of spec 14.2.
pub struct Throttle {
    timer: Arc<dyn Timer>,
    rules: HashMap<(LimitClass, KeyKind), Rule>,
    maps: HashMap<(LimitClass, KeyKind), Mutex<Map>>,
    /// The counters of [`Throttle::check_ceiling`].
    ceilings: Mutex<Map>,
    /// [`Throttles::Held`]: each class but L, and each ceiling, allows each request and counts nothing.
    held: bool,
}

impl Throttle {
    /// The counters, with the limits of `settings` (spec 14.2, 24.3) and the clock of `timer`.
    #[must_use]
    pub fn new(settings: &AuthSettings, timer: Arc<dyn Timer>) -> Throttle {
        let minutes = |m: u32| Duration::from_secs(u64::from(m) * 60);
        let window = minutes(settings.throttle_window_minutes);
        let failures = |limit, window| Rule { limit, window, each_request: false, lock: None };
        let requests = |limit, window| Rule { limit, window, each_request: true, lock: None };
        let rules: HashMap<(LimitClass, KeyKind), Rule> = [
            ((LimitClass::A, KeyKind::Name), failures(settings.throttle_account_failures, window)),
            // The same limit for a name of no user, so that the answer does not show whether the name exists.
            ((LimitClass::A, KeyKind::UnknownName), failures(settings.throttle_account_failures, window)),
            ((LimitClass::A, KeyKind::Address), failures(settings.throttle_address_failures, window)),
            ((LimitClass::M, KeyKind::Name), requests(settings.throttle_mails_per_hour, minutes(60))),
            ((LimitClass::M, KeyKind::Address), requests(30, minutes(15))),
            ((LimitClass::T, KeyKind::Address), failures(30, minutes(15))),
            // The longest pending step lives 60 minutes (`auth.mfa.enrolMinutes`): its wrong codes stay counted.
            ((LimitClass::P, KeyKind::Pending), failures(5, minutes(60))),
            ((LimitClass::S, KeyKind::Address), Rule { limit: 5, window: minutes(10), each_request: false, lock: Some(minutes(10)) }),
            ((LimitClass::G, KeyKind::Address), requests(600, minutes(5))),
            // The server call `ctx.auth.events`: the same limit, by the caller's user id.
            ((LimitClass::G, KeyKind::User), requests(600, minutes(5))),
            ((LimitClass::L, KeyKind::Address), requests(600, minutes(5))),
            ((LimitClass::R, KeyKind::Address), requests(3000, minutes(5))),
            ((LimitClass::K, KeyKind::Address), requests(settings.throttle_package_sessions, minutes(15))),
            ((LimitClass::K, KeyKind::Name), requests(settings.throttle_package_codes_per_email, window)),
            // The email-proof starts of one target user (decision D3). A check does not count: the start counts with
            // `fail` in its write just before the insert, so a refused start uses none of the target's budget.
            ((LimitClass::K, KeyKind::User), failures(crate::package_sessions::PACKAGE_STARTS_PER_TARGET, minutes(15))),
        ]
        .into_iter()
        .collect();
        let maps = rules.keys().map(|key| (*key, Mutex::new(Map::default()))).collect();
        Throttle { timer, rules, maps, ceilings: Mutex::new(Map::default()), held: false }
    }

    /// [`Throttle::new`] that counts as `throttles` says.
    #[must_use]
    pub fn with_throttles(settings: &AuthSettings, timer: Arc<dyn Timer>, throttles: Throttles) -> Throttle {
        Throttle { held: throttles == Throttles::Held, ..Throttle::new(settings, timer) }
    }

    /// True when the throttle holds `class`: [`Throttles::Held`], and a class of auth (not L).
    fn holds(&self, class: LimitClass) -> bool {
        self.held && class != LimitClass::L
    }

    /// As [`Throttle::check`] for a rule that the caller gives at each call (each request counts): the demo ceiling of
    /// a package (`DEMO_STARTS_PER_HOUR`). One key is used with one limit and one window; the counters of all such keys are
    /// in one map, bounded at [`MAX_KEYS`]. [`Throttles::Held`] holds it as it holds a class of auth.
    ///
    /// # Errors
    ///
    /// `rate_limited` (429) with `retry_after`.
    pub fn check_ceiling(&self, key: &ThrottleKey, limit: u32, window: Duration) -> AuthResult<()> {
        if self.held {
            return Ok(());
        }
        let rule = Rule { limit, window, each_request: true, lock: None };
        check_rule(rule, &self.ceilings, key, self.timer.now_ms())
    }

    /// The same counters with the limit `limit` for each rule of `class` (feature `test-support`): a test of a server
    /// reaches a limit with a few requests. The window and the kind of count of each rule stay.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_rule(mut self, class: LimitClass, limit: u32) -> Throttle {
        for ((rule_class, _), rule) in &mut self.rules {
            if *rule_class == class {
                rule.limit = limit;
            }
        }
        self
    }

    /// `Ok` when `key` is below the limit of `class`. For a class that counts each request (M, G, R, L), a request that
    /// passes is counted. A key of a kind that the class does not count has no limit.
    ///
    /// # Errors
    ///
    /// `rate_limited` (429) with `retry_after`: the seconds until the count falls below the limit (or the lock ends).
    pub fn check(&self, class: LimitClass, key: &ThrottleKey) -> AuthResult<()> {
        if self.holds(class) {
            return Ok(());
        }
        let Some((rule, map)) = self.lookup(class, key) else { return Ok(()) };
        check_rule(rule, map, key, self.timer.now_ms())
    }

    /// Counts a failure of `key` in `class`. For class S the count that reaches the limit starts the lock.
    pub fn fail(&self, class: LimitClass, key: &ThrottleKey) {
        self.fail_locks(class, key);
    }

    /// As [`Throttle::fail`], and true when this failure started the lock of `key` (class S). Under the map's mutex, so
    /// of two failures at once only one starts the lock: the caller writes one event for it.
    pub fn fail_locks(&self, class: LimitClass, key: &ThrottleKey) -> bool {
        if self.holds(class) {
            return false;
        }
        let Some((rule, map)) = self.lookup(class, key) else { return false };
        let now = self.timer.now_ms();
        let mut map = map.lock().unwrap_or_else(PoisonError::into_inner);
        count(&mut map, key, now, bucket_length(rule), rule)
    }

    /// Forgets the counter of `key` in `class` (a correct sign-in clears the account counter).
    pub fn clear(&self, class: LimitClass, key: &ThrottleKey) {
        if let Some((_, map)) = self.lookup(class, key) {
            map.lock().unwrap_or_else(PoisonError::into_inner).remove(key);
        }
    }

    /// The number of keys in the map that `key` of `class` goes to; 0 for a kind that the class does not count.
    #[must_use]
    pub fn len(&self, class: LimitClass, key: &ThrottleKey) -> usize {
        self.lookup(class, key).map_or(0, |(_, map)| map.lock().unwrap_or_else(PoisonError::into_inner).counters.len())
    }

    /// The count of `key` in `class` in the window now (feature `test-support`): a test reads that a refusal did not
    /// count. 0 for a key with no counter, or of a kind that the class does not count.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn count_for_tests(&self, class: LimitClass, key: &ThrottleKey) -> u64 {
        let Some((rule, map)) = self.lookup(class, key) else { return 0 };
        let now = self.timer.now_ms();
        let mut map = map.lock().unwrap_or_else(PoisonError::into_inner);
        map.counters.get_mut(key).map_or(0, |counter| {
            counter.advance(now.div_euclid(bucket_length(rule)));
            counter.total()
        })
    }

    /// True when no map holds a key.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.maps.values().chain([&self.ceilings]).all(|map| map.lock().unwrap_or_else(PoisonError::into_inner).counters.is_empty())
    }

    fn lookup(&self, class: LimitClass, key: &ThrottleKey) -> Option<(Rule, &Mutex<Map>)> {
        let at = (class, key.kind());
        Some((*self.rules.get(&at)?, self.maps.get(&at)?))
    }
}

/// The check of [`Throttle::check`] of `key` on `map` with `rule` at the time `now`.
fn check_rule(rule: Rule, map: &Mutex<Map>, key: &ThrottleKey, now: i64) -> AuthResult<()> {
    let length = bucket_length(rule);
    let mut map = map.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(counter) = map.counters.get_mut(key) {
        let current = counter.advance(now.div_euclid(length));
        if let Some(until) = counter.locked_until {
            if now < until {
                return Err(limited(until - now));
            }
            counter.locked_until = None;
        }
        if counter.total() >= u64::from(rule.limit) {
            return Err(limited(until_below(counter, rule, current, length) - now));
        }
    }
    if rule.each_request {
        count(&mut map, key, now, length, rule);
    }
    Ok(())
}

/// The length of one bucket in milliseconds, at least 1.
fn bucket_length(rule: Rule) -> i64 {
    i64::try_from(rule.window.as_millis() / BUCKETS as u128).unwrap_or(i64::MAX).max(1)
}

/// Counts one of `key`. True when this count started a lock: the key had no lock that still held.
fn count(map: &mut Map, key: &ThrottleKey, now: i64, length: i64, rule: Rule) -> bool {
    let index = now.div_euclid(length);
    let counter = map.touch(key, index);
    let current = counter.advance(index);
    let at = slot(current);
    counter.counts[at] = counter.counts[at].saturating_add(1);
    if let Some(lock) = rule.lock
        && counter.total() >= u64::from(rule.limit)
    {
        let started = counter.locked_until.is_none_or(|until| until <= now);
        let lock = i64::try_from(lock.as_millis()).unwrap_or(i64::MAX);
        counter.locked_until = Some(now.max(current.saturating_mul(length)).saturating_add(lock));
        return started;
    }
    false
}

/// The time in milliseconds at which the count of `counter` falls below the limit: the end of the oldest bucket whose
/// leaving does it.
fn until_below(counter: &Counter, rule: Rule, current: i64, length: i64) -> i64 {
    let buckets = BUCKETS_INDEX;
    let mut left = counter.total();
    for index in (current - buckets + 1)..=current {
        left = left.saturating_sub(u64::from(counter.counts[slot(index)]));
        if left < u64::from(rule.limit) {
            return (index + buckets).saturating_mul(length);
        }
    }
    (current + buckets).saturating_mul(length)
}

/// `rate_limited` with the seconds of `wait_ms`, rounded up, at least 1.
pub(crate) fn limited(wait_ms: i64) -> AuthError {
    let seconds = u64::try_from(wait_ms.max(1)).unwrap_or(1).div_ceil(1000).max(1);
    let mut error = AuthError::new("rate_limited", 429, format!("too many attempts; try again in {seconds} seconds"));
    error.retry_after = Some(seconds);
    error
}
