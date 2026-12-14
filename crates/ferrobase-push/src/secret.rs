//! The secrets of push (ruling 17).
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use zeroize::Zeroizing;

use crate::PushError;

/// A secret of push: the `.p8` text or the JSON of the service account (ruling 17).
pub trait PushSecret: Send + Sync {
    /// The generation of the secrets: a cheap read that never blocks. When it moves, a client reads the value once and
    /// keeps its cache when the value (`digest_of`) is the one that the cache was made from.
    fn generation(&self) -> u64;

    /// The value, or `None` when it is not set. It can block: the clients call it on a blocking thread.
    ///
    /// # Errors
    /// `PushError::Secret` when the secret cannot be read.
    fn read(&self) -> Result<Option<Zeroizing<String>>, PushError>;
}

/// A hash of a value that is only kept in memory, to tell whether a secret still has the value that a cache was made from.
/// It is no part of a line or an answer.
#[must_use]
pub fn digest_of(value: Option<&str>) -> u64 {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// A secret in memory (tests and the commands): `set` adds one to the generation. `Debug` shows no value.
pub struct StaticSecret {
    state: Mutex<(u64, Option<Zeroizing<String>>)>,
    reads: AtomicUsize,
}

impl StaticSecret {
    /// A secret with the generation 0.
    #[must_use]
    pub fn new(value: Option<&str>) -> Arc<StaticSecret> {
        Arc::new(StaticSecret { state: Mutex::new((0, value.map(|text| Zeroizing::new(text.to_owned())))), reads: AtomicUsize::new(0) })
    }

    /// How many times `read` was called (a test proves that a fault is read once for each generation).
    #[must_use]
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    /// Sets the value (or clears it).
    pub fn set(&self, value: Option<&str>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.0 = state.0.saturating_add(1);
        state.1 = value.map(|text| Zeroizing::new(text.to_owned()));
    }
}

impl fmt::Debug for StaticSecret {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        out.debug_struct("StaticSecret").field("generation", &state.0).field("set", &state.1.is_some()).finish()
    }
}

impl PushSecret for StaticSecret {
    fn generation(&self) -> u64 {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).0
    }

    fn read(&self) -> Result<Option<Zeroizing<String>>, PushError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.state.lock().unwrap_or_else(PoisonError::into_inner).1.clone())
    }
}
