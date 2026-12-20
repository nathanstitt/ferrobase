//! The Basic verify handle (the spec of the DAV package, section 8.1; plan dav-1a, Task 4): the check of a name and a
//! password that a client of a protocol (`dav`, `mail`) sends with HTTP Basic. The password is an app password of the
//! user, or the account password when the user may use it (no second factor, `requireMfa` off). Each call runs the
//! throttle of class A, then the app passwords (cheap keyed hashes), then exactly one Argon2 hash when no app password
//! matched (ruling 7).
//!
//! The credential cache of each `Auth` (rulings 2-6) is in front of these steps: a client that sends many requests
//! runs one Argon2 hash. Its keys and entries hold only keyed hashes, never a password or a PHC text.
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    net::IpAddr,
    sync::{Mutex, PoisonError},
};

use ferrobase_data::{Op, Row, UserId, Value as DataValue, WriteError};
use rusqlite::OptionalExtension as _;
use serde_json::json;
use subtle::ConstantTimeEq as _;
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    app_passwords::{BasicProtocol, app_passwords, normal_text},
    events::{EventFields, Source, record_in},
    http::address::{limit_key, stored},
    mfa,
    password::{BUSY_RETRY_SECONDS, MAX_PASSWORD_BYTES, QueueKeys, Verified},
    secrets::MacLabel,
    service::Auth,
    sessions::{SignInLookup, storage},
    settings::SignInWith,
    throttle::{LimitClass, ThrottleKey},
};

/// The most bytes of a name (ruling 23): a longer name is no sign-in name.
const MAX_NAME_BYTES: usize = 320;

/// One hour in milliseconds: the least time between two `basic_signin` events of one key, and between two writes of
/// `last_used` (rulings 16, 18).
const HOUR_MS: i64 = 60 * 60 * 1000;

/// The most keys of [`BasicEvents`] (ruling 16).
const BASIC_EVENTS_MAX: usize = 10_000;

/// The most entries of the credential cache (ruling 6).
pub const BASIC_CACHE_MAX: usize = 10_000;

/// How long an entry of the credential cache lives, in milliseconds (ruling 6).
pub const BASIC_CACHE_LIFE_MS: i64 = 5 * 60 * 1000;

/// How a Basic sign-in passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicMethod {
    /// An app password: `id` names its collection row (and its secret row).
    AppPassword {
        /// The id of the app password.
        id: String,
    },
    /// The account password.
    Password,
}

/// A user that [`Auth::verify_basic`] accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedUser {
    /// The user.
    pub id: UserId,
    /// The role of the user at the check.
    pub role: String,
    /// How the sign-in passed.
    pub method: BasicMethod,
    /// The protocol of the request.
    pub protocol: BasicProtocol,
}

impl VerifiedUser {
    /// The user of the rules (ruling 15): `User::server(id, role)`, the session kind `server` with no second factor.
    #[must_use]
    pub fn user(&self) -> ferrobase_data::User {
        ferrobase_data::User::server(self.id.clone(), self.role.clone())
    }
}

/// Why [`Auth::verify_basic`] refused. Each credential fault is `Invalid` (spec 8.1 step 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicRefusal {
    /// The name, the password, the user state or the scope: the package answers 401.
    Invalid,
    /// The throttle of class A or the queue of one name or address: the package answers 429 with `Retry-After`.
    Throttled {
        /// The seconds to wait.
        retry_after: u64,
    },
    /// The hash queue is full: the package answers 503 with `Retry-After`.
    Busy {
        /// The seconds to wait.
        retry_after: u64,
    },
    /// A read or a write failed: the package answers 500. The text names no credential.
    Storage(String),
}

/// Why the Basic sign-in of a known user was refused: the `reason` of its event `sign_in.failed` (ruling 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    WrongPassword,
    UserDisabled,
    SecondFactor,
    MfaRequired,
    NoPassword,
    WrongScope,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Reason::WrongPassword => "wrong_password",
            Reason::UserDisabled => "user_disabled",
            Reason::SecondFactor => "second_factor",
            Reason::MfaRequired => "mfa_required",
            Reason::NoPassword => "no_password",
            Reason::WrongScope => "wrong_scope",
        }
    }
}

/// The key of a `basic_signin` event (ruling 16): the user, the app password (`None` for the account password) and the
/// protocol.
type EventKey = (String, Option<String>, BasicProtocol);

/// The time of the last `basic_signin` event of each key, in this service only (ruling 16): at most
/// [`BASIC_EVENTS_MAX`] keys, the oldest goes first. After a restart the first sign-in of a key writes one more event.
#[derive(Debug, Default)]
pub(crate) struct BasicEvents(Mutex<HashMap<EventKey, i64>>);

