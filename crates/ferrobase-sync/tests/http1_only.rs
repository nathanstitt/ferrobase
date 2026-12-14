//! The listener of the server speaks HTTP/1.1 only (part 1e-7, ruling 2): `reqwest` turns on `hyper/http2` for the whole
//! build, and axum's connection builder then serves HTTP/2 with prior knowledge. The head limit and the other guards are
//! designs of HTTP/1, so the listener refuses the preface of HTTP/2. The clock is the paused clock of tokio.
use std::future::IntoFuture;

use axum::Router;
use axum::routing::get;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The preface of HTTP/2 and an empty SETTINGS frame: what a client with prior knowledge sends first.
const H2_START: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\x00\x00\x00\x04\x00\x00\x00\x00\x00";

async fn serve() -> std::net::SocketAddr {
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let app = Router::new().route("/", get(|| async { "ok" }));
    tokio::spawn(axum::serve(ferrobase_sync::server::listener(tcp), app).into_future());
    addr
}

#[tokio::test(start_paused = true)]
async fn a_client_with_the_http2_preface_gets_no_http2_answer() {
    let addr = serve().await;
    let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    socket.write_all(H2_START).await.unwrap();
    let mut out = Vec::new();
    // The guard is longer than the limit of the head, so a server that keeps the connection open fails here.
    let ended = tokio::time::timeout(ferrobase_sync::head_timeout::HEAD_TIMEOUT * 2, socket.read_to_end(&mut out)).await;
    // A reset is also an end: the server dropped the connection.
    assert!(ended.is_ok(), "the server ended the connection");
    assert!(out.is_empty(), "no HTTP/2 frame and no HTTP/1 answer to the preface: {out:?}");
}

#[tokio::test(start_paused = true)]
async fn the_head_limit_still_cuts_a_client_that_starts_the_preface_and_stops() {
    let addr = serve().await;
    let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    socket.write_all(b"PRI * HT").await.unwrap();
    let mut out = Vec::new();
    let ended = tokio::time::timeout(ferrobase_sync::head_timeout::HEAD_TIMEOUT * 2, socket.read_to_end(&mut out)).await;
    assert!(ended.is_ok(), "the server cut the connection at the limit of the head");
    assert!(out.is_empty(), "{out:?}");
}

#[tokio::test(start_paused = true)]
async fn an_http1_request_is_still_answered() {
    let addr = serve().await;
    let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    socket.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    let mut buffer = [0_u8; 512];
    let mut answer = String::new();
    while !answer.ends_with("ok") {
        let read = socket.read(&mut buffer).await.unwrap();
        assert!(read > 0, "closed before the answer: {answer:?}");
        answer.push_str(&String::from_utf8_lossy(&buffer[..read]));
    }
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}
