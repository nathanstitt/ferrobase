//! The limit of the first head on the listener of the server (review of Task 13): a client that sends half a head is cut.
//! The clock is the paused clock of tokio: it moves only when every task waits, so the test waits for no real time. The
//! connections are in memory (`head_timeout::memory`): with a socket the paused clock can pass the limit before the
//! server has read the bytes, and the test fails by chance.
use std::future::IntoFuture;

use axum::Router;
use axum::routing::get;
use ferrobase_sync::head_timeout::memory::{MemoryConnector, listener};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn serve() -> MemoryConnector {
    let (connector, listener) = listener();
    let app = Router::new().route("/", get(|| async { "ok" }));
    ferrobase_spawn::spawn(axum::serve(listener, app).into_future());
    connector
}

#[tokio::test(start_paused = true)]
async fn a_client_that_sends_half_a_head_is_cut_by_the_listener() {
    let mut socket = serve().connect();
    socket.write_all(b"GET / HTTP/1.1\r\nHost: x\r\nX-Slow: a").await.unwrap();
    let mut out = Vec::new();
    // The head never ends: the server closes the connection when the limit passes (the paused clock moves to it). The guard
    // is longer than the limit, so a server with no limit fails this assertion and does not wait for ever.
    let closed = tokio::time::timeout(ferrobase_sync::head_timeout::HEAD_TIMEOUT * 2, socket.read_to_end(&mut out)).await;
    assert!(closed.is_ok(), "the server closed the connection at the limit of the head");
    assert!(!String::from_utf8_lossy(&out).contains("200"), "no answer to half a head: {:?}", String::from_utf8_lossy(&out));
}

#[tokio::test(start_paused = true)]
async fn a_client_that_sends_its_head_is_answered_and_a_quiet_connection_after_it_is_not_cut_by_the_limit() {
    let mut socket = serve().connect();
    socket.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    let mut buffer = [0_u8; 512];
    let mut answer = String::new();
    while !answer.ends_with("ok") {
        let read = socket.read(&mut buffer).await.unwrap();
        assert!(read > 0, "closed before the answer: {answer:?}");
        answer.push_str(&String::from_utf8_lossy(&buffer[..read]));
    }
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    // The connection is idle after its first request: more than the limit passes and it stays open.
    let idle = tokio::time::timeout(ferrobase_sync::head_timeout::HEAD_TIMEOUT * 2, socket.read(&mut buffer)).await;
    assert!(idle.is_err(), "the idle connection of a keep-alive client stays open: {idle:?}");
}
