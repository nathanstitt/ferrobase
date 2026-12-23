//! The HTTP side: the sync router at `/ws`, the API of auth below `/api/` (each other `/api/` path is 404 JSON), the
//! over-the-air updates below `/ota/v1`, and the static files of the web app for every other path.
use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Router,
    extract::{ConnectInfo, Request},
    http::header::ORIGIN,
    response::Response,
    routing::get,
};
use ferrobase_auth::http::{PlainHttpPeers, TlsTransport, guard::INSECURE_TRANSPORT};
use ferrobase_sync::server::{Hub, upgrade_on};

use crate::ota::OtaService;
use crate::routes_http::{RouteCaller, request_client};
use crate::rust_runtime::TopLevel;
use crate::static_files::Site;

/// The first segment of each path below `/api/` that the core serves (spec 6.1). A new core router below `/api/` adds
/// its segment here; `tests/reserved_names.rs` checks that each one is reserved. The routes of a package are at
/// `/api/<package>/`: the one route `/api/{*rest}` of `routes_http` splits the first segment, and `app` is no core
/// segment (it stays a reserved package name).
pub const CORE_API_SEGMENTS: &[&str] = &["auth", "files", "packages", "push"];

/// The paths that the core serves and a Rust package cannot declare as a top-level path (ruling 13): a declared path that
/// is, or lies below, or holds one of these is `path_conflict`. `/__ferrobase` is the dev client of `ferrobase dev`.
///
/// The list also holds the paths that the web app and the stock paths of `dev` answer, so that a package path cannot
/// shadow them: `/assets`, `/index.html` and `/manifest.json` of the web build, `/status`, the sockets `/message` and
/// `/hot`, `/symbolicate`, and `/_one` (the stub of a one-artifact build). `check_paths` adds the paths that `dev`
/// refuses with 404 (`dev::native::is_refused_path`) and a bundle (`dev::native::is_bundle_path`, which covers
/// `/index.bundle`), which those two functions own.
pub const CORE_PATH_PREFIXES: &[&str] = &[
    "/api",
    "/ws",
    "/ota",
    "/.well-known/acme-challenge",
    "/__ferrobase",
    "/assets",
    "/index.html",
    "/manifest.json",
    "/status",
    "/message",
    "/hot",
    "/symbolicate",
    "/_one",
];

/// The router: `/ws` for the sync protocol (behind `plain_http`), `api` below `/api/` (the router of
/// [`ferrobase_auth::http::api_without_rest`], before the static site), `routes` for `/api/<package>` and the 404 JSON
/// of each other path below `/api/` (the one route `/api/{*rest}` of `routes_http`), `ota` (when the server serves updates: final review of 5c, S10) for `/ota/v1` and each path below
/// it (the raw path, with no percent-decoding: the prefix is reserved), and the files of `site` that serve now for every
/// other request. Serve it with `into_make_service_with_connect_info::<SocketAddr>()`: the auth guard, the rule of `/ws`
/// and the throttle of routes read the peer address.
///
/// The fallback answers `/ota/v1` first, then the top-level paths that the Rust packages declared (`rust`), then the files.
pub fn app_router(
    sync: SyncSocket,
    plain_http: PlainHttpPeers,
    api: Router,
    routes: Router,
    site: Arc<Site>,
    ota: Option<Arc<OtaService>>,
    rust: TopLevel,
) -> Router {
    sync_router(sync, plain_http).merge(api).merge(routes).fallback(move |request: Request| {
        // The files of one build answer the whole request, also when a reload replaces them meanwhile.
        let files = site.current();
        let ota = ota.clone();
        let rust = rust.clone();
        async move {
            if let Some(ota) = ota
                && OtaService::handles(request.uri().path())
            {
                return ota.respond(request.method(), request.uri().path(), request.headers()).await;
            }
            match rust.dispatch(request).await {
                Ok(response) => response,
                Err(request) => files.respond(request.method(), request.uri().path(), request.headers()).await,
            }
        }
    })
}

/// The rule of plain HTTP of `serve`: loopback, a trusted proxy (which ends TLS in front of the server) or TLS. One value
/// for `/api/auth`, the routes, the files, the push routes and the sync socket.
#[must_use]
pub fn serve_plain_http(auth: &ferrobase_auth::service::Auth) -> PlainHttpPeers {
    PlainHttpPeers::LoopbackAndProxies(auth.settings().trusted_proxies.clone())
}

