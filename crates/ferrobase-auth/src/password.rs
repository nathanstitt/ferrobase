//! Passwords (spec 13, 14.1): the Argon2id hash as a PHC text, the check of a password against a stored text (or the
//! dummy hash when there is none), the bounded queue of the hash, the password rules, and the check of an imported
//! hash (`passwordHash`).
//!
//! A hash runs on a blocking thread, in the memory of its hash slot, which the hasher keeps and uses again: the hash
//! memory of the process is that of `auth.hashConcurrency` hashes, whatever the number of threads that ran one (the
//! measurement of Task 37). At most `auth.hashConcurrency` hashes run at a time; at most [`QUEUE`] calls wait
//! for one; the next call gets 503 `busy` with `retryAfter` [`BUSY_RETRY_SECONDS`]. A check and a hash share the queue.
//! A call holds its place (its [`Ticket`] and its hash slot) until its hash ends on the blocking thread, also when the
//! caller goes away first (review 8, item 1). One name has at most [`QUEUE_PER_NAME`] calls in the queue at a time,
//! and one client address at most [`QUEUE_PER_ADDRESS`] (review 8, item 6): one client cannot fill the queue alone.
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use argon2::{ARGON2ID_IDENT, Algorithm, Argon2, Block, Params, PasswordHash, Version};
use ipnet::IpNet;
use subtle::ConstantTimeEq;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use unicode_normalization::UnicodeNormalization;
use zeroize::Zeroizing;

use crate::{AuthError, AuthResult, names::normal, random, settings::AuthSettings};

/// The most calls that wait for a hash (spec 13).
pub const QUEUE: usize = 32;

/// The `retryAfter` of `busy`, in seconds (spec 13).
pub const BUSY_RETRY_SECONDS: u64 = 2;

/// The most calls of one name in the queue (running or waiting) at a time (review 8, item 6).
pub const QUEUE_PER_NAME: usize = 2;

/// The most calls of one client address in the queue (running or waiting) at a time (review 8, item 6).
pub const QUEUE_PER_ADDRESS: usize = 4;

/// The most bytes of a password (spec 13).
pub const MAX_PASSWORD_BYTES: usize = 256;

/// The bytes of a salt (spec 13).
pub const SALT_BYTES: usize = 16;

/// The bytes of the output of a hash (spec 13).
pub const OUTPUT_BYTES: usize = 32;

/// The largest parameters that a stored or imported text may have: the largest values of the settings (spec 24.3).
/// A larger text would let one check take more memory or time than any setting allows.
const MAX_MEMORY_KIB: u32 = 4_194_304;
const MAX_ITERATIONS: u32 = 100;
const MAX_LANES: u32 = 16;

/// The fixed text that the dummy hash hashes. It is no secret: no account has it.
const DUMMY_TEXT: &[u8] = b"ferrobase dummy password, for the same work in each case";

/// The common list as zlib data: one password on each line, in the normal form (NFKC, lower case), sorted by bytes.
/// `crates/ferrobase-auth/NOTICE` names its source, its version, how it was made, and its licence.
static COMMON_ZLIB: &[u8] = include_bytes!("common_passwords.zlib");

/// The most bytes of the inflated list. The list has about 1.2 MB; more is a damaged file.
const COMMON_MAX_BYTES: usize = 4 * 1024 * 1024;

/// The inflated text of the common list, or `None` when the embedded data does not inflate to UTF-8 text.
static COMMON_TEXT: LazyLock<Option<String>> = LazyLock::new(|| {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(COMMON_ZLIB, COMMON_MAX_BYTES)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
});

/// The entries of the common list; empty when it does not load ([`Hasher::new`] then refuses to start).
static COMMON: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    LazyLock::force(&COMMON_TEXT).as_deref().map_or_else(Vec::new, |text| text.lines().filter(|line| !line.is_empty()).collect())
});

/// The embedded list of common passwords, in the normal form (NFKC, lower case), sorted by bytes (spec 13): the
/// 100 000 most common passwords of a public list, and each entry of 12 or more characters of its top million.
#[must_use]
pub fn common_passwords() -> &'static [&'static str] {
    &COMMON
}

