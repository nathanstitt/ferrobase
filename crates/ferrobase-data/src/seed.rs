//! The seed source of a seed run (plan 4d, rulings 2 to 5, 31 and 34): one clock and one ChaCha20 generator for each
//! stream, so each id, each `Date` and each random number of a seed is the same at each run.
//!
//! The source is a value of one run. It holds no `static`: two runs of two environments (two orgs of one process) never
//! share a counter or a stream.
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
};

use rand_chacha::{
    ChaCha20Rng,
    rand_core::{RngCore, SeedableRng},
};
use sha2::{Digest, Sha256};

use crate::{
    database::Clock,
    names::{BUILTIN_PACKAGE, new_ulid},
};

/// `2026-01-01T00:00:00.000Z`: the time part of each id of a seed starts here (ruling 4).
pub const SEED_EPOCH_MS: i64 = 1_767_225_600_000;

/// The label of the format of the seed source (spec 15.3).
pub const SEED_LABEL: &str = "ferrobase-seed/1";

/// The length of one day, for the day of `SeedStart::Today` and `SeedStart::Day`.
const DAY_MS: i64 = 86_400_000;

/// UTC noon after the midnight of a day: where `SeedStart::Today` and `SeedStart::Day` start.
const NOON_MS: i64 = 43_200_000;

/// The stream of the writer of a seeded database (a job id, a file id): the built-in name, which no package can have.
pub(crate) const WRITER_STREAM: &str = BUILTIN_PACKAGE;

/// The most bytes of a key of `seed_row_id`.
const MAX_ROW_KEY_BYTES: usize = 200;

/// Where `Date` of a seed run starts (ruling 18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedStart {
    /// `SEED_EPOCH_MS`: the same dates at each run.
    Fixed,
    /// UTC noon of the UTC day of the run.
    Today,
    /// The system time of the run (`seed.clock = now`).
    Now,
    /// UTC noon of a day: its number of days since 1970-01-01 (`seed.clock = YYYY-MM-DD`).
    Day(i64),
}

impl SeedStart {
    /// `system_now_ms` for `Now`; `SEED_EPOCH_MS` for `Fixed`; UTC noon of the UTC day of `system_now_ms` for `Today`; UTC noon of the day for `Day`.
    ///
    /// Noon and not midnight: at UTC noon the local date is the same day from UTC−11 to UTC+11, so a test that reads its
    /// local date sees the day of the setting.
    #[must_use]
    pub fn start_ms(self, system_now_ms: i64) -> i64 {
        let day = match self {
            SeedStart::Fixed => return SEED_EPOCH_MS,
            SeedStart::Now => return system_now_ms,
            SeedStart::Today => system_now_ms.div_euclid(DAY_MS),
            SeedStart::Day(days) => days,
        };
        day.saturating_mul(DAY_MS).saturating_add(NOON_MS)
    }
}

