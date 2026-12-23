//! The limit of each credential of the v1 data API (plan remote-cli-1, ruling 21): a token bucket of 50 requests a
//! second with a burst of 200 (the rate of one sync socket), and at most 16 requests in flight. The map of the
//! credentials is a field of the API value, not a state of the process; it holds at most 10,000 credentials and drops
//! the one with the oldest last use when it is full. It is in memory only: a restart starts it empty (a rate limit,
//! not a record).
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ferrobase_sync::limits::{MAX_CALLS_IN_FLIGHT, RATE_BURST, RATE_PER_SECOND, TokenBucket};

/// The time source of the limits. It is monotonic, as the socket's `Instant`: a step back of the wall clock does not
/// stop the refill of a bucket, and a step forward does not fill it.
pub trait LimitTime: Send + Sync {
    /// The time since a fixed start.
    fn elapsed(&self) -> Duration;
}

/// The time since the start of the API, from `Instant`.
#[derive(Debug, Clone, Copy)]
pub struct SinceStart(Instant);

impl SinceStart {
    /// The source that starts now.
    #[must_use]
    pub fn now() -> SinceStart {
        SinceStart(Instant::now())
    }
}

impl LimitTime for SinceStart {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
}

/// The numbers of the limit. They are constants of the server, not settings (the plan adds no settings key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitSettings {
    /// The requests that a credential may send each second, on average.
    pub rate_per_second: u32,
    /// The requests that a credential may send at once, after a pause.
    pub burst: u32,
    /// The requests of a credential that may run at the same time.
    pub in_flight: usize,
    /// The most credentials that the map holds.
    pub tracked: usize,
}

impl LimitSettings {
    /// The values of ruling 21: 50 a second, a burst of 200, 16 in flight, 10,000 credentials.
    pub const STANDARD: LimitSettings =
        LimitSettings { rate_per_second: RATE_PER_SECOND, burst: RATE_BURST, in_flight: MAX_CALLS_IN_FLIGHT, tracked: 10_000 };
}

/// The state of one credential.
struct Entry {
    bucket: TokenBucket,
    /// The requests in flight; each [`InFlight`] guard holds a clone and gives its place back at its drop.
    running: Arc<AtomicUsize>,
    last_use: Duration,
}

/// The limits of the credentials of one API value.
pub struct CredentialLimits {
    settings: LimitSettings,
    entries: Mutex<HashMap<String, Entry>>,
}