/// The names of a user that a password must not equal (spec 13).
#[derive(Debug, Clone, Copy)]
pub struct UserNames<'a> {
    /// The email, if any.
    pub email: Option<&'a str>,
    /// The username, if any.
    pub username: Option<&'a str>,
    /// The shown name (it can be empty).
    pub name: &'a str,
}

/// The result of a check of a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verified {
    /// The password does not match, or there was no stored text.
    Wrong,
    /// The password matches. `rehash` is true when the stored text has other parameters than the settings: the caller
    /// stores a new hash (spec 13).
    Right {
        /// Store a new hash.
        rehash: bool,
    },
}

/// A function that each hash calls on its blocking thread before it starts (the tests hold a hash with it).
#[cfg(feature = "test-support")]
pub type Gate = Arc<dyn Fn() + Send + Sync>;

/// Who a call is for, to share the queue (review 8, item 6): the keyed hash of the normal form of the name (as the
/// throttle has it), and the client address as [`crate::http::address::limit_key`] gives it. `None` counts nowhere.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueKeys {
    /// The keyed hash of the name.
    pub name: Option<[u8; 32]>,
    /// The client address.
    pub address: Option<IpNet>,
}

/// The calls in the queue for each name and each address.
#[derive(Default)]
struct Shares {
    names: HashMap<[u8; 32], usize>,
    addresses: HashMap<IpNet, usize>,
}

/// The count of one call in [`Shares`]; dropping it takes the call out.
struct Share {
    shares: Arc<Mutex<Shares>>,
    keys: QueueKeys,
}

impl Drop for Share {
    fn drop(&mut self) {
        let mut shares = self.shares.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(name) = self.keys.name {
            leave(&mut shares.names, name);
        }
        if let Some(address) = self.keys.address {
            leave(&mut shares.addresses, address);
        }
    }
}

fn leave<K: std::hash::Hash + Eq>(map: &mut HashMap<K, usize>, key: K) {
    if let Some(count) = map.get_mut(&key) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            map.remove(&key);
        }
    }
}

/// A place in the queue: [`Hasher::admit`] gives it, and a check or a hash with it keeps it until its hash ends.
pub struct Ticket {
    _admitted: OwnedSemaphorePermit,
    _share: Share,
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ticket(..)")
    }
}

/// The password hash of the server: the parameters of the settings, the dummy hash, and the queue.
pub struct Hasher {
    params: Params,
    /// The largest parameters of an imported text: 2 times each setting, at most the largest value (review 8, item 3).
    import_max: (u32, u32, u32),
    min_length: usize,
    concurrency: usize,
    dummy: String,
    /// One permit for each hash that runs.
    running: Arc<Semaphore>,
    /// One permit for each call that runs or waits: `concurrency + QUEUE`.
    admitted: Arc<Semaphore>,
    /// The memory of each hash slot (one for each permit of `running`), kept and used again (the measurement of Task
    /// 37): a hash that took new memory on each blocking thread left 19 MiB in the allocator for each thread.
    memory: Arc<Mutex<Vec<Vec<Block>>>>,
    shares: Arc<Mutex<Shares>>,
    runs: Arc<AtomicU64>,
    /// The gate of the tests: each hash calls it before it starts. A test sets it on a running service (plan dav-1a,
    /// Task 4), so it is behind a lock of this instance.
    #[cfg(feature = "test-support")]
    gate: Mutex<Option<Gate>>,
    /// The count of calls that [`Hasher::admit`] let in, for the tests: a test waits on it for a full queue.
    #[cfg(feature = "test-support")]
    admits: tokio::sync::watch::Sender<u64>,
}

impl std::fmt::Debug for Hasher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hasher").field("params", &self.params).field("min_length", &self.min_length).finish_non_exhaustive()
    }
}

/// The parameters of a stored text, and its salt and output.
struct Stored {
    params: Params,
    salt: Vec<u8>,
    output: Vec<u8>,
}