impl BasicEvents {
    /// True when no event of `key` was noted in the hour before `now`; then `now` is noted for it.
    fn take(&self, key: &EventKey, now: i64) -> bool {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if map.get(key).is_some_and(|at| now.saturating_sub(*at) < HOUR_MS) {
            return false;
        }
        if !map.contains_key(key) && map.len() >= BASIC_EVENTS_MAX {
            let oldest = map.iter().min_by_key(|(_, at)| **at).map(|(oldest, _)| oldest.clone());
            if let Some(oldest) = oldest {
                map.remove(&oldest);
            }
        }
        map.insert(key.clone(), now);
        true
    }

    /// Removes the note of `key` at `now`: the write of its event failed, so the next sign-in writes it.
    fn give_back(&self, key: &EventKey, now: i64) {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if map.get(key) == Some(&now) {
            map.remove(key);
        }
    }
}

/// A live secret row of an app password: its id, its keyed hash and its scopes.
type SecretRow = (String, Vec<u8>, String);

/// The second-factor state of a known user that step 4 reads.
struct Factors {
    /// The user has a confirmed TOTP.
    enrolled: bool,
    /// The org setting `requireMfa` is on.
    require_mfa: bool,
}

/// The users row of a candidate of a success, read after the check.
struct UserRow {
    disabled: bool,
    role: String,
    /// For an app password: its collection row is there (a delete in the same moment can remove it after the read of
    /// the secret). True for the account password.
    app_row: bool,
    /// For an app password: the `last_used` of its collection row.
    last_used: Option<i64>,
}

/// The result of a flight, as its waiters get it: `None` until the flight ends.
type Flown = Option<Result<VerifiedUser, BasicRefusal>>;

/// The credential of a ready entry: what the validation read compares (ruling 2). It holds no password and no PHC text,
/// and it has no `Debug`.
#[derive(Clone)]
enum Credential {
    /// An app password: the id of its secret row (and of its collection row) and the protocol of the key.
    AppPassword { id: String, protocol: BasicProtocol },
    /// The account password: the keyed hash (sub-key `basic-cache`) of the PHC text that the check used (ruling 3).
    Password { phc_mac: [u8; 32] },
}

/// A ready entry of the cache: the user, the credential, the time of the success and the number of the entry.
#[derive(Clone)]
struct Entry {
    user: UserId,
    credential: Credential,
    at: i64,
    n: u64,
}

/// A slot of the cache: a ready entry, or a flight that runs the full steps (ruling 5).
enum Slot {
    Ready(Entry),
    Pending { n: u64, flown: watch::Receiver<Flown> },
}

/// The state of the cache behind its lock.
struct Slots {
    /// The slots by key: `MacKey::mac(&[name_normal, password, protocol])` with the sub-key `basic-cache` (ruling 4).
    map: HashMap<[u8; 32], Slot>,
    /// The ready entries by age (`at`, then the number), so the oldest goes first at the bound (ruling 6).
    ages: BTreeMap<(i64, u64), [u8; 32]>,
    /// The number of the next slot.
    next: u64,
    /// Goes up at each clear: a flight of an older epoch stores no entry (a master key rotation in its time).
    epoch: u64,
    /// The most ready entries.
    max: usize,
}

impl Slots {
    /// Removes the slot of `key`, and its age when it is ready.
    fn remove(&mut self, key: &[u8; 32]) {
        if let Some(Slot::Ready(entry)) = self.map.remove(key) {
            self.ages.remove(&(entry.at, entry.n));
        }
    }
}

/// The credential cache of `Auth` (rulings 2-6). Per instance: a field of `Auth`. Its `Debug` gives the count of
/// ready entries only.
pub(crate) struct CredentialCache {
    slots: Mutex<Slots>,
    /// The count of calls that started to wait on a flight: a seam of the tests.
    #[cfg(feature = "test-support")]
    waits: watch::Sender<u64>,
}

impl Default for CredentialCache {
    fn default() -> Self {
        let slots = Slots { map: HashMap::new(), ages: BTreeMap::new(), next: 0, epoch: 0, max: BASIC_CACHE_MAX };
        CredentialCache {
            slots: Mutex::new(slots),
            #[cfg(feature = "test-support")]
            waits: watch::Sender::new(0),
        }
    }
}

impl fmt::Debug for CredentialCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialCache").field("ready", &self.len()).finish_non_exhaustive()
    }
}

/// What [`CredentialCache::claim`] found for a key.
enum Claim<'a> {
    /// A ready entry younger than [`BASIC_CACHE_LIFE_MS`].
    Ready(Entry),
    /// A flight of the key runs: wait on it.
    Wait(watch::Receiver<Flown>),
    /// No flight ran: this call runs the full steps.
    Lead(Flight<'a>),
}