/// The days since 1970-01-01 of a day `YYYY-MM-DD` (four, two and two ASCII digits), or `None`: another form, a month or a
/// day that the Gregorian calendar does not have, or a year out of 1970 to 9999.
#[must_use]
pub fn day_of_text(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<i64> {
        bytes.get(from..to)?.iter().try_fold(0_i64, |sum, &digit| digit.is_ascii_digit().then(|| sum * 10 + i64::from(digit - b'0')))
    };
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

/// The UTC day `YYYY-MM-DD` of the time `ms`.
#[must_use]
pub fn day_text(ms: i64) -> String {
    let (year, month, day) = civil_from_days(ms.div_euclid(DAY_MS));
    format!("{year:04}-{month:02}-{day:02}")
}

/// The days of `month` (1 to 12) of `year` in the Gregorian calendar.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The days since 1970-01-01 of a Gregorian date (H. Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The Gregorian date of a number of days since 1970-01-01 (H. Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days.saturating_add(719_468);
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The clock of a seed run (ruling 4). It drives `Date`.
///
/// One counter, `ticks`, moves it: a read by code adds 1 ([`SeedClock::tick`]), a jump of the run moves it forward
/// ([`SeedClock::jump_to`]), and a read of the machinery adds nothing ([`Clock::now_ms`]).
pub struct SeedClock {
    start: i64,
    ticks: AtomicI64,
    /// The ticks again, sent at each move: it wakes the waiters of `sleep_until`.
    moved: tokio::sync::watch::Sender<i64>,
    /// The waits of `sleep_until` that did not end (ruling 33). A field of the clock: two runs share none.
    sleeps: Sleeps,
    /// The number of the next wait.
    next_sleep: AtomicU64,
}

impl SeedClock {
    /// A clock whose `Date` starts at `start_ms`.
    #[must_use]
    pub fn new(start_ms: i64) -> SeedClock {
        SeedClock {
            start: start_ms,
            ticks: AtomicI64::new(0),
            moved: tokio::sync::watch::Sender::new(0),
            sleeps: Sleeps::default(),
            next_sleep: AtomicU64::new(0),
        }
    }

    /// One read by code: `ticks += 1`, gives `start + ticks`.
    pub fn tick(&self) -> i64 {
        self.start.saturating_add(self.bump())
    }

    /// The time part of an id now: `SEED_EPOCH_MS + ticks` (no tick).
    #[must_use]
    pub fn id_time_ms(&self) -> i64 {
        SEED_EPOCH_MS.saturating_add(self.ticks.load(Ordering::SeqCst))
    }

    /// Moves `ticks` forward so that `start + ticks >= at_ms`; wakes each `sleep_until` that it reaches. Never back.
    pub fn jump_to(&self, at_ms: i64) {
        self.ticks.fetch_max(at_ms.saturating_sub(self.start), Ordering::SeqCst);
        self.publish();
    }

    /// The time where `Date` of this run starts.
    #[must_use]
    pub fn start_ms(&self) -> i64 {
        self.start
    }

    /// The smallest time that a pending `sleep_until` still has to reach, or `None` (ruling 33): the time that the run
    /// jumps to when its pool is stalled.
    ///
    /// It counts each `sleep_until` on this clock, not only the timers of the call: the waits of the job runner (the next
    /// due job, the backoff after a failed claim) are on the same clock. A drain that jumps to this time can then move
    /// the clock to a due time of a job and not to the timer of the call. It still converges: the pool stays stalled, so
    /// the next jump reaches the next time, and each jump passes at least one wait.
    #[must_use]
    pub fn earliest_sleep(&self) -> Option<i64> {
        let now = Clock::now_ms(self);
        self.sleeps.lock().unwrap_or_else(PoisonError::into_inner).values().copied().filter(|at| *at > now).min()
    }

    /// Adds one to `ticks` and gives the new count.
    fn bump(&self) -> i64 {
        let ticks = self.ticks.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        self.publish();
        ticks
    }

    /// Sends the count to the waiters. The sent value only grows, whatever the order of two threads.
    fn publish(&self) {
        let ticks = self.ticks.load(Ordering::SeqCst);
        self.moved.send_if_modified(|seen| {
            let grew = ticks > *seen;
            if grew {
                *seen = ticks;
            }
            grew
        });
    }
}

impl Clock for SeedClock {
    fn now_ms(&self) -> i64 {
        self.start.saturating_add(self.ticks.load(Ordering::SeqCst))
    }

    fn drives_date(&self) -> bool {
        true
    }

    /// Ends at once when the time has come. It never reads the clock of the system. The wait is known to
    /// [`SeedClock::earliest_sleep`] from this call (not from its first poll) until it ends or is dropped.
    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let mut moved = self.moved.subscribe();
        let start = self.start;
        let registered = Registered::new(&self.sleeps, self.next_sleep.fetch_add(1, Ordering::SeqCst), at_ms);
        Box::pin(async move {
            let _registered = registered;
            // The sender lives as long as the clock; a clock that is gone never reaches the time.
            if moved.wait_for(|ticks| start.saturating_add(*ticks) >= at_ms).await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }
}

/// The pending waits of one clock, by the number of each: the time that it waits for.
type Sleeps = Arc<Mutex<BTreeMap<u64, i64>>>;

/// The clock of the calls of the seed pool of an in-place run (plan 4d, Task 6). The database of an in-place run keeps the
/// clock of the system, and nobody jumps its seed clock, so the timers of an `after` run or a job of the seed pool cannot
/// wait on the seed clock (they would wait for ever) or on the system clock with a time of the seed (they would end at
/// once: the seed time is far behind the system time). This clock gives the seed time as `now_ms`, and a wait of `n` ms of
/// seed time ends after `n` ms of the inner clock.
pub struct SeedRealTimers {
    seed: Arc<SeedClock>,
    inner: Arc<dyn Clock>,
}

impl SeedRealTimers {
    /// The clock of `seed` with the waits of `inner` (the clock of the system in the binary).
    #[must_use]
    pub fn new(seed: Arc<SeedClock>, inner: Arc<dyn Clock>) -> SeedRealTimers {
        SeedRealTimers { seed, inner }
    }
}

impl Clock for SeedRealTimers {
    fn now_ms(&self) -> i64 {
        Clock::now_ms(self.seed.as_ref())
    }

    fn drives_date(&self) -> bool {
        true
    }

    /// The rest is the seed time that is still to pass, read once at the call: the inner clock waits for as long. When the
    /// wait ends, the seed clock moves to `at_ms`, so `Date` after the wait shows the time that passed.
    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let rest = at_ms.saturating_sub(Clock::now_ms(self.seed.as_ref()));
        let waited = self.inner.sleep_until(self.inner.now_ms().saturating_add(rest.max(0)));
        let seed = self.seed.clone();
        Box::pin(async move {
            waited.await;
            seed.jump_to(at_ms);
        })
    }
}

/// One entry of the pending waits of a clock. Its drop removes it, so a wait that ends or is dropped is gone.
struct Registered {
    sleeps: Sleeps,
    number: u64,
}

impl Registered {
    fn new(sleeps: &Sleeps, number: u64, at_ms: i64) -> Registered {
        sleeps.lock().unwrap_or_else(PoisonError::into_inner).insert(number, at_ms);
        Registered { sleeps: sleeps.clone(), number }
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        self.sleeps.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.number);
    }
}