impl Hasher {
    /// The hasher of `settings`. It makes the dummy hash with the current parameters (spec 14.1).
    ///
    /// # Errors
    ///
    /// `storage` when the parameters are not valid, the system gives no random bytes, or the embedded list of common
    /// passwords does not load (the rules never run without it).
    pub fn new(settings: &AuthSettings) -> AuthResult<Hasher> {
        if COMMON.is_empty() {
            return Err(AuthError::storage("the embedded list of common passwords does not load: the binary is damaged"));
        }
        let params = Params::new(settings.argon2_memory_kib, settings.argon2_iterations, settings.argon2_lanes, Some(OUTPUT_BYTES))
            .map_err(|error| AuthError::storage(format!("the Argon2 parameters are not valid: {error}")))?;
        let dummy = hash_now(&params, DUMMY_TEXT, &mut Vec::new())?;
        let concurrency = usize::try_from(settings.hash_concurrency).unwrap_or(1).max(1);
        let twice = |value: u32, max: u32| value.saturating_mul(2).min(max);
        Ok(Hasher {
            import_max: (twice(params.m_cost(), MAX_MEMORY_KIB), twice(params.t_cost(), MAX_ITERATIONS), twice(params.p_cost(), MAX_LANES)),
            params,
            min_length: usize::try_from(settings.password_min_length).unwrap_or(usize::MAX),
            concurrency,
            dummy,
            running: Arc::new(Semaphore::new(concurrency)),
            admitted: Arc::new(Semaphore::new(concurrency + QUEUE)),
            memory: Arc::new(Mutex::new((0..concurrency).map(|_| Vec::new()).collect())),
            shares: Arc::default(),
            runs: Arc::new(AtomicU64::new(0)),
            #[cfg(feature = "test-support")]
            gate: Mutex::new(None),
            #[cfg(feature = "test-support")]
            admits: tokio::sync::watch::Sender::new(0),
        })
    }

