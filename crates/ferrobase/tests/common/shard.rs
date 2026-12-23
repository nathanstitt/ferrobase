//! The helpers of the tests that reach a shard through its sockets (plan 9-1): a request on the HTTP socket, a WebSocket
//! through it, the bytes of a listener connection, and the env file of a supervisor.
use std::{future::Future, os::unix::fs::PermissionsExt as _, path::Path};

use bytes::Bytes;
use ferrobase_sync::test_support::HANG_GUARD;
use futures_util::StreamExt as _;
use http_body_util::{BodyExt as _, Full};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;
use tokio::net::UnixStream;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};

/// A WebSocket on the HTTP socket of a shard.
pub type WebSocket = tokio_tungstenite::WebSocketStream<UnixStream>;

/// `future` within the guard.
pub async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what}: no end within the guard"))
}

/// A copy of the example app (as `example_copy`) with no JS listener: an org of a shard cannot have a JS listener (its
/// open is `listener_in_shard`), so a test of a supervised open opens this copy. The `listen` grant of the manifest
/// stays.
pub fn example_copy_with_no_js_listener() -> tempfile::TempDir {
    let app = super::example_copy();
    std::fs::set_permissions(app.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let server = app.path().join("packages/notes/server");
    let index = server.join("index.ts");
    let source = std::fs::read_to_string(&index).unwrap();
    let line = "import './hello-listener'\n";
    assert!(source.contains(line), "the example imports its JS listener in {}", index.display());
    std::fs::write(&index, source.replacen(line, "", 1)).unwrap();
    std::fs::remove_file(server.join("hello-listener.ts")).unwrap();
    std::fs::remove_file(server.join("hello-listener.test.ts")).unwrap();
    app
}

/// A private directory of a supervisor with the env file `supervisor.env` (mode 0600) that holds `text`.
pub fn supervisor_dir(text: &str) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let env = dir.path().join("supervisor.env");
    std::fs::write(&env, text).unwrap();
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
    dir
}

/// The status, the `Retry-After` header, the `Ferrobase-Shard-Answer` header and the JSON body of an answer.
#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub retry_after: Option<String>,
    /// The values of the header that marks an answer of the shard itself (plan 9-2, ruling R-7-1).
    pub shard_answer: Vec<String>,
    pub body: Value,
    pub text: String,
}

impl Answer {
    /// The error code of the body, or `none`.
    pub fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or("none")
    }
}

/// One HTTP/1.1 connection to the HTTP socket of a shard: each request waits for the answer before it, on the same
/// connection.
pub struct HttpConn {
    sender: hyper::client::conn::http1::SendRequest<Full<Bytes>>,
}

impl HttpConn {
    /// A new connection to the HTTP socket `socket`.
    pub async fn connect(socket: &Path) -> HttpConn {
        let stream = guarded("the connect", UnixStream::connect(socket)).await.unwrap();
        let (sender, connection) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await.unwrap();
        ferrobase_log::spawn(async move {
            let _ = connection.await;
        });
        HttpConn { sender }
    }

    /// Sends a request with `headers` and a JSON `body`, and reads its answer.
    pub async fn send(&mut self, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&Value>) -> Answer {
        let mut builder = hyper::Request::builder().method(method).uri(path).header("host", "localhost");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = match body {
            Some(body) => builder.header("content-type", "application/json").body(Full::new(Bytes::from(body.to_string()))).unwrap(),
            None => builder.body(Full::new(Bytes::new())).unwrap(),
        };
        guarded("the connection", self.sender.ready()).await.unwrap();
        let response = guarded("the answer", self.sender.send_request(request)).await.unwrap();
        let status = response.status().as_u16();
        let retry_after = response.headers().get("retry-after").map(|value| value.to_str().unwrap().to_string());
        let shard_answer = response
            .headers()
            .get_all(ferrobase::shard::protocol::SHARD_ANSWER_HEADER)
            .iter()
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
            .collect();
        let bytes = guarded("the body", response.into_body().collect()).await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let body = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "text": text }));
        Answer { status, retry_after, shard_answer, body, text }
    }
}

/// A WebSocket on the HTTP socket `socket` with the headers `headers`; the error is the status of a refused upgrade.
pub async fn websocket(socket: &Path, headers: &[(&str, &str)]) -> Result<WebSocket, u16> {
    let stream = UnixStream::connect(socket).await.unwrap();
    let mut request = "ws://localhost/ws".into_client_request().unwrap();
    for (name, value) in headers {
        request
            .headers_mut()
            .insert(tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes()).unwrap(), value.parse().unwrap());
    }
    match guarded("the upgrade", tokio_tungstenite::client_async(request, stream)).await {
        Ok((socket, _)) => Ok(socket),
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => Err(response.status().as_u16()),
        Err(error) => panic!("the upgrade failed: {error}"),
    }
}

/// The next text frame of `socket`, as JSON.
pub async fn next_frame(socket: &mut WebSocket) -> Value {
    loop {
        match guarded("a frame", socket.next()).await {
            Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            other => panic!("no text frame: {other:?}"),
        }
    }
}

/// Each byte of `stream` until its end; an error of the stream ends it too (a close with bytes unread can reset it).
pub async fn read_all(stream: &mut UnixStream) -> Vec<u8> {
    guarded("the end of the stream", async {
        let mut bytes = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break bytes,
                Ok(read) => bytes.extend_from_slice(&chunk[..read]),
            }
        }
    })
    .await
}

/// The text of `stream` until its end.
pub async fn text_of(stream: &mut UnixStream) -> String {
    String::from_utf8(read_all(stream).await).unwrap()
}
