//! Facts of part 3b about axum that Tasks 12, 13 and 17 depend on (docs/plans/2026-12-12-js-runtime-3b-facts.md,
//! section 6). An upgrade that changes one of them fails here.
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::routing::{get, post};
use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyStream, StreamBody};
use hyper::body::Frame;
use tokio::sync::{mpsc, oneshot};

/// The time that a test waits for a local socket before it calls a hang.
const HANG_GUARD: Duration = Duration::from_secs(30);

/// Serves `router` on a free port of 127.0.0.1 and gives the base URL.
async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    ferrobase_log::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

type Chunks = mpsc::Receiver<Result<Bytes, io::Error>>;

/// Fact F53: a handler reads a request body as frames and stops at a byte count (the client holds the rest of its body
/// back, so a handler that read to the end would wait for ever); a response body from a channel sends each chunk when
/// it comes, and an `Err` chunk cuts the answer.
#[tokio::test]
async fn a_body_streams_in_and_out_and_an_error_cuts_it() {
    let (out_tx, out_rx) = mpsc::channel::<Result<Bytes, io::Error>>(4);
    let out_rx: Arc<Mutex<Option<Chunks>>> = Arc::new(Mutex::new(Some(out_rx)));
    let router = Router::new()
        .route(
            "/in",
            post(|body: Body| async move {
                let mut frames = BodyStream::new(body);
                let mut read = 0usize;
                while read < 100 {
                    let Some(Ok(frame)) = frames.next().await else { break };
                    read += frame.into_data().map_or(0, |data| data.len());
                }
                format!("read {read}")
            }),
        )
        .route(
            "/out",
            get(|State(chunks): State<Arc<Mutex<Option<Chunks>>>>| async move {
                let mut chunks = chunks.lock().unwrap().take().unwrap();
                let frames = futures_util::stream::poll_fn(move |cx| chunks.poll_recv(cx).map(|chunk| chunk.map(|r| r.map(Frame::data))));
                Body::new(StreamBody::new(frames))
            }),
        )
        .with_state(out_rx);
    let base = serve(router).await;
    let client = ferrobase_client_tls::builder().unwrap().build().unwrap();

    // In: the first chunk of 1 KiB is sent, and the rest of the body waits on `release`.
    let (release, held) = oneshot::channel::<()>();
    let upload = futures_util::stream::once(async { Ok::<_, io::Error>(Bytes::from(vec![1u8; 1024])) }).chain(futures_util::stream::once(
        async move {
            let _ = held.await;
            Ok(Bytes::new())
        },
    ));
    let answer = tokio::time::timeout(HANG_GUARD, client.post(format!("{base}/in")).body(reqwest::Body::wrap_stream(upload)).send())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer.text().await.unwrap(), "read 1024", "the handler stopped at 100 bytes with the body still open");
    drop(release);

    // Out: each chunk arrives while the channel is still open, and an `Err` chunk cuts the body.
    out_tx.send(Ok(Bytes::from_static(b"one"))).await.unwrap();
    let mut answer = tokio::time::timeout(HANG_GUARD, client.get(format!("{base}/out")).send()).await.unwrap().unwrap();
    assert_eq!(tokio::time::timeout(HANG_GUARD, answer.chunk()).await.unwrap().unwrap().unwrap(), "one");
    out_tx.send(Ok(Bytes::from_static(b"two"))).await.unwrap();
    assert_eq!(tokio::time::timeout(HANG_GUARD, answer.chunk()).await.unwrap().unwrap().unwrap(), "two");
    out_tx.send(Err(io::Error::other("cut"))).await.unwrap();
    let cut = tokio::time::timeout(HANG_GUARD, answer.chunk()).await.unwrap();
    assert!(cut.is_err(), "an Err chunk is a cut body for the client, not a clean end: {cut:?}");
}

/// Fact B9 (plan 4a-2): the routes `/api/{package}` and `/api/{package}/{*path}` do not build beside the catch-all
/// `/api/{*rest}` (matchit refuses them, in either order), so the routes of the packages are the one route `/api/{*rest}`
/// that splits the first segment. Beside it, the static routes of the core keep their paths: `/api/auth/x` and
/// `/api/files/{id}` reach their own handlers, `/api/notes/x` and `/api/x` reach the catch-all; two equal routes in one
/// merge panic.
#[tokio::test]
async fn the_packages_are_the_one_api_catch_all_beside_the_core_routes() {
    for (first, second) in [("/api/{package}/{*path}", "/api/{*rest}"), ("/api/{*rest}", "/api/{package}/{*path}")] {
        let refused = std::panic::catch_unwind(|| {
            let one = Router::<()>::new().route(first, get(|| async { "a" }));
            let two = Router::<()>::new().route(second, get(|| async { "b" }));
            let _ = one.merge(two);
        });
        assert!(refused.is_err(), "{first} beside {second} does not build");
    }

    let core = Router::new().route("/api/auth/x", get(|| async { "auth" })).route("/api/files/{id}", get(|| async { "files" }));
    let catch_all = Router::new().route("/api/{*rest}", get(|| async { "rest" }));
    let base = serve(core.merge(catch_all)).await;
    let client = ferrobase_client_tls::builder().unwrap().build().unwrap();
    let text = |path: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move { client.get(format!("{base}{path}")).send().await.unwrap().text().await.unwrap() }
    };
    assert_eq!(text("/api/auth/x").await, "auth");
    assert_eq!(text("/api/files/f1").await, "files");
    assert_eq!(text("/api/notes/x").await, "rest");
    assert_eq!(text("/api/notes").await, "rest");
    assert_eq!(text("/api/x").await, "rest");

    let twice = std::panic::catch_unwind(|| {
        let first = Router::<()>::new().route("/api/{*rest}", get(|| async { "a" }));
        let second = Router::<()>::new().route("/api/{*rest}", get(|| async { "b" }));
        let _ = first.merge(second);
    });
    assert!(twice.is_err(), "two equal routes in one merge panic");
}

/// Fact B2 (plan 4b): a handler that forwards its `Request` to a `Router` with `tower::ServiceExt::oneshot` keeps the full
/// URI path (no prefix is cut) and the `ConnectInfo<SocketAddr>` extension, from a route and from the fallback of a router.
/// The package routers of Rust packages rely on both.
#[tokio::test]
async fn a_forwarded_request_keeps_its_path_and_peer() {
    use std::net::SocketAddr;

    use axum::extract::{ConnectInfo, Request};
    use axum::http::Uri;
    use tower::ServiceExt as _;

    let seen = |ConnectInfo(peer): ConnectInfo<SocketAddr>, uri: Uri| async move { format!("{} {}", uri.path(), peer.ip()) };
    let inner = Router::new().route("/api/pkg/{*rest}", get(seen)).route("/.well-known/pkg/{*rest}", get(seen));
    let from_route = inner.clone();
    let outer = Router::new()
        .route("/api/pkg/{*rest}", get(move |request: Request| async move { from_route.oneshot(request).await }))
        .fallback(move |request: Request| async move { inner.oneshot(request).await });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    ferrobase_log::spawn(async move { axum::serve(listener, outer.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap() });
    let client = ferrobase_client_tls::builder().unwrap().build().unwrap();
    for path in ["/api/pkg/a/b", "/.well-known/pkg/deep/er"] {
        let answer = tokio::time::timeout(HANG_GUARD, client.get(format!("{base}{path}")).send()).await.unwrap().unwrap();
        assert_eq!(answer.text().await.unwrap(), format!("{path} 127.0.0.1"), "{path}");
    }
}
