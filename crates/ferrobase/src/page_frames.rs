//! The page documents of `serve` (plan G11): the files of the web app, and the frame policy of a page that a package
//! function of `pages.frameAncestors` gives. Only the SPA document of a page request asks for a policy
//! (`StaticSite::respond_with`); a request whose path matches a page pattern counts once in class R by its client
//! address, and each failure gives `frame-ancestors 'none'` and `X-Frame-Options: DENY` (fail closed).
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::{ConnectInfo, Request};
use axum::http::HeaderMap;
use axum::response::Response;
use ferrobase_js::{FrameAncestors, RouteLimits};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::time::Instant;

use crate::build_command::printable;
use crate::routes_http::{RouteService, request_client};
use crate::static_files::Site;

/// The longest CPU time of a frame call: the route call limit, when it is shorter. Its wall backstop is three times this
/// value (`call_backstop`), or the wall backstop of a route call, when that is shorter.
pub const FRAME_CALL_LIMIT: Duration = Duration::from_secs(2);

/// The longest wait of a frame call for a route place: the route wait, when it is shorter.
pub const FRAME_PLACE_WAIT: Duration = Duration::from_secs(1);

/// The most frame calls that run at one time in one instance (ruling C1). A page load past it waits in the queue.
pub const FRAME_CALL_PERMITS: usize = 4;

/// The most page loads of one instance that wait for a frame call permit at one time.
pub const FRAME_QUEUE_LEN: usize = 64;

/// The longest wait of a page load for a frame call permit. It is not the wait for a route place.
pub const FRAME_QUEUE_WAIT: Duration = Duration::from_secs(1);

/// The shortest time between two `frame_calls_busy` lines of one instance.
const BUSY_LOG_GAP: Duration = Duration::from_secs(1);

/// The frame calls of one instance: the calls that run, and the page loads that wait for one.
// Public only for the tests, which hold its permits.
#[doc(hidden)]
pub struct FrameCalls {
    /// One permit for each call that runs.
    pub places: Semaphore,
    /// One permit for each page load that waits.
    pub queue: Semaphore,
    busy_log: Mutex<BusyLog>,
}

/// The state of the limit of the `frame_calls_busy` line.
#[derive(Default)]
struct BusyLog {
    last: Option<Instant>,
    skipped: u64,
}

impl Default for FrameCalls {
    fn default() -> FrameCalls {
        let (places, queue) = (Semaphore::new(FRAME_CALL_PERMITS), Semaphore::new(FRAME_QUEUE_LEN));
        FrameCalls { places, queue, busy_log: Mutex::default() }
    }
}

impl FrameCalls {
    /// A permit of `places`, after a wait of at most `FRAME_QUEUE_WAIT` in the queue; `None` when the queue is full or
    /// the wait ends. A free permit goes to the page load that waits longest, so a new load cannot pass the queue.
    async fn place(&self) -> Option<SemaphorePermit<'_>> {
        if let Ok(permit) = self.places.try_acquire() {
            return Some(permit);
        }
        let _waiting = self.queue.try_acquire().ok()?;
        tokio::time::timeout(FRAME_QUEUE_WAIT, self.places.acquire()).await.ok()?.ok()
    }

    /// Logs that the page load `path` got no permit, at most one time in `BUSY_LOG_GAP`. The line has the number of
    /// page loads that got no line since the last one.
    fn warn_busy(&self, path: &str) {
        let skipped = {
            let mut log = self.busy_log.lock().unwrap_or_else(PoisonError::into_inner);
            if log.last.is_some_and(|last| last.elapsed() < BUSY_LOG_GAP) {
                log.skipped = log.skipped.saturating_add(1);
                return;
            }
            log.last = Some(Instant::now());
            std::mem::take(&mut log.skipped)
        };
        tracing::warn!(path = %printable(path), skipped, "frame_ancestors_failed: frame_calls_busy: no frame call permit in time, so no origin can frame the page");
    }
}

/// The files of the web app and the frame functions of the packages, for the fallback of `app_router`.
#[derive(Clone)]
pub struct WebPages {
    /// The files that serve now.
    pub site: Arc<Site>,
    /// The route service whose pool has the frame functions; `None` asks no function (each page keeps `'none'`).
    pub frames: Option<Arc<RouteService>>,
    /// The running frame calls and the waiting page loads, of this instance only.
    calls: Arc<FrameCalls>,
}

impl WebPages {
    /// The pages of `site`, with the frame functions of the pool of `frames`.
    #[must_use]
    pub fn new(site: Arc<Site>, frames: Option<Arc<RouteService>>) -> WebPages {
        WebPages { site, frames, calls: Arc::default() }
    }