/// The seed source of one seed run of one environment (rulings 2, 34). A stream `p` of the source is the generator of the
/// label `<env>/<p>`.
pub struct SeedSource {
    env: String,
    clock: Arc<SeedClock>,
    streams: Mutex<BTreeMap<String, ChaCha20Rng>>,
}

impl SeedSource {
    /// A source for the environment `env`, whose `Date` starts at `start_ms`.
    #[must_use]
    pub fn new(start_ms: i64, env: &str) -> SeedSource {
        SeedSource { env: env.to_string(), clock: Arc::new(SeedClock::new(start_ms)), streams: Mutex::new(BTreeMap::new()) }
    }

    /// The name of the environment.
    #[must_use]
    pub fn env(&self) -> &str {
        &self.env
    }

    /// The clock of the run.
    #[must_use]
    pub fn clock(&self) -> Arc<SeedClock> {
        self.clock.clone()
    }

    /// Fills `bytes` from the stream `stream`.
    pub fn fill(&self, stream: &str, bytes: &mut [u8]) {
        let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        let env = &self.env;
        streams.entry(stream.to_string()).or_insert_with(|| ChaCha20Rng::from_seed(stream_seed(env, stream))).fill_bytes(bytes);
    }

    /// A number in [0, 1): `(next_u64 >> 11) as f64 * 2^-53` of the stream.
    pub fn next_f64(&self, stream: &str) -> f64 {
        let mut bytes = [0_u8; 8];
        self.fill(stream, &mut bytes);
        // The 53 high bits, in two exact parts: 21 bits and 32 bits.
        let [h0, h1, h2, h3, l0, l1, l2, l3] = (u64::from_le_bytes(bytes) >> 11).to_be_bytes();
        let high = f64::from(u32::from_be_bytes([h0, h1, h2, h3]));
        let low = f64::from(u32::from_be_bytes([l0, l1, l2, l3]));
        (high * 4_294_967_296.0 + low) / 9_007_199_254_740_992.0
    }

    /// A ULID of code (`newId()`): one tick; the time `SEED_EPOCH_MS + ticks`; 10 bytes of `stream`.
    ///
    /// The tick and the draw are two steps, not one atomic step. The result is the same at each run only when one call
    /// at a time uses the source, which the serial seed pool gives (ruling 32).
    pub fn new_id(&self, stream: &str) -> String {
        let ticks = self.clock.bump();
        self.id_of(SEED_EPOCH_MS.saturating_add(ticks), stream)
    }

    /// A ULID of the writer (a job, a file): no tick; the time `id_time_ms()`; 10 bytes of the stream `ferrobase`.
    #[must_use]
    pub fn writer_id(&self) -> String {
        self.id_of(self.clock.id_time_ms(), WRITER_STREAM)
    }

    /// The ULID of the time `time_ms` and 10 bytes of `stream`.
    fn id_of(&self, time_ms: i64, stream: &str) -> String {
        let mut random = [0_u8; 10];
        self.fill(stream, &mut random);
        // The time is `SEED_EPOCH_MS` plus a count that only grows, so it is never negative.
        new_ulid(time_ms.cast_unsigned(), random)
    }

    /// The count of ticks, for the `Debug` text.
    fn ticks(&self) -> i64 {
        self.clock.ticks.load(Ordering::SeqCst)
    }
}

impl std::fmt::Debug for SeedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeedSource").field("start", &self.clock.start).field("ticks", &self.ticks()).finish_non_exhaustive()
    }
}

/// The 32-byte seed of the stream `stream` of `env`: SHA-256 of `ferrobase-seed/1/<env>/<stream>` (ruling 34).
#[must_use]
pub fn stream_seed(env: &str, stream: &str) -> [u8; 32] {
    Sha256::digest(format!("{SEED_LABEL}/{env}/{stream}").as_bytes()).into()
}

/// The ULID with the time `SEED_EPOCH_MS` and the first 10 bytes of the SHA-256 of `label`.
fn hashed_id(label: &str) -> String {
    let digest: [u8; 32] = Sha256::digest(label.as_bytes()).into();
    let mut random = [0_u8; 10];
    random.copy_from_slice(&digest[..10]);
    new_ulid(SEED_EPOCH_MS.cast_unsigned(), random)
}

/// The id of a seeded user with no given id (ruling 5).
#[must_use]
pub fn seed_user_id(email: &str) -> String {
    hashed_id(&format!("{SEED_LABEL}/user/{}", email.to_lowercase()))
}

/// `ctx.id(key)` (ruling 31); `None` for a key that is empty, above 200 bytes or has a control character.
#[must_use]
pub fn seed_row_id(package: &str, env: &str, key: &str) -> Option<String> {
    if key.is_empty() || key.len() > MAX_ROW_KEY_BYTES || key.chars().any(char::is_control) {
        return None;
    }
    Some(hashed_id(&format!("{SEED_LABEL}/row/{package}/{env}/{key}")))
}