/// The sync socket of [`app_router`]: the hub, and the caller whose rule (with its trusted proxies) gives the address of
/// the client at the upgrade, as for a route.
pub struct SyncSocket {
    /// The hub that serves the sockets.
    pub hub: Arc<Hub>,
    /// The rule of the client address: the same as the routes and the data API.
    pub caller: Arc<dyn RouteCaller>,
}

/// `/ws`: the sync socket of `sync.hub`. Each socket sends a token in its `hello`, so over plain HTTP an upgrade needs a
/// peer that `plain_http` allows, as a bearer does; the refusal comes before the hub reads anything or counts a place.
fn sync_router(sync: SyncSocket, plain_http: PlainHttpPeers) -> Router {
    let plain_http = Arc::new(plain_http);
    let SyncSocket { hub, caller } = sync;
    Router::new().route(
        "/ws",
        get(move |ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request| {
            let (hub, caller, plain_http) = (hub.clone(), caller.clone(), plain_http.clone());
            async move { sync_upgrade(hub, caller.as_ref(), &plain_http, peer, request).await }
        }),
    )
}

/// The upgrade of `/ws`. The address of the client is computed here, one time, from the peer and the trusted proxies of
/// `caller`; the hub keeps it for the life of the socket.
async fn sync_upgrade(
    hub: Arc<Hub>,
    caller: &dyn RouteCaller,
    plain_http: &PlainHttpPeers,
    peer: SocketAddr,
    request: Request,
) -> Response {
    let tls = request.extensions().get::<TlsTransport>().is_some();
    if !plain_http.allows(peer.ip(), tls, request.headers().contains_key(ORIGIN)) {
        return crate::routes_http::refuse(403, "insecure_transport", INSECURE_TRANSPORT);
    }
    let client = request_client(caller, request.headers(), peer.ip());
    upgrade_on(hub, Some(client), request).await
}

#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
    use std::net::SocketAddr;
    use std::sync::Arc;

    use axum::Router;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::Request;
    use ferrobase_auth::http::{PlainHttpPeers, TlsTransport};
    use ferrobase_sync::server::Hub;
    use tower::ServiceExt as _;

    use crate::static_files::{Site, StaticSite};

    fn router() -> Router {
        let rule = PlainHttpPeers::LoopbackAndProxies(vec!["10.0.0.0/8".parse().unwrap()]);
        let site = Arc::new(Site::new(Arc::new(StaticSite::empty())));
        let sync = super::SyncSocket { hub: Hub::new(), caller: Arc::new(crate::routes_http::NoCallers) };
        super::app_router(sync, rule, Router::new(), Router::new(), site, None, crate::rust_runtime::TopLevel::none())
    }

    /// The status and the error code ("" for none) of an upgrade of `/ws` from `peer`, over TLS when `tls`.
    async fn upgrade_from(peer: &str, tls: bool, origin: Option<&str>) -> (u16, String) {
        let mut request = Request::get("/ws")
            .header("connection", "upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let mut request = request.body(Body::empty()).unwrap();
        request.extensions_mut().insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        if tls {
            request.extensions_mut().insert(TlsTransport);
        }
        let response = router().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        (status, body["error"]["code"].as_str().unwrap_or_default().to_string())
    }

    /// W1: over plain HTTP, each upgrade of the sync socket from a peer outside the trusted ranges is 403
    /// `insecure_transport` (a socket sends its token in `hello`), from a browser and from a native client. The twins:
    /// loopback, a trusted proxy and TLS reach the hub, which answers 426 here (a `oneshot` call has no connection to
    /// upgrade).
    #[tokio::test]
    async fn the_sync_socket_takes_the_plain_http_rule() {
        for (peer, origin) in
            [("192.0.2.9:5000", None), ("192.0.2.9:5000", Some("http://localhost:8080")), ("[::ffff:192.0.2.9]:5000", None)]
        {
            assert_eq!(upgrade_from(peer, false, origin).await, (403, "insecure_transport".to_string()), "{peer} {origin:?}");
        }
        for (peer, tls) in [
            ("127.0.0.1:5000", false),
            ("[::1]:5000", false),
            ("10.1.2.3:5000", false),
            ("[::ffff:10.1.2.3]:5000", false),
            ("192.0.2.9:5000", true),
        ] {
            assert_eq!(upgrade_from(peer, tls, None).await, (426, String::new()), "{peer} tls={tls}");
        }
    }
}