impl CredentialCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The ready entry of `key` when it is younger than [`BASIC_CACHE_LIFE_MS`] at `now`.
    fn ready(&self, key: &[u8; 32], now: i64) -> Option<Entry> {
        match self.lock().map.get(key) {
            Some(Slot::Ready(entry)) if young(entry, now) => Some(entry.clone()),
            _ => None,
        }
    }

    /// A ready entry, a flight to wait on, or a new flight of `key` (an old entry goes).
    fn claim(&self, key: &[u8; 32], now: i64) -> Claim<'_> {
        let mut slots = self.lock();
        match slots.map.get(key) {
            Some(Slot::Ready(entry)) if young(entry, now) => return Claim::Ready(entry.clone()),
            Some(Slot::Pending { flown, .. }) => {
                let flown = flown.clone();
                drop(slots);
                #[cfg(feature = "test-support")]
                self.waits.send_modify(|count| *count += 1);
                return Claim::Wait(flown);
            }
            _ => {}
        }
        slots.remove(key);
        let (n, epoch) = (slots.next, slots.epoch);
        slots.next += 1;
        let (sender, flown) = watch::channel(None);
        slots.map.insert(*key, Slot::Pending { n, flown });
        Claim::Lead(Flight { cache: self, key: *key, n, epoch, sender })
    }

    /// Removes the ready entry `n` of `key`: its validation read failed.
    fn remove(&self, key: &[u8; 32], n: u64) {
        let mut slots = self.lock();
        if matches!(slots.map.get(key), Some(Slot::Ready(entry)) if entry.n == n) {
            slots.remove(key);
        }
    }

    /// Empties the cache. A flight that runs now stores no entry.
    fn clear(&self) {
        let mut slots = self.lock();
        slots.map.clear();
        slots.ages.clear();
        slots.epoch += 1;
    }

    /// The count of ready entries.
    fn len(&self) -> usize {
        self.lock().ages.len()
    }

    /// Sets the most ready entries; the oldest go at the next store.
    #[cfg(feature = "test-support")]
    fn set_max(&self, max: usize) {
        self.lock().max = max;
    }
}

/// What a hit of the cache needs of the request: the normal form of the name (`None` when it has none), the throttle
/// hash of the name, the protocol and the peer.
struct Hit<'a> {
    form: Option<&'a str>,
    name_hash: [u8; 32],
    protocol: BasicProtocol,
    peer: IpAddr,
}

impl Auth {
    /// The ready entries of the cache (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn basic_cache_len(&self) -> usize {
        self.basic_cache.len()
    }

    /// Sets the most ready entries of the cache (a test seam; [`BASIC_CACHE_MAX`] by default).
    #[cfg(feature = "test-support")]
    pub fn set_basic_cache_max(&self, max: usize) {
        self.basic_cache.set_max(max);
    }

    /// The count of calls of [`Auth::verify_basic`] that started to wait on the flight of another call (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn basic_cache_waits(&self) -> watch::Receiver<u64> {
        self.basic_cache.waits.subscribe()
    }

    /// Empties the cache: a master key rotation calls it after its commit.
    pub(crate) fn clear_basic_cache(&self) {
        self.basic_cache.clear();
    }
}

/// True when `entry` is younger than [`BASIC_CACHE_LIFE_MS`] at `now`.
fn young(entry: &Entry, now: i64) -> bool {
    now.saturating_sub(entry.at) < BASIC_CACHE_LIFE_MS
}

/// The one flight of a key (ruling 5). Its drop removes its `Pending` slot before its sender goes, so a waiter of a
/// dropped flight finds the key free and runs the full steps itself.
struct Flight<'a> {
    cache: &'a CredentialCache,
    key: [u8; 32],
    n: u64,
    epoch: u64,
    sender: watch::Sender<Flown>,
}

impl Flight<'_> {
    /// Ends the flight: a success with a credential becomes a ready entry (the oldest beyond the bound goes), a refusal
    /// removes the slot; then each waiter gets `result`.
    fn finish(self, result: &Result<VerifiedUser, BasicRefusal>, credential: Option<Credential>, now: i64) {
        {
            let mut slots = self.cache.lock();
            if matches!(slots.map.get(&self.key), Some(Slot::Pending { n, .. }) if *n == self.n) {
                slots.map.remove(&self.key);
                if let (Ok(verified), Some(credential), true) = (result, credential, slots.epoch == self.epoch) {
                    let entry = Entry { user: verified.id.clone(), credential, at: now, n: self.n };
                    slots.ages.insert((now, self.n), self.key);
                    slots.map.insert(self.key, Slot::Ready(entry));
                    while slots.ages.len() > slots.max {
                        let Some((_, oldest)) = slots.ages.pop_first() else { break };
                        slots.map.remove(&oldest);
                    }
                }
            }
        }
        self.sender.send_replace(Some(result.clone()));
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut slots = self.cache.lock();
        if matches!(slots.map.get(&self.key), Some(Slot::Pending { n, .. }) if *n == self.n) {
            slots.map.remove(&self.key);
        }
    }
}

