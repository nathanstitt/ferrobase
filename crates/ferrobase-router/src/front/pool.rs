//! The pool of idle connections to the HTTP socket of each shard (plan 9-2, ruling 14; checklist 12, 28).
//!
//! A connection carries one request at a time. It goes back to the pool only after the whole answer came with no error
//! and it was not upgraded; then it waits at most [`IDLE_CLOSE`] (before the 30 s head limit of the shard) and the pool
//! of one shard holds at most `shards.poolPerShard` of them. Each other connection is closed: the drop of its sender
//! ends the task of the connection.
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use ferrobase_sync::time::Timer;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;

use super::body::Outbound;

/// The time after which an idle connection closes: before the 30 s head limit of the shard (`shard/http.rs`).
pub const IDLE_CLOSE: Duration = Duration::from_secs(20);

/// The key of the connections of one shard: its name and its generation.
pub type PoolKey = (String, u64);

/// A connection of the pool that a request uses.
pub struct Pooled {
    key: PoolKey,
    sender: SendRequest<Outbound>,
}

impl std::fmt::Debug for Pooled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pooled").field("key", &self.key).finish_non_exhaustive()
    }
}

impl Pooled {
    /// The sender of the connection.
    pub fn sender(&mut self) -> &mut SendRequest<Outbound> {
        &mut self.sender
    }
}

/// An idle connection, and the task that closes it after [`IDLE_CLOSE`].
struct Idle {
    id: u64,
    /// The time on the router's timer at which it became idle, in ms.
    since: i64,
    sender: SendRequest<Outbound>,
    closer: tokio::task::JoinHandle<()>,
}

/// [`IDLE_CLOSE`] in ms.
fn idle_close_ms() -> i64 {
    i64::try_from(IDLE_CLOSE.as_millis()).unwrap_or(i64::MAX)
}

/// What the pool shares.
struct PoolInner {
    cap: usize,
    timer: Arc<dyn Timer>,
    idle: Mutex<HashMap<PoolKey, Vec<Idle>>>,
    next: AtomicU64,
}

impl PoolInner {
    fn idle(&self) -> MutexGuard<'_, HashMap<PoolKey, Vec<Idle>>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Removes the idle connection `id` of `key`, when it is still idle; its drop closes it.
    fn close_idle(&self, key: &PoolKey, id: u64) {
        let mut idle = self.idle();
        if let Some(list) = idle.get_mut(key) {
            list.retain(|one| one.id != id);
            if list.is_empty() {
                idle.remove(key);
            }
        }
    }
}

/// The pools of the shards. A clone shares them.
#[derive(Clone)]
pub struct Pool {
    inner: Arc<PoolInner>,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool").field("cap", &self.inner.cap).finish_non_exhaustive()
    }
}

impl Pool {
    /// The pools, with at most `cap` idle connections for each shard; the idle close runs on `timer`.
    #[must_use]
    pub fn new(cap: usize, timer: Arc<dyn Timer>) -> Pool {
        Pool { inner: Arc::new(PoolInner { cap, timer, idle: Mutex::new(HashMap::new()), next: AtomicU64::new(0) }) }
    }

    /// An idle connection of `key` that is ready, else a new connection to the socket `path`.
    ///
    /// # Errors
    ///
    /// The error of the connect or of the handshake.
    pub async fn checkout(&self, key: &PoolKey, path: &Path) -> Result<Pooled, std::io::Error> {
        loop {
            let taken = {
                let mut idle = self.inner.idle();
                let taken = idle.get_mut(key).and_then(Vec::pop);
                if idle.get(key).is_some_and(Vec::is_empty) {
                    idle.remove(key);
                }
                taken
            };
            let Some(Idle { sender: mut taken, closer, since, .. }) = taken else { break };
            closer.abort();
            // The clock decides, not the task of the close: a connection idle for the whole time is closed here too.
            let stale = self.inner.timer.now_ms().saturating_sub(since) >= idle_close_ms();
            if !stale && !taken.is_closed() && taken.ready().await.is_ok() {
                return Ok(Pooled { key: key.clone(), sender: taken });
            }
        }
        let stream = tokio::net::UnixStream::connect(path).await?;
        let (sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(std::io::Error::other)?;
        ferrobase_spawn::spawn(async move {
            if let Err(error) = connection.with_upgrades().await {
                tracing::debug!(error = %error, "a connection to a shard ended with an error");
            }
        });
        Ok(Pooled { key: key.clone(), sender })
    }

    /// Gives back a connection whose answer came whole: it waits as idle, or closes when the pool of its shard is full
    /// or the connection closed.
    pub fn give_back(&self, pooled: Pooled) {
        let Pooled { key, sender } = pooled;
        if sender.is_closed() {
            return;
        }
        let mut idle = self.inner.idle();
        let list = idle.entry(key.clone()).or_default();
        if list.len() >= self.inner.cap {
            return;
        }
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        // The wait starts now, on the router's timer: a test clock sees it at once.
        let wait = self.inner.timer.sleep(IDLE_CLOSE);
        let weak: Weak<PoolInner> = Arc::downgrade(&self.inner);
        let closer_key = key;
        let closer = ferrobase_spawn::spawn(async move {
            wait.await;
            if let Some(inner) = weak.upgrade() {
                inner.close_idle(&closer_key, id);
            }
        });
        list.push(Idle { id, since: self.inner.timer.now_ms(), sender, closer });
    }

    /// The count of idle connections of `key` (for the tests).
    #[must_use]
    pub fn idle_count(&self, key: &PoolKey) -> usize {
        self.inner.idle().get(key).map_or(0, Vec::len)
    }
}

impl Drop for PoolInner {
    fn drop(&mut self) {
        for list in self.idle.get_mut().unwrap_or_else(PoisonError::into_inner).values() {
            for one in list {
                one.closer.abort();
            }
        }
    }
}