    /// The hasher with a function that each hash calls before it starts.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_gate(mut self, gate: Gate) -> Hasher {
        *self.gate.get_mut().unwrap_or_else(PoisonError::into_inner) = Some(gate);
        self
    }

    /// Sets or clears the function that each hash calls before it starts. A hash that started before the call keeps
    /// the gate that it read.
    #[cfg(feature = "test-support")]
    pub fn set_gate(&self, gate: Option<Gate>) {
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = gate;
    }

    /// The count of calls that [`Hasher::admit`] let in since the start. It only goes up: a test waits on it, with
    /// `wait_for`, until a number of calls hold a place in the queue.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn admits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.admits.subscribe()
    }

    /// A place in the queue for a call of `keys`. Take it before other work that the call does, so that a full queue
    /// answers at once.
    ///
    /// # Errors
    ///
    /// `rate_limited` (429, `retryAfter` 2) when the name has [`QUEUE_PER_NAME`] calls in the queue or the address
    /// has [`QUEUE_PER_ADDRESS`]; `busy` (503, `retryAfter` 2) when the queue is full.
    pub fn admit(&self, keys: &QueueKeys) -> AuthResult<Ticket> {
        let share = {
            let mut shares = self.shares.lock().unwrap_or_else(PoisonError::into_inner);
            let name_full = keys.name.is_some_and(|name| shares.names.get(&name).copied().unwrap_or(0) >= QUEUE_PER_NAME);
            let address_full =
                keys.address.is_some_and(|address| shares.addresses.get(&address).copied().unwrap_or(0) >= QUEUE_PER_ADDRESS);
            if name_full || address_full {
                let mut error = AuthError::new(
                    "rate_limited",
                    429,
                    format!("too many attempts; try again in {BUSY_RETRY_SECONDS} seconds: this sign-in waits for its earlier tries"),
                );
                error.retry_after = Some(BUSY_RETRY_SECONDS);
                return Err(error);
            }
            if let Some(name) = keys.name {
                *shares.names.entry(name).or_default() += 1;
            }
            if let Some(address) = keys.address {
                *shares.addresses.entry(address).or_default() += 1;
            }
            Share { shares: self.shares.clone(), keys: keys.clone() }
        };
        let Ok(admitted) = self.admitted.clone().try_acquire_owned() else {
            let mut error = AuthError::new("busy", 503, "the server is busy with password checks; try again");
            error.retry_after = Some(BUSY_RETRY_SECONDS);
            return Err(error);
        };
        #[cfg(feature = "test-support")]
        self.admits.send_modify(|count| *count += 1);
        Ok(Ticket { _admitted: admitted, _share: share })
    }

    /// The PHC text of `password` (made NFKC first), with a new salt.
    ///
    /// # Errors
    ///
    /// `invalid_request` (400) for a password of more than [`MAX_PASSWORD_BYTES`] bytes, before the queue; `busy` (503,
    /// `retryAfter` 2) when the queue is full; `storage` when the hash fails.
    pub async fn hash(&self, password: &str) -> AuthResult<String> {
        long_password(password)?;
        let ticket = self.admit(&QueueKeys::default())?;
        self.hash_with(ticket, password).await
    }

    /// As [`Hasher::hash`], on the place `ticket` of [`Hasher::admit`].
    ///
    /// # Errors
    ///
    /// As [`Hasher::hash`].
    pub async fn hash_with(&self, ticket: Ticket, password: &str) -> AuthResult<String> {
        long_password(password)?;
        let input = nfkc(password);
        let params = self.params.clone();
        self.run(ticket, move |memory| hash_now(&params, input.as_bytes(), memory)).await
    }

    /// Checks `password` (made NFKC first) against the stored text `phc`. With no stored text, it checks against the
    /// dummy hash and gives [`Verified::Wrong`], so each case runs exactly one hash (spec 14.1). A stored text that
    /// does not parse also runs the dummy hash and gives `Wrong`; the log says so, with no part of the text.
    ///
    /// # Errors
    ///
    /// `invalid_request` (400) for a password of more than [`MAX_PASSWORD_BYTES`] bytes, before the queue; `busy` (503,
    /// `retryAfter` 2) when the queue is full; `storage` when the hash fails.
    pub async fn verify(&self, password: &str, phc: Option<&str>) -> AuthResult<Verified> {
        long_password(password)?;
        let ticket = self.admit(&QueueKeys::default())?;
        self.verify_with(ticket, password, phc).await
    }

    /// As [`Hasher::verify`], on the place `ticket` of [`Hasher::admit`].
    ///
    /// # Errors
    ///
    /// As [`Hasher::verify`].
    pub async fn verify_with(&self, ticket: Ticket, password: &str, phc: Option<&str>) -> AuthResult<Verified> {
        long_password(password)?;
        let input = nfkc(password);
        let stored = match phc.map(parse) {
            Some(Ok(stored)) => Some(stored),
            Some(Err(problem)) => {
                tracing::error!(problem, "a stored password hash does not parse; the check uses the dummy hash");
                None
            }
            None => None,
        };
        let (target, real) = match stored {
            Some(stored) => (stored, true),
            None => (parse(&self.dummy).map_err(|problem| AuthError::storage(format!("the dummy hash: {problem}")))?, false),
        };
        let current = self.params.clone();
        self.run(ticket, move |memory| {
            let mut output = Zeroizing::new(vec![0_u8; target.output.len()]);
            Argon2::new(Algorithm::Argon2id, Version::V0x13, target.params.clone())
                .hash_password_into_with_memory(input.as_bytes(), &target.salt, &mut output, blocks_for(memory, &target.params))
                .map_err(|error| AuthError::storage(format!("the password check failed: {error}")))?;
            let same: bool = output.as_slice().ct_eq(&target.output).into();
            Ok(if real && same { Verified::Right { rehash: !same_params(&target.params, &current) } } else { Verified::Wrong })
        })
        .await
    }

    /// The number of hashes that ran (made and checked), for the tests.
    #[must_use]
    pub fn hashes_run(&self) -> u64 {
        self.runs.load(Ordering::SeqCst)
    }

    /// The bytes of hash memory that the hasher holds for its slots, for the tests.
    #[must_use]
    pub fn memory_held(&self) -> usize {
        let memory = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
        memory.iter().map(Vec::len).sum::<usize>() * std::mem::size_of::<Block>()
    }

    /// The calls that hold a hash slot now.
    #[must_use]
    pub fn running(&self) -> usize {
        self.concurrency - self.running.available_permits()
    }

    /// The calls that wait for a hash slot now.
    #[must_use]
    pub fn waiting(&self) -> usize {
        (self.concurrency + QUEUE - self.admitted.available_permits()).saturating_sub(self.running())
    }

    /// The rules of spec 13: at least `auth.passwordMinLength` characters (of the NFKC form), at most
    /// [`MAX_PASSWORD_BYTES`] bytes, not in the common list (in lower case), and not equal to the user's email,
    /// username or name (in the normal form of section 5.3). The message says which rule failed and never quotes the
    /// password.
    ///
    /// # Errors
    ///
    /// `weak_password` (422).
    pub fn check_rules(&self, password: &str, user: &UserNames<'_>) -> AuthResult<()> {
        let weak = |rule: String| AuthError::new("weak_password", 422, rule);
        if password.len() > MAX_PASSWORD_BYTES {
            return Err(weak(format!("a password has at most {MAX_PASSWORD_BYTES} bytes")));
        }
        let form = nfkc(password);
        if form.chars().count() < self.min_length {
            return Err(weak(format!("a password has at least {} characters", self.min_length)));
        }
        let lower = Zeroizing::new(form.to_lowercase());
        if COMMON.binary_search(&lower.as_str()).is_ok() {
            return Err(weak("the password is one of the most common passwords".to_string()));
        }
        let same = Zeroizing::new(normal(password));
        for (field, value) in [("email", user.email), ("username", user.username), ("name", Some(user.name))] {
            let Some(value) = value else { continue };
            let value = normal(value);
            if !value.is_empty() && bool::from(value.as_bytes().ct_eq(same.as_bytes())) {
                return Err(weak(format!("the password equals your {field}")));
            }
        }
        Ok(())
    }

    /// Checks an imported hash (`passwordHash`): an Argon2id PHC text, version 0x13, whose parameters are at or above
    /// the settings and at most 2 times each setting (never above the largest values that the settings allow; review
    /// 8, item 3), with a salt of at least
    /// [`SALT_BYTES`] bytes and an output of 32 to 64 bytes. The message never quotes the text.
    ///
    /// # Errors
    ///
    /// `invalid_request` (400), with the rule that failed.
    pub fn check_phc(&self, phc: &str) -> AuthResult<()> {
        let refused = |rule: &str| AuthError::new("invalid_request", 400, format!("passwordHash: {rule}"));
        let stored = parse(phc).map_err(refused)?;
        let (got, min) = (&stored.params, &self.params);
        if got.m_cost() < min.m_cost() || got.t_cost() < min.t_cost() || got.p_cost() < min.p_cost() {
            return Err(refused(&format!(
                "the parameters must be at least m={}, t={}, p={} (the settings)",
                min.m_cost(),
                min.t_cost(),
                min.p_cost()
            )));
        }
        let (m, t, p) = self.import_max;
        if got.m_cost() > m || got.t_cost() > t || got.p_cost() > p {
            return Err(refused(&format!("the parameters must be at most m={m}, t={t}, p={p} (2 times the settings)")));
        }
        if stored.salt.len() < SALT_BYTES {
            return Err(refused(&format!("the salt must have at least {SALT_BYTES} bytes")));
        }
        if stored.output.len() < OUTPUT_BYTES {
            return Err(refused(&format!("the hash must have at least {OUTPUT_BYTES} bytes")));
        }
        Ok(())
    }

    /// Runs `work` on a blocking thread behind the queue, with the memory of a free hash slot.
    /// The ticket and the hash slot move into the blocking closure: they stay taken until the hash ends, also when the
    /// caller drops this future first (review 8, item 1).
    async fn run<T: Send + 'static>(
        &self,
        ticket: Ticket,
        work: impl FnOnce(&mut Vec<Block>) -> AuthResult<T> + Send + 'static,
    ) -> AuthResult<T> {
        let running = self.running.clone().acquire_owned().await.map_err(|_| AuthError::storage("the password hash queue is closed"))?;
        let runs = self.runs.clone();
        let slots = self.memory.clone();
        #[cfg(feature = "test-support")]
        let gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner).clone();
        ferrobase_spawn::spawn_blocking(move || {
            let _held = (ticket, running);
            #[cfg(feature = "test-support")]
            if let Some(gate) = gate {
                gate();
            }
            runs.fetch_add(1, Ordering::SeqCst);
            // The holder of a permit of `running` finds a free slot: there is one slot for each permit.
            let mut memory = slots.lock().unwrap_or_else(PoisonError::into_inner).pop().unwrap_or_default();
            let result = work(&mut memory);
            // The memory held values made from the password: erase it before the slot goes back.
            memory.iter_mut().for_each(|block| *block = Block::new());
            slots.lock().unwrap_or_else(PoisonError::into_inner).push(memory);
            result
        })
        .await
        .map_err(|error| AuthError::storage(format!("the password hash did not end: {error}")))?
    }
}

