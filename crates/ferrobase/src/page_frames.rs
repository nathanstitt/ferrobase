//! The page documents of `serve` (plan G11): the files of the web app, and the frame policy of a page that a package
//! function of `pages.frameAncestors` gives. Only the SPA document of a page request asks for a policy
//! (`StaticSite::respond_with`); a request whose path matches a page pattern counts once in class R by its client
//! address, and each failure gives `frame-ancestors 'none'` and `X-Frame-Options: DENY` (fail closed).
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Request};
use axum::http::HeaderMap;
use axum::response::Response;
use ferrobase_js::{FrameAncestors, RouteLimits};
use tokio::sync::Semaphore;

use crate::build_command::printable;
use crate::routes_http::{RouteService, request_client};
use crate::static_files::Site;

/// The longest CPU time of a frame call: the route call limit, when it is shorter. Its wall backstop is three times this
/// value (`call_backstop`), or the wall backstop of a route call, when that is shorter.
pub const FRAME_CALL_LIMIT: Duration = Duration::from_secs(2);

/// The longest wait of a frame call for a route place: the route wait, when it is shorter.
pub const FRAME_PLACE_WAIT: Duration = Duration::from_secs(1);

/// The most frame calls that run at one time in one instance (ruling C1). A page load past it calls no function.
pub const FRAME_CALL_PERMITS: usize = 4;

/// The files of the web app and the frame functions of the packages, for the fallback of `app_router`.
#[derive(Clone)]
pub struct WebPages {
    /// The files that serve now.
    pub site: Arc<Site>,
    /// The route service whose pool has the frame functions; `None` asks no function (each page keeps `'none'`).
    pub frames: Option<Arc<RouteService>>,
    /// The frame calls that can start now, of this instance only.
    calls: Arc<Semaphore>,
}

impl WebPages {
    /// The pages of `site`, with the frame functions of the pool of `frames`.
    #[must_use]
    pub fn new(site: Arc<Site>, frames: Option<Arc<RouteService>>) -> WebPages {
        WebPages { site, frames, calls: Arc::new(Semaphore::new(FRAME_CALL_PERMITS)) }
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
/// (the base headers stay); else the answer of the function. A match with no peer, a refused count in class R, no free
/// permit of `calls`, or a failed call gives `Some(FrameAncestors::None)` and, except the count, calls no function.
// Public only for the tests: production callers go through `WebPages`, whose `calls` is the cap of the instance.
#[doc(hidden)]
pub async fn frame_policy(
    service: &RouteService,
    calls: &Semaphore,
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
    let Ok(_permit) = calls.try_acquire() else {
        tracing::warn!(path = %printable(path), "frame_ancestors_failed: frame_calls_busy: each frame call permit is in use, so no origin can frame the page");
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

    use super::{FRAME_CALL_PERMITS, WebPages};
    use crate::static_files::{Site, StaticSite};

    /// Ruling C1: the fallback of `app_router` clones `WebPages` for each request, so each clone must hold the one cap of
    /// the instance. A cap of each clone would let each request run a frame call.
    #[test]
    fn the_clones_of_web_pages_share_one_cap() {
        let a = WebPages::new(Arc::new(Site::new(Arc::new(StaticSite::empty()))), None);
        let b = a.clone();
        assert!(Arc::ptr_eq(&a.calls, &b.calls), "the two clones hold one semaphore");
        let held = a.calls.try_acquire_many(u32::try_from(FRAME_CALL_PERMITS).unwrap()).unwrap();
        assert_eq!(b.calls.available_permits(), 0, "each permit taken through one clone is taken for the other");
        drop(held);
        assert_eq!(b.calls.available_permits(), FRAME_CALL_PERMITS);
    }
}
