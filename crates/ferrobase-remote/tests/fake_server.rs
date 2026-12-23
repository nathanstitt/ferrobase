//! A fake HTTP/1.1 server for the client tests: a Tokio listener on `127.0.0.1:0` that takes one connection at a time,
//! records each connection and each request head and body, and answers from a script. Each answer closes its
//! connection. The listener closes at the drop of the server.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};

use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

use crate::HANG_GUARD;

/// One scripted answer.
#[derive(Clone, Debug)]
pub enum Reply {
    /// An answer with this status, these headers and this body.
    Answer { status: u16, headers: Vec<(String, String)>, body: Vec<u8> },
    /// An answer with this status and body, with no `content-length`: the end of the connection ends the body.
    Unsized { status: u16, body: Vec<u8> },
    /// Read the request, then close the connection with no answer.
    Cut,
    /// Read the request, close the listener, then close the connection with no answer: each later connection fails.
    CutAndStop,
}

impl Reply {
    /// A JSON answer with the request id `request_id`.
    pub fn json(status: u16, body: &serde_json::Value, request_id: &str) -> Reply {
        let headers = vec![("content-type".to_owned(), "application/json".to_owned()), ("x-request-id".to_owned(), request_id.to_owned())];
        Reply::Answer { status, headers, body: body.to_string().into_bytes() }
    }

    /// An answer with `status`, the headers `headers` and the body `body`.
    pub fn raw(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Reply {
        let headers = headers.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        Reply::Answer { status, headers, body: body.to_vec() }
    }
}

/// One request that the server read. It has no `Debug`: its headers hold the credential, and a test never prints it.
#[derive(Clone)]
pub struct Seen {
    /// The method.
    pub method: String,
    /// The target (path and query).
    pub path: String,
    /// The headers, names in lower case.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl Seen {
    /// The value of the header `name` (lower case), when it came.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }
}

/// What the server saw.
#[derive(Default)]
struct Log {
    /// The count of accepted connections, also those that sent no request.
    connections: usize,
    /// The requests, in order.
    requests: Vec<Seen>,
}

/// A running fake server.
pub struct FakeServer {
    /// The port on 127.0.0.1.
    pub port: u16,
    log: Arc<Mutex<Log>>,
    task: JoinHandle<()>,
}

impl FakeServer {
    /// Starts a server that gives `script` in order, then 200 `{}` to each later request.
    pub async fn start(script: Vec<Reply>) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Log::default()));
        let script = Arc::new(Mutex::new(VecDeque::from(script)));
        let task = ferrobase_spawn::spawn(serve(listener, Arc::clone(&log), script));
        FakeServer { port, log, task }
    }

    /// `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The count of accepted connections so far.
    pub fn connections(&self) -> usize {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).connections
    }

    /// The requests so far.
    pub fn requests(&self) -> Vec<Seen> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).requests.clone()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Takes one connection at a time.
async fn serve(listener: TcpListener, log: Arc<Mutex<Log>>, script: Arc<Mutex<VecDeque<Reply>>>) {
    while let Ok((stream, _)) = listener.accept().await {
        log.lock().unwrap_or_else(PoisonError::into_inner).connections += 1;
        // A client that never sends its request ends this connection after HANG_GUARD (a failure path only).
        if let Ok(Some(stream)) = tokio::time::timeout(HANG_GUARD, answer(stream, &log, &script)).await {
            // The listener closes before the connection, so the client sees the cut only when no new connection can
            // reach the server.
            drop(listener);
            drop(stream);
            return;
        }
    }
}

/// Reads one request of `stream`, records it, and gives the next reply of the script. Gives the stream back for
/// [`Reply::CutAndStop`].
async fn answer(mut stream: TcpStream, log: &Mutex<Log>, script: &Mutex<VecDeque<Reply>>) -> Option<TcpStream> {
    let seen = read_request(&mut stream).await?;
    log.lock().unwrap_or_else(PoisonError::into_inner).requests.push(seen);
    let reply = script.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
    let (status, headers, body, sized) = match reply {
        Some(Reply::Cut) => return None,
        Some(Reply::CutAndStop) => return Some(stream),
        Some(Reply::Answer { status, headers, body }) => (status, headers, body, true),
        Some(Reply::Unsized { status, body }) => (status, Vec::new(), body, false),
        None => (200, vec![("content-type".to_owned(), "application/json".to_owned())], b"{}".to_vec(), true),
    };
    let mut head = format!("HTTP/1.1 {status} Fake\r\nconnection: close\r\n");
    if sized {
        head.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&body).await;
    let _ = stream.shutdown().await;
    None
}

/// The request of `stream`: the head up to the empty line, then `content-length` bytes of body.
async fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let mut bytes = Vec::new();
    let end = loop {
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        let mut buffer = [0; 4096];
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..read]);
    };
    let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_owned(), first.next()?.to_owned());
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length = headers.iter().find(|(name, _)| name == "content-length").and_then(|(_, value)| value.parse::<usize>().ok()).unwrap_or(0);
    let mut body = bytes[end + 4..].to_vec();
    while body.len() < length {
        let mut buffer = [0; 65536];
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Some(Seen { method, path, headers, body })
}