/// The refusal of an error of the throttle, the queue or the database.
fn refusal_of(error: AuthError) -> BasicRefusal {
    match error.code {
        "rate_limited" => BasicRefusal::Throttled { retry_after: error.retry_after.unwrap_or(1) },
        "busy" => BasicRefusal::Busy { retry_after: error.retry_after.unwrap_or(BUSY_RETRY_SECONDS) },
        _ => BasicRefusal::Storage(error.message),
    }
}

/// The id and the scopes of the row of `secrets` whose keyed hash is `mac`. Each row is compared in constant time,
/// with no early exit, so the time does not tell which row matched.
fn matched_row(secrets: &[SecretRow], mac: &[u8]) -> Option<(String, String)> {
    let mut matched = None;
    for (id, hash, scopes) in secrets {
        if bool::from(hash.as_slice().ct_eq(mac)) {
            matched = Some((id.clone(), scopes.clone()));
        }
    }
    matched
}

impl Auth {
    /// Spec 8.1, steps 1-7. `peer` is the socket peer of the request (the address key of the throttle).
    ///
    /// The steps: (1, 2) the name rule of R2, the credential read and the class A checks by address and by name; a name
    /// of more than 320 bytes or a password of more than 256 bytes is refused with no hash. (3) A text in the form of an
    /// app password is compared with each live app password of the user; a match passes when the protocol is in its
    /// scopes, else it is refused with no hash. (4) Else one Argon2 hash runs: against the account password when the
    /// user has no confirmed TOTP and `requireMfa` is off, else against the dummy hash. (5) A user that is gone or
    /// disabled is refused after the check. (6) A refusal counts in class A by address and by name, and writes
    /// `sign_in.failed` for a known user (a log line for an unknown name). (7) A success clears the counter of the
    /// name and writes `basic_signin` and `last_used` at most one time in an hour. A Basic sign-in never changes a
    /// stored password.
    ///
    /// The credential cache (rulings 2-6) is in front of steps 3-7. A ready entry of the name, the password and the
    /// protocol, younger than 5 minutes, passes after the class A checks (before the cache, so a blocked name or address
    /// is `Throttled` also with an entry) and one validation read of the current credential state, with no hash; a
    /// failed read removes the entry and the full steps run. One flight runs the full steps for each key: the other
    /// calls of the key wait on its result.
    ///
    /// # Errors
    ///
    /// A [`BasicRefusal`]: `Invalid` for each credential fault, `Throttled`, `Busy` or `Storage`.
    pub async fn verify_basic(
        &self,
        name: &str,
        password: &str,
        protocol: BasicProtocol,
        peer: IpAddr,
    ) -> Result<VerifiedUser, BasicRefusal> {
        if name.len() > MAX_NAME_BYTES || password.len() > MAX_PASSWORD_BYTES {
            // No entry for a junk header: the full steps refuse it with no hash.
            let lookup = self.basic_lookup(name, peer).await?;
            return self.basic_steps(&lookup, name, password, protocol, peer).await.map(|(verified, _)| verified);
        }
        let named = self.sign_in_name(name);
        let key = self.master().mac_key(MacLabel::BasicCache).mac(&[
            named.key_text.as_bytes(),
            password.as_bytes(),
            protocol.as_str().as_bytes(),
        ]);
        let hit = Hit { form: named.form.as_deref(), name_hash: named.name_hash, protocol, peer };
        if let Some(entry) = self.basic_cache.ready(&key, self.timer.now_ms()) {
            // Spec 8.1 step 1: the throttle before the cache. On a cache hit the throttle is checked by the hash of the
            // name and by the address, with no credential read: a ready entry proves that the user existed, and the
            // validation read below checks the rest.
            self.throttle.check(LimitClass::A, &ThrottleKey::Address(limit_key(peer))).map_err(refusal_of)?;
            self.throttle.check(LimitClass::A, &ThrottleKey::Name(named.name_hash)).map_err(refusal_of)?;
            if let Some(verified) = self.basic_hit(&hit, &entry).await? {
                return Ok(verified);
            }
            self.basic_cache.remove(&key, entry.n);
        }
        let lookup = self.basic_lookup(name, peer).await?;
        loop {
            match self.basic_cache.claim(&key, self.timer.now_ms()) {
                Claim::Ready(entry) => {
                    if let Some(verified) = self.basic_hit(&hit, &entry).await? {
                        return Ok(verified);
                    }
                    self.basic_cache.remove(&key, entry.n);
                }
                Claim::Wait(mut flown) => {
                    // A dropped flight closes the channel with no result: its slot is gone, so the next claim leads.
                    let result = flown.wait_for(Option::is_some).await.ok().and_then(|flown| flown.clone());
                    if let Some(result) = result {
                        return result;
                    }
                }
                Claim::Lead(flight) => {
                    let (result, credential) = match self.basic_steps(&lookup, name, password, protocol, peer).await {
                        Ok((verified, credential)) => (Ok(verified), credential),
                        Err(refusal) => (Err(refusal), None),
                    };
                    flight.finish(&result, credential, self.timer.now_ms());
                    return result;
                }
            }
        }
    }

