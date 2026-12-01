//! A test server and a WebSocket test client. Compiled only with the `test-support` feature.
use std::{collections::VecDeque, future::IntoFuture, sync::Arc, time::Duration};

use ferrobase_data::{Database, HooksFactory, Options, PackageName, Schema};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

use crate::server::{Hub, router};

const TIME_LIMIT: Duration = Duration::from_secs(2);

/// A server on a free port of 127.0.0.1, with its database in a temporary directory that lives as long as it.
pub struct TestServer {
    /// The port.
    pub port: u16,
    /// The hub, to look at its connections.
    pub hub: Arc<Hub>,
    _dir: tempfile::TempDir,
}

/// The package of the test server's schema and migration: its collections have the addresses `notes/<collection>`.
pub const PACKAGE: &str = "notes";

/// Serves a new database on a free port. `schema_json` is the compiled schema of the package `notes`,
/// and the migration is applied for that package.
pub async fn start(schema_json: &str, migration_sql: &str, hooks: HooksFactory) -> TestServer {
    start_with_hub(schema_json, migration_sql, hooks, Hub::new()).await
}

/// Like `start`, with a hub whose connections buffer at most `commits` commits each.
pub async fn start_with_commit_buffer(schema_json: &str, migration_sql: &str, hooks: HooksFactory, commits: usize) -> TestServer {
    start_with_hub(schema_json, migration_sql, hooks, Hub::with_commit_buffer(commits)).await
}

async fn start_with_hub(schema_json: &str, migration_sql: &str, hooks: HooksFactory, hub: Arc<Hub>) -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let migrations = dir.path().join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(migrations.join("0001_notes.sql"), migration_sql).unwrap();
    let options = Options { hooks, on_commit: hub.on_commit() };
    let schema = Schema::from_compiled(&PackageName::parse(PACKAGE).unwrap(), schema_json).unwrap();
    let database = Database::open(&dir.path().join("data"), schema, options).unwrap();
    database.migrate(PACKAGE, &migrations).unwrap();
    database.check_tables().unwrap();
    hub.attach(Arc::new(database));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(axum::serve(listener, router(hub.clone())).into_future());
    TestServer { port, hub, _dir: dir }
}

/// A WebSocket client of the protocol, for tests. Each method panics when the socket fails.
pub struct Client {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    backlog: VecDeque<Value>,
}

impl Client {
    /// Opens the socket and sends nothing.
    pub async fn connect_raw(port: u16) -> Client {
        let (socket, _) = connect_async(format!("ws://127.0.0.1:{port}/ws")).await.unwrap();
        Client { socket, backlog: VecDeque::new() }
    }

    /// Opens the socket, sends `hello` and waits for `ready`.
    pub async fn connect(port: u16, user: &str) -> Client {
        let mut client = Client::connect_raw(port).await;
        client.send(json!({"t": "hello", "userId": user})).await;
        let ready = client.next().await;
        assert_eq!(ready["t"], "ready", "{ready}");
        client
    }

    /// Sends a message as one text frame.
    pub async fn send(&mut self, message: Value) {
        self.send_text(message.to_string()).await;
    }

    /// Sends a text frame as it is, also one that is not JSON.
    pub async fn send_text(&mut self, text: String) {
        self.socket.send(Message::text(text)).await.unwrap();
    }

    /// The next message. Panics when none comes in 2 seconds or the socket is closed.
    pub async fn next(&mut self) -> Value {
        if let Some(message) = self.backlog.pop_front() {
            return message;
        }
        loop {
            let frame = tokio::time::timeout(TIME_LIMIT, self.socket.next())
                .await
                .expect("no message in 2 seconds")
                .expect("the socket closed")
                .unwrap();
            match frame {
                Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    /// Reads until the server closes the socket and returns the number of messages read before it.
    /// Panics when nothing comes for 2 seconds.
    pub async fn read_until_closed(&mut self) -> usize {
        let mut count = std::mem::take(&mut self.backlog).len();
        loop {
            match tokio::time::timeout(TIME_LIMIT, self.socket.next()).await.expect("the socket did not close in 2 seconds") {
                None | Some(Err(_) | Ok(Message::Close(_))) => return count,
                Some(Ok(Message::Text(_))) => count += 1,
                Some(Ok(_)) => {}
            }
        }
    }

    /// Panics when a message comes during `wait`.
    pub async fn expect_none(&mut self, wait: Duration) {
        assert!(self.backlog.is_empty(), "unexpected messages {:?}", self.backlog);
        if let Ok(frame) = tokio::time::timeout(wait, self.socket.next()).await {
            panic!("unexpected message {frame:?}");
        }
    }

    /// Sends a `write` and returns its `writeResult`. A message that comes before the result
    /// (the `commit` of the write may) is kept, in order, for the next call of `next`.
    pub async fn write(&mut self, id: &str, ops: Value) -> Value {
        self.send(json!({"t": "write", "id": id, "ops": ops})).await;
        let mut earlier = Vec::new();
        loop {
            let message = self.next().await;
            if message["t"] == "writeResult" && message["id"] == id {
                self.backlog.extend(earlier);
                return message;
            }
            earlier.push(message);
        }
    }
}