/// A request that the limit let in: it holds one place of its credential until it drops, on each way out (also a
/// panic that unwinds).
#[derive(Debug)]
pub struct InFlight {
    running: Arc<AtomicUsize>,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.running.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Why the limit refused a request: the answer is 429 `rate_limited` with `Retry-After: 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitRefusal {
    /// The bucket of the credential is empty.
    Rate,
    /// The credential has the most requests in flight.
    InFlight,
}

impl CredentialLimits {
    /// An empty map with `settings`.
    #[must_use]
    pub fn new(settings: LimitSettings) -> CredentialLimits {
        CredentialLimits { settings, entries: Mutex::new(HashMap::new()) }
    }

    /// Counts one request of `credential` (the binding id) at the time `now` of the clock of the API. A credential that
    /// the map does not hold gets a full bucket; when the map is full, the entry with the oldest last use goes first
    /// (an entry with no request in flight before one with a request in flight).
    ///
    /// # Errors
    ///
    /// [`LimitRefusal::InFlight`] when the credential has the most requests in flight (no token is taken then);
    /// [`LimitRefusal::Rate`] when its bucket is empty.
    pub fn admit(&self, credential: &str, now: Duration) -> Result<InFlight, LimitRefusal> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if !entries.contains_key(credential) {
            while entries.len() >= self.settings.tracked.max(1) {
                let oldest = entries
                    .iter()
                    .min_by_key(|(_, entry)| (entry.running.load(Ordering::SeqCst) > 0, entry.last_use))
                    .map(|(key, _)| key.clone());
                match oldest {
                    Some(key) => entries.remove(&key),
                    None => break,
                };
            }
            let bucket = TokenBucket::new(self.settings.rate_per_second, self.settings.burst, now);
            entries.insert(credential.to_owned(), Entry { bucket, running: Arc::new(AtomicUsize::new(0)), last_use: now });
        }
        let Some(entry) = entries.get_mut(credential) else { return Err(LimitRefusal::Rate) };
        entry.last_use = entry.last_use.max(now);
        if entry.running.load(Ordering::SeqCst) >= self.settings.in_flight {
            return Err(LimitRefusal::InFlight);
        }
        if !entry.bucket.try_take(now) {
            return Err(LimitRefusal::Rate);
        }
        entry.running.fetch_add(1, Ordering::SeqCst);
        Ok(InFlight { running: entry.running.clone() })
    }

    /// The count of the credentials that the map holds.
    #[must_use]
    pub fn tracked(&self) -> usize {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// True when the map holds `credential`.
    #[must_use]
    pub fn holds(&self, credential: &str) -> bool {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner).contains_key(credential)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// L1: a new credential has the burst; the next request in the same instant is refused. A twin credential is not.
    #[test]
    fn the_burst_then_a_refusal() {
        let limits = CredentialLimits::new(LimitSettings { in_flight: usize::MAX, ..LimitSettings::STANDARD });
        let mut held = Vec::new();
        for _ in 0..LimitSettings::STANDARD.burst {
            held.push(limits.admit("t:a", at(1_000)).expect("a request of the burst"));
        }
        assert_eq!(limits.admit("t:a", at(1_000)).map(|_| ()), Err(LimitRefusal::Rate));
        assert!(limits.admit("t:b", at(1_000)).is_ok(), "another credential has its own bucket");
    }

    /// L2: one second of the clock gives 50 more requests, and not 51.
    #[test]
    fn a_second_refills_the_rate() {
        let limits = CredentialLimits::new(LimitSettings { in_flight: usize::MAX, ..LimitSettings::STANDARD });
        let mut held = Vec::new();
        for _ in 0..LimitSettings::STANDARD.burst {
            held.push(limits.admit("t:a", at(0)).expect("a request of the burst"));
        }
        assert_eq!(limits.admit("t:a", at(0)).map(|_| ()), Err(LimitRefusal::Rate));
        for _ in 0..LimitSettings::STANDARD.rate_per_second {
            held.push(limits.admit("t:a", at(1_000)).expect("a request of the refill"));
        }
        assert_eq!(limits.admit("t:a", at(1_000)).map(|_| ()), Err(LimitRefusal::Rate));
    }

    /// L3: the 17th request in flight is refused; a dropped guard frees a place, also when a panic unwinds it.
    #[test]
    fn the_places_in_flight() {
        let limits = CredentialLimits::new(LimitSettings::STANDARD);
        let mut held: Vec<InFlight> = (0..16).map(|_| limits.admit("t:a", at(0)).expect("a place")).collect();
        assert_eq!(limits.admit("t:a", at(0)).map(|_| ()), Err(LimitRefusal::InFlight));
        held.pop();
        held.push(limits.admit("t:a", at(0)).expect("the dropped guard freed a place"));
        assert_eq!(limits.admit("t:a", at(0)).map(|_| ()), Err(LimitRefusal::InFlight));
        let last = held.pop().expect("a guard");
        let unwound = catch_unwind(AssertUnwindSafe(move || {
            let _guard = last;
            panic!("a request that panics");
        }));
        assert!(unwound.is_err());
        assert!(limits.admit("t:a", at(0)).is_ok(), "the guard of the panic gave its place back");
    }

    /// L4: the map holds at most `tracked` credentials, and a new one drops the one with the oldest last use.
    #[test]
    fn the_map_drops_the_oldest() {
        let limits = CredentialLimits::new(LimitSettings { tracked: 3, ..LimitSettings::STANDARD });
        for (index, credential) in ["t:a", "t:b", "t:c"].into_iter().enumerate() {
            drop(limits.admit(credential, at(index as u64)));
        }
        drop(limits.admit("t:a", at(10)));
        drop(limits.admit("t:d", at(11)));
        assert_eq!(limits.tracked(), 3);
        let held: BTreeSet<&str> = ["t:a", "t:b", "t:c", "t:d"].into_iter().filter(|key| limits.holds(key)).collect();
        assert_eq!(held, BTreeSet::from(["t:a", "t:c", "t:d"]));
    }
}