    /// Step 2 (fact A7 of Task 4): the credential read of the name and the class A checks by address and by name.
    async fn basic_lookup(&self, name: &str, peer: IpAddr) -> Result<SignInLookup, BasicRefusal> {
        let lookup = self.sign_in_lookup(name, peer).await.map_err(refusal_of)?;
        self.throttle.check(LimitClass::A, &lookup.address_key).map_err(refusal_of)?;
        self.throttle.check(LimitClass::A, &lookup.name_key).map_err(refusal_of)?;
        Ok(lookup)
    }

    /// A ready entry: the validation read (ruling 2), then the success of step 7 with no hash (rulings 16, 18). `None`
    /// when the read does not confirm the entry.
    async fn basic_hit(&self, hit: &Hit<'_>, entry: &Entry) -> Result<Option<VerifiedUser>, BasicRefusal> {
        let Some((role, last_used)) = self.basic_validate(hit.form, entry).await.map_err(refusal_of)? else {
            return Ok(None);
        };
        let (app, method) = match &entry.credential {
            Credential::AppPassword { id, .. } => (Some(id.clone()), BasicMethod::AppPassword { id: id.clone() }),
            Credential::Password { .. } => (None, BasicMethod::Password),
        };
        let source = Source { ip: stored(hit.peer), user_agent: String::new() };
        if !self.basic_signed_in(entry.user.as_str(), app, last_used, hit.protocol, source).await {
            return Ok(None);
        }
        self.throttle.clear(LimitClass::A, &ThrottleKey::Name(hit.name_hash));
        Ok(Some(VerifiedUser { id: entry.user.clone(), role, method, protocol: hit.protocol }))
    }

    /// The validation read of a ready entry (ruling 2), in one read transaction: the name still names the user of the
    /// entry, so an old name does not work after it moves to another user; for an app password, its secret row is live, of the user, of the kind `app_password`, with the
    /// protocol in its scopes, its collection row is there, and the user is not disabled; for the account password, the
    /// keyed hash of the stored PHC text is the one of the entry (constant time), the user is not disabled, has no
    /// confirmed TOTP, and `requireMfa` is off. Gives the role of the user and the `last_used` of an app password.
    async fn basic_validate(&self, form: Option<&str>, entry: &Entry) -> AuthResult<Option<(String, Option<i64>)>> {
        let Some(form) = form.map(str::to_string) else {
            return Ok(None);
        };
        let by_email = self.settings.sign_in_with == SignInWith::Email;
        let entry = entry.clone();
        self.blocking(move |auth| {
            let master = auth.master();
            auth.db
                .auth_read(move |conn| {
                    let owner_sql = if by_email {
                        "SELECT user FROM _credentials WHERE email = ?1"
                    } else {
                        "SELECT user FROM _credentials WHERE username = ?1"
                    };
                    let owner: Option<String> = conn.query_row(owner_sql, [form], |row| row.get(0)).optional()?;
                    if owner.as_deref() != Some(entry.user.as_str()) {
                        return Ok(None);
                    }
                    match &entry.credential {
                        Credential::AppPassword { id, protocol } => {
                            let row: Option<(String, String, bool, Option<i64>)> = conn
                                .query_row(
                                    "SELECT u.role, t.scopes, \
                                     EXISTS (SELECT 1 FROM app_passwords a WHERE a.id = ?1 AND a.user = ?2), \
                                     (SELECT a.last_used FROM app_passwords a WHERE a.id = ?1 AND a.user = ?2) \
                                     FROM _api_tokens t JOIN users u ON u.id = t.user WHERE t.id = ?1 AND t.user = ?2 \
                                     AND t.kind = 'app_password' AND t.revoked_at IS NULL AND u.disabled = 0",
                                    rusqlite::params![id, entry.user.as_str()],
                                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                                )
                                .optional()?;
                            Ok(row.and_then(|(role, scopes, app_row, last_used)| {
                                let scoped = scopes.split(' ').any(|scope| scope == protocol.as_str());
                                (app_row && scoped).then_some((role, last_used))
                            }))
                        }
                        Credential::Password { phc_mac } => {
                            let row: Option<(Option<String>, bool, String)> = conn
                                .query_row(
                                    "SELECT c.password, u.disabled, u.role FROM _credentials c JOIN users u ON u.id = c.user \
                                     WHERE c.user = ?1",
                                    [entry.user.as_str()],
                                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                                )
                                .optional()?;
                            let Some((phc, disabled, role)) = row else {
                                return Ok(None);
                            };
                            let phc = phc.map(Zeroizing::new);
                            let same = phc
                                .as_ref()
                                .is_some_and(|phc| bool::from(master.mac_key(MacLabel::BasicCache).mac(&[phc.as_bytes()]).ct_eq(phc_mac)));
                            if !same || disabled || mfa::enrolled_in(conn, entry.user.as_str())? || mfa::require_mfa_in(conn)? {
                                return Ok(None);
                            }
                            Ok(Some((role, None)))
                        }
                    }
                })
                .map_err(storage)
        })
        .await
    }