    /// The answer of the files to `request`, with the frame policy of a page document.
    pub async fn respond(&self, request: Request) -> Response {
        // The files of one build answer the whole request, also when a reload replaces them meanwhile.
        let files = self.site.current();
        let peer = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|ConnectInfo(peer)| peer.ip());
        let (method, path, headers) = (request.method(), request.uri().path(), request.headers());
        match &self.frames {
            Some(service) => files.respond_with(method, path, headers, || frame_policy(service, &self.calls, path, headers, peer)).await,
            None => files.respond(method, path, headers).await,
        }
    }
}

/// The frame policy of the page `path` (the raw request path): `None` when no pool runs or no page pattern matches
/// (the base headers stay); else the answer of the function. A match with no peer, a refused count in class R, no
/// permit of `calls` in time (see [`FrameCalls`]), or a failed call gives `Some(FrameAncestors::None)` and, except the count, calls no function.
// Public only for the tests: production callers go through `WebPages`, whose `calls` is the cap of the instance.
#[doc(hidden)]
pub async fn frame_policy(
    service: &RouteService,
    calls: &FrameCalls,
    path: &str,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
) -> Option<FrameAncestors> {
    let pool = (service.pool)()?;
    // An ordinary page is not counted: only a page that a pattern matches costs a call.
    let matched = pool.find_frame(path)?;
    let Some(peer) = peer else {
        tracing::warn!(path = %printable(path), "frame_ancestors_failed: the page load has no peer address, so no origin can frame the page");
        return Some(FrameAncestors::None);
    };
    // The client address of PR 1 (the forwarded client only behind a trusted proxy), counted once in class R. A refused
    // count does not refuse the page: it only keeps the page from being framed (ruling 3).
    if service.caller.admit(request_client(service.caller.as_ref(), headers, peer)).is_err() {
        return Some(FrameAncestors::None);
    }
    let Some(_permit) = calls.place().await else {
        calls.warn_busy(path);
        return Some(FrameAncestors::None);
    };
    // The rule of a route call (ruling 15 of g88): a CPU limit, with a wall backstop. Each is the one of a route call
    // when it is shorter than the one of a frame call.
    let limits = RouteLimits {
        call: FRAME_CALL_LIMIT.min(service.settings.limits.call),
        call_wall: ferrobase_js::call_backstop(FRAME_CALL_LIMIT).min(service.settings.limits.call_wall),
        stream_call: FRAME_CALL_LIMIT.min(service.settings.limits.call),
        wait: FRAME_PLACE_WAIT.min(service.settings.limits.wait),
    };
    Some(pool.frame_ancestors(matched, path, service.request_id("frame"), limits).await)
}

#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
    use std::sync::Arc;
    use std::task::Poll;

    use super::{FRAME_CALL_PERMITS, FrameCalls, WebPages};
    use crate::static_files::{Site, StaticSite};

    /// G136: a burst of more page loads than permits, and not more than the queue holds, gets a permit for each load.
    /// No load gives its permit back before the test lets the held ones go, and the clock is paused, so no wait ends.
    #[tokio::test(start_paused = true)]
    async fn forty_page_loads_at_once_all_get_a_permit() {
        let calls = FrameCalls::default();
        let held = calls.places.try_acquire_many(u32::try_from(FRAME_CALL_PERMITS).unwrap()).unwrap();
        let mut loads: Vec<_> = (0..40).map(|_| Box::pin(async { calls.place().await.is_some() })).collect();
        for load in &mut loads {
            assert_eq!(futures_util::poll!(load.as_mut()), Poll::Pending, "no permit: the page load waits for one");
        }
        drop(held);
        assert_eq!(futures_util::future::join_all(loads).await, vec![true; 40]);
    }

    /// Ruling C1: the fallback of `app_router` clones `WebPages` for each request, so each clone must hold the one cap of
    /// the instance. A cap of each clone would let each request run a frame call.
    #[test]
    fn the_clones_of_web_pages_share_one_cap() {
        let a = WebPages::new(Arc::new(Site::new(Arc::new(StaticSite::empty()))), None);
        let b = a.clone();
        assert!(Arc::ptr_eq(&a.calls, &b.calls), "the two clones hold one semaphore");
        let held = a.calls.places.try_acquire_many(u32::try_from(FRAME_CALL_PERMITS).unwrap()).unwrap();
        assert_eq!(b.calls.places.available_permits(), 0, "each permit taken through one clone is taken for the other");
        drop(held);
        assert_eq!(b.calls.places.available_permits(), FRAME_CALL_PERMITS);
    }
}
