//! The HTTP/1.1 loop of a public listener (the TLS listener and port 80). `axum::serve` gives hyper no timer, so its
//! `header_read_timeout` cannot run; this loop gives each connection a timer. hyper arms that limit for each head, from
//! the moment that it waits for one: so it cuts a later head that is slow, and a keep-alive connection that is idle.
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use axum::serve::Listener;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tower::ServiceExt as _;

/// Serves one connection until it ends. Each request gets `ConnectInfo<SocketAddr>` (the peer). `limit` is the time that
/// each request head has to come, from the end of the answer before it (or from the start for the first one): it is
/// also the idle time of a keep-alive connection. An upgrade (the sync socket) is served; no timer runs after it.
pub async fn serve_connection<I>(io: I, peer: SocketAddr, router: Router, limit: Duration)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |mut request: hyper::Request<Incoming>| {
        request.extensions_mut().insert(ConnectInfo(peer));
        let router = router.clone();
        async move { router.oneshot(request).await }
    });
    let mut builder = http1::Builder::new();
    builder.timer(TokioTimer::new()).header_read_timeout(limit);
    let connection = builder.serve_connection(TokioIo::new(io), service).with_upgrades();
    if let Err(error) = connection.await {
        tracing::debug!(%peer, %error, "a public connection ended with an error");
    }
}

/// Accepts from `listener` for ever and serves each connection in its own task.
///
/// # Errors
/// Never returns an error; the type is that of `axum::serve`, so a caller treats each listener alike.
pub async fn serve_public<L>(mut listener: L, router: Router, limit: Duration) -> io::Result<()>
where
    L: Listener<Addr = SocketAddr>,
    L::Io: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    loop {
        let (io, peer) = listener.accept().await;
        tokio::spawn(serve_connection(io, peer, router.clone(), limit));
    }
}

#[cfg(test)]
mod tests {
    //! The clock of these tests is the paused clock of tokio, and the connection is in memory: no test waits for real time.
    use axum::routing::get;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};

    use super::*;

    /// Not the 30 s that hyper uses with no setting: a limit that is not applied fails the tests.
    const LIMIT: Duration = Duration::from_secs(10);
    const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: a.test\r\n\r\n";

    fn started(limit: Duration) -> DuplexStream {
        let (client, server) = tokio::io::duplex(4096);
        let router = Router::new().route("/", get(|| async { "ok" }));
        tokio::spawn(serve_connection(server, "192.0.2.9:40000".parse().unwrap(), router, limit));
        client
    }

    /// Reads one answer (the head and a body of two bytes) and returns its text.
    async fn answer(client: &mut DuplexStream) -> String {
        let mut text = Vec::new();
        let mut buffer = [0_u8; 256];
        while !text.ends_with(b"\r\n\r\nok") {
            let count = client.read(&mut buffer).await.expect("an answer");
            assert_ne!(count, 0, "the connection ended before the answer: {}", String::from_utf8_lossy(&text));
            text.extend_from_slice(&buffer[..count]);
        }
        String::from_utf8(text).unwrap()
    }

    /// True when the server ended the connection before `span` passed.
    async fn ended_within(client: &mut DuplexStream, span: Duration) -> bool {
        let mut buffer = [0_u8; 16];
        matches!(tokio::time::timeout(span, client.read(&mut buffer)).await, Ok(Ok(0) | Err(_)))
    }

    /// A second head that is not complete in the limit is cut, as the first is; the twin that sends it at once is served.
    #[tokio::test(start_paused = true)]
    async fn a_later_head_that_is_slow_is_cut() {
        let mut client = started(LIMIT);
        client.write_all(REQUEST).await.unwrap();
        assert!(answer(&mut client).await.starts_with("HTTP/1.1 200"));
        client.write_all(b"GET / HT").await.unwrap();
        assert!(ended_within(&mut client, LIMIT * 2).await, "a head that does not end is cut at the limit");

        let mut twin = started(LIMIT);
        twin.write_all(REQUEST).await.unwrap();
        answer(&mut twin).await;
        twin.write_all(REQUEST).await.unwrap();
        assert!(answer(&mut twin).await.starts_with("HTTP/1.1 200"), "the twin gets its second answer");
    }

    /// A keep-alive connection with no request is closed at the limit; before it, it stays open and serves.
    #[tokio::test(start_paused = true)]
    async fn an_idle_keep_alive_connection_is_closed_at_the_limit() {
        let mut client = started(LIMIT);
        client.write_all(REQUEST).await.unwrap();
        answer(&mut client).await;
        assert!(!ended_within(&mut client, LIMIT / 2).await, "the connection is open before the limit");
        client.write_all(REQUEST).await.unwrap();
        answer(&mut client).await;
        assert!(ended_within(&mut client, LIMIT * 2).await, "an idle connection is closed at the limit");
    }
}