    /// Steps 3-7 after step 2, with the credential of a new entry of the cache on a success.
    async fn basic_steps(
        &self,
        lookup: &SignInLookup,
        name: &str,
        password: &str,
        protocol: BasicProtocol,
        peer: IpAddr,
    ) -> Result<(VerifiedUser, Option<Credential>), BasicRefusal> {
        let source = Source { ip: stored(peer), user_agent: String::new() };
        let (user, phc) = match &lookup.found {
            Some((user, phc)) => (Some(user.clone()), phc.clone()),
            None => (None, None),
        };
        if name.len() > MAX_NAME_BYTES || password.len() > MAX_PASSWORD_BYTES {
            return Err(self.basic_refused(lookup, user.as_deref(), Reason::WrongPassword, protocol, &source).await);
        }
        let matched = match (&user, normal_text(password)) {
            (Some(user), Some(normal)) => {
                let secrets = self.basic_secrets(user).await.map_err(refusal_of)?;
                let mac = self.master().mac_key(MacLabel::AppPassword).mac(&[normal.as_bytes()]);
                matched_row(&secrets, mac.as_slice())
            }
            _ => None,
        };
        let outcome = match matched {
            Some((id, scopes)) if scopes.split(' ').any(|scope| scope == protocol.as_str()) => Ok(BasicMethod::AppPassword { id }),
            Some(_) => Err(Reason::WrongScope),
            None => {
                // The place in the queue comes first, before the read of the factors, so a full queue answers at once.
                // The read of the secrets comes before it: a call that matches an app password takes no place.
                let keys = QueueKeys { name: Some(lookup.name_hash), address: Some(lookup.address) };
                let ticket = self.hasher.admit(&keys).map_err(refusal_of)?;
                let factors = match &user {
                    Some(user) => Some(self.basic_factors(user).await.map_err(refusal_of)?),
                    None => None,
                };
                // Ruling 7 and fact A7: one hash in each case; the account password only with no second factor.
                let (target, reason) = match &factors {
                    Some(factors) if factors.enrolled => (None, Reason::SecondFactor),
                    Some(factors) if factors.require_mfa => (None, Reason::MfaRequired),
                    Some(_) if phc.is_none() => (None, Reason::NoPassword),
                    _ => (phc.as_deref(), Reason::WrongPassword),
                };
                match self.hasher.verify_with(ticket, password, target).await.map_err(refusal_of)? {
                    Verified::Right { .. } => Ok(BasicMethod::Password),
                    Verified::Wrong => Err(reason),
                }
            }
        };
        let (method, Some(user)) = (outcome, user) else {
            return Err(self.basic_refused(lookup, None, Reason::WrongPassword, protocol, &source).await);
        };
        let method = match method {
            Ok(method) => method,
            Err(reason) => return Err(self.basic_refused(lookup, Some(&user), reason, protocol, &source).await),
        };
        let app = match &method {
            BasicMethod::AppPassword { id } => Some(id.clone()),
            BasicMethod::Password => None,
        };
        let row = self.basic_user_row(&user, app.clone()).await.map_err(refusal_of)?;
        let (role, last_used) = match row {
            Some(UserRow { disabled: false, role, app_row: true, last_used }) => (role, last_used),
            // The collection row went after the read of its secret: the delete revokes it (ruling 11).
            Some(UserRow { disabled: false, app_row: false, .. }) => {
                return Err(self.basic_refused(lookup, Some(&user), Reason::WrongPassword, protocol, &source).await);
            }
            // Gone or disabled, after the check (spec 8.1 step 5).
            Some(UserRow { disabled: true, .. }) | None => {
                return Err(self.basic_refused(lookup, Some(&user), Reason::UserDisabled, protocol, &source).await);
            }
        };
        if !self.basic_signed_in(&user, app, last_used, protocol, source.clone()).await {
            return Err(self.basic_refused(lookup, Some(&user), Reason::WrongPassword, protocol, &source).await);
        }
        // Spec 8.1 step 7: the name counter only; the address counter stays (as R2).
        self.throttle.clear(LimitClass::A, &lookup.name_key);
        // The entry holds the keyed hash of the PHC text that the hash used, never the text (ruling 3).
        let credential = match &method {
            BasicMethod::AppPassword { id } => Some(Credential::AppPassword { id: id.clone(), protocol }),
            BasicMethod::Password => phc
                .as_deref()
                .map(|phc| Credential::Password { phc_mac: self.master().mac_key(MacLabel::BasicCache).mac(&[phc.as_bytes()]) }),
        };
        Ok((VerifiedUser { id: UserId::from(user), role, method, protocol }, credential))
    }