/// `invalid_request` for a password of more than [`MAX_PASSWORD_BYTES`] bytes (of the input, before NFKC).
fn long_password(password: &str) -> AuthResult<()> {
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(AuthError::new("invalid_request", 400, format!("a password has at most {MAX_PASSWORD_BYTES} bytes")));
    }
    Ok(())
}

/// The NFKC form of a password, erased on drop.
fn nfkc(password: &str) -> Zeroizing<String> {
    Zeroizing::new(password.nfkc().collect())
}

/// The first blocks of `memory` that a hash with `params` uses; `memory` grows to them first, and never shrinks.
fn blocks_for<'a>(memory: &'a mut Vec<Block>, params: &Params) -> &'a mut [Block] {
    let count = params.block_count();
    if memory.len() < count {
        memory.resize_with(count, Block::new);
    }
    &mut memory[..count]
}

/// One Argon2id hash of `input` with a new salt, on this thread, in `memory`: its PHC text.
fn hash_now(params: &Params, input: &[u8], memory: &mut Vec<Block>) -> AuthResult<String> {
    let failed = |error: argon2::Error| AuthError::storage(format!("the password hash failed: {error}"));
    let salt = Zeroizing::new(random::bytes::<SALT_BYTES>()?);
    let mut output = Zeroizing::new([0_u8; OUTPUT_BYTES]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params.clone())
        .hash_password_into_with_memory(input, salt.as_slice(), output.as_mut_slice(), blocks_for(memory, params))
        .map_err(failed)?;
    // The PHC string form of Argon2 (standard base64 with no padding), as `PasswordHasher` writes it.
    Ok(format!(
        "${ARGON2ID_IDENT}$v=19$m={},t={},p={}${}${}",
        params.m_cost(),
        params.t_cost(),
        params.p_cost(),
        data_encoding::BASE64_NOPAD.encode(salt.as_slice()),
        data_encoding::BASE64_NOPAD.encode(output.as_slice())
    ))
}