    /// Step 6: the class A counts by address and by name, and the event `sign_in.failed` of a known user with the
    /// protocol and the reason (ruling 17), or the log line of an unknown name.
    async fn basic_refused(
        &self,
        lookup: &SignInLookup,
        user: Option<&str>,
        reason: Reason,
        protocol: BasicProtocol,
        source: &Source,
    ) -> BasicRefusal {
        self.throttle.fail(LimitClass::A, &lookup.address_key);
        self.throttle.fail(LimitClass::A, &lookup.name_key);
        match user {
            Some(user) => {
                let detail = json!({"protocol": protocol.as_str(), "reason": reason.as_str()});
                self.failed_first_factor(user, "basic", detail, source.clone()).await;
            }
            None => self.log_unknown_name(&lookup.key_text),
        }
        BasicRefusal::Invalid
    }

    /// Step 3: the live app passwords of `user`, in one read.
    async fn basic_secrets(&self, user: &str) -> AuthResult<Vec<SecretRow>> {
        let user = user.to_string();
        self.blocking(move |auth| {
            auth.db
                .auth_read(move |conn| {
                    conn.prepare(
                        "SELECT id, hash, scopes FROM _api_tokens WHERE user = ?1 AND kind = 'app_password' AND revoked_at IS NULL",
                    )?
                    .query_map([&user], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<SecretRow>>>()
                })
                .map_err(storage)
        })
        .await
    }

    /// Step 4 (fact A7): the second-factor state of `user`, in one read on one connection.
    async fn basic_factors(&self, user: &str) -> AuthResult<Factors> {
        let user = user.to_string();
        self.blocking(move |auth| {
            auth.db
                .auth_read(move |conn| Ok(Factors { enrolled: mfa::enrolled_in(conn, &user)?, require_mfa: mfa::require_mfa_in(conn)? }))
                .map_err(storage)
        })
        .await
    }

    /// Step 5: the users row of `user` after the check, and the `last_used` of the collection row `app`. `None` when
    /// the user is gone.
    async fn basic_user_row(&self, user: &str, app: Option<String>) -> AuthResult<Option<UserRow>> {
        let user = user.to_string();
        self.blocking(move |auth| {
            auth.db
                .auth_read(move |conn| {
                    conn.query_row(
                        "SELECT u.disabled, u.role, ?2 IS NULL OR EXISTS (SELECT 1 FROM app_passwords a WHERE a.id = ?2 AND a.user = u.id), \
                         (SELECT a.last_used FROM app_passwords a WHERE a.id = ?2 AND a.user = u.id) FROM users u WHERE u.id = ?1",
                        rusqlite::params![user, app],
                        |row| Ok(UserRow { disabled: row.get(0)?, role: row.get(1)?, app_row: row.get(2)?, last_used: row.get(3)? }),
                    )
                    .optional()
                })
                .map_err(storage)
        })
        .await
    }

    /// Step 7: the event `basic_signin` (ruling 16) and the `last_used` of the collection row of an app password
    /// (ruling 18), each at most one time in an hour, in one write when both are due. No write when neither is due.
    /// A failed write is a log line and the sign-in goes on, as the use of an API token does: the credential is
    /// verified, and the event waits for the next sign-in. Gives `false` when the row of the app password went after
    /// the read: the delete revokes the password, so the call is `Invalid`.
    async fn basic_signed_in(
        &self,
        user: &str,
        app: Option<String>,
        last_used: Option<i64>,
        protocol: BasicProtocol,
        source: Source,
    ) -> bool {
        let now = self.timer.now_ms();
        let key: EventKey = (user.to_string(), app.clone(), protocol);
        let event_due = self.basic_events.take(&key, now);
        let mut ops = Vec::new();
        if let Some(id) = &app
            && last_used.is_none_or(|at| now.saturating_sub(at) >= HOUR_MS)
        {
            let set: Row = [("last_used".to_string(), DataValue::Int(now))].into_iter().collect();
            match app_passwords() {
                // A record update with full authority, so the user's clients see it.
                Ok(collection) => ops.push(Op::Update { collection, id: id.clone().into(), set }),
                Err(error) => tracing::warn!(error = %error, "the last use of an app password was not written"),
            }
        }
        if !event_due && ops.is_empty() {
            return true;
        }
        let user = user.to_string();
        let written = self
            .blocking(move |auth| {
                Ok(auth
                    .db
                    .system_write(ops, move |tx| {
                        if event_due {
                            let method = if app.is_some() { "app_password" } else { "password" };
                            let fields = EventFields {
                                at: now,
                                user: Some(&user),
                                actor: None,
                                session: None,
                                api_token: None,
                                source: &source,
                                detail: json!({"method": method, "protocol": protocol.as_str(), "appPassword": app}),
                            };
                            record_in(tx, "basic_signin", fields)?;
                        }
                        Ok(())
                    })
                    .map(|_| ()))
            })
            .await;
        let (row_is_there, failure) = match written {
            Ok(Ok(())) => return true,
            Ok(Err(WriteError::NotFound { .. })) => (false, None),
            Ok(Err(error)) => (true, Some(error.to_string())),
            Err(error) => (true, Some(error.to_string())),
        };
        if event_due {
            self.basic_events.give_back(&key, now);
        }
        if let Some(error) = failure {
            tracing::warn!(error = %error, "the sign-in event or the last use of an app password was not written");
        }
        row_is_there
    }
}

#[cfg(test)]
mod tests {
    use super::{BasicMethod, BasicProtocol, Claim, Credential, CredentialCache, UserId, VerifiedUser};

    /// V7: the `Debug` of a filled cache gives the count of ready entries only: no key, no keyed hash of a PHC text,
    /// no id of an app password.
    #[test]
    fn the_cache_holds_no_secret() {
        let cache = CredentialCache::default();
        let now = 1_000;
        let entries = [
            ([1_u8; 32], Credential::Password { phc_mac: [0xAB; 32] }),
            ([2_u8; 32], Credential::AppPassword { id: "01SECRETROWID".into(), protocol: BasicProtocol::Dav }),
        ];
        for (key, credential) in entries {
            let Claim::Lead(flight) = cache.claim(&key, now) else {
                panic!("a new key leads a flight");
            };
            let verified =
                VerifiedUser { id: UserId::from("u1"), role: "member".into(), method: BasicMethod::Password, protocol: BasicProtocol::Dav };
            flight.finish(&Ok(verified), Some(credential), now);
        }
        assert_eq!(cache.len(), 2, "the cache has the two entries");
        assert_eq!(format!("{cache:?}"), "CredentialCache { ready: 2, .. }");
    }
}

#[cfg(all(test, feature = "test-support"))]
mod write_tests {
    use ferrobase_data::{CollectionName, Op, WriteError};
    use serde_json::json;

    use super::BasicProtocol;
    use crate::{
        events::Source,
        test_support::{SettingsPatch, TestAuth},
    };

    /// Runs `sql` (when it is not empty) and the delete of the row `delete` of `app_passwords` in one system write.
    async fn run_sql(auth: &TestAuth, sql: &'static str, delete: Option<String>) {
        let database = auth.database().clone();
        ferrobase_spawn::spawn_blocking(move || {
            let ops = delete
                .map(|id| vec![Op::Delete { collection: CollectionName::parse("app_passwords").expect("the name"), id: id.into() }])
                .unwrap_or_default();
            database.system_write(ops, move |tx| {
                if !sql.is_empty() {
                    tx.execute(sql, [])?;
                }
                Ok::<(), WriteError>(())
            })
        })
        .await
        .expect("the write ends")
        .expect("the write");
    }

    /// The count of events `basic_signin`.
    fn signins(auth: &TestAuth) -> usize {
        auth.events().iter().filter(|event| event.event == "basic_signin").count()
    }

    /// A row of an app password that went after the read is `false` (the call is `Invalid`); the twin, with the row
    /// there, is `true`.
    #[tokio::test]
    async fn a_missing_app_password_row_ends_the_sign_in() {
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let alice = auth.make_user("member").await;
        let signed = auth.sign_in(&alice).await;
        let reply = auth.http().with_bearer(&signed.access_token).post("/api/auth/app-passwords", &json!({"name": "a phone"})).await;
        assert_eq!(reply.status, 200, "R54 answers 200");
        let id = reply.json()["id"].as_str().expect("an id").to_string();
        let service = auth.auth().clone();
        let there = service.basic_signed_in(&alice.id, Some(id.clone()), None, BasicProtocol::Dav, Source::default()).await;
        assert!(there, "the twin: the row is there");
        run_sql(&auth, "", Some(id.clone())).await;
        let gone = service.basic_signed_in(&alice.id, Some(id), None, BasicProtocol::Dav, Source::default()).await;
        assert!(!gone, "the row went after the read");
    }

    /// A write that fails and is no missing row (the table of the events is not there) leaves the sign-in good and
    /// gives the event back, so the next sign-in writes it.
    #[tokio::test]
    async fn a_failed_event_write_does_not_refuse_the_sign_in() {
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let alice = auth.make_user("member").await;
        let service = auth.auth().clone();
        let before = signins(&auth);
        run_sql(&auth, "ALTER TABLE _auth_events RENAME TO _auth_events_off", None).await;
        let kept = service.basic_signed_in(&alice.id, None, None, BasicProtocol::Dav, Source::default()).await;
        run_sql(&auth, "ALTER TABLE _auth_events_off RENAME TO _auth_events", None).await;
        assert!(kept, "the write failed and the sign-in stands");
        assert_eq!(signins(&auth), before, "no event was written");
        let again = service.basic_signed_in(&alice.id, None, None, BasicProtocol::Dav, Source::default()).await;
        assert!(again, "the next sign-in stands");
        assert_eq!(signins(&auth), before + 1, "the failed event was given back, so the next sign-in writes it");
    }
}