/// The parts of an Argon2id text of version 0x13 with parameters in the bounds of the settings. The problem never
/// quotes the text.
fn parse(phc: &str) -> Result<Stored, &'static str> {
    let hash = PasswordHash::new(phc).map_err(|_| "the text is not a PHC text")?;
    if hash.algorithm != ARGON2ID_IDENT {
        return Err("the algorithm must be argon2id");
    }
    if hash.version != Some(0x13) {
        return Err("the version must be v=19");
    }
    let params = Params::try_from(&hash).map_err(|_| "the parameters are not valid Argon2 parameters")?;
    if !params.keyid().is_empty() || !params.data().is_empty() {
        return Err("the text must have no keyid and no data");
    }
    if params.m_cost() > MAX_MEMORY_KIB || params.t_cost() > MAX_ITERATIONS || params.p_cost() > MAX_LANES {
        return Err("the parameters are above the largest values of the settings");
    }
    let salt = hash.salt.as_ref().map(|salt| salt.as_ref().to_vec()).ok_or("the text has no salt")?;
    let output = hash.hash.as_ref().map(|output| output.as_bytes().to_vec()).ok_or("the text has no hash")?;
    if output.len() > 64 {
        return Err("the hash has more than 64 bytes");
    }
    Ok(Stored { params, salt, output })
}

/// True when a stored text has the parameters of the settings and an output of [`OUTPUT_BYTES`].
fn same_params(stored: &Params, current: &Params) -> bool {
    stored.m_cost() == current.m_cost()
        && stored.t_cost() == current.t_cost()
        && stored.p_cost() == current.p_cost()
        && stored.output_len() == Some(OUTPUT_BYTES)
}
