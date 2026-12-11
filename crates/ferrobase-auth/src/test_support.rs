//! The test helpers of the auth crate (feature `test-support`): [`TestAuth`], a server of `/api/auth` on a free port
//! with a database in a temporary directory, a hub and a [`TestClock`]; and a raw HTTP client, so that a test can send
//! any bytes (a header that is not UTF-8, a body with chunks). Later tasks add to it.
use std::{
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
};

use ferrobase_data::{Database, Options, PackageName, Schema, UserChange};
use ferrobase_sync::{
    limits::{AllowedOrigin, HubConfig},
    server::Hub,
    test_support::{CORE_SCHEMA, TestClock},
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    http::{HttpState, api_with},
    secrets::EnvValues,
    settings::{AuthSettings, Sources},
    throttle::Throttle,
};

/// The public URL of a test server when the patch gives none.
pub const TEST_PUBLIC_URL: &str = "https://app.example.test";

/// The start-time settings of a test server, as flags: (key, value).
#[derive(Debug, Clone, Default)]
pub struct SettingsPatch {
    /// The flags, in order; a later one wins.
    pub flags: Vec<(String, String)>,
}

impl SettingsPatch {
    /// The patch with one more flag.
    #[must_use]
    pub fn set(mut self, key: &str, value: &str) -> SettingsPatch {
        self.flags.push((key.to_string(), value.to_string()));
        self
    }

    fn settings(&self) -> AuthSettings {
        let mut flags = self.flags.clone();
        if !flags.iter().any(|(key, _)| key == "http.publicUrl") {
            flags.push(("http.publicUrl".to_string(), TEST_PUBLIC_URL.to_string()));
        }
        let sources = Sources { flags, env: EnvValues::new(Default::default(), Default::default()), package_json: Value::Null };
        AuthSettings::load(&sources).unwrap_or_else(|error| panic!("the test settings do not load: {}", error.message))
    }
}

/// A server of `/api/auth` for a test. Dropping it stops the server.
pub struct TestAuth {
    address: SocketAddr,
    clock: TestClock,
    database: Arc<Database>,
    user_changes: Arc<Mutex<Vec<UserChange>>>,
    server: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl TestAuth {
    /// Starts the database (core `users`, the auth tables and the guard) in a temporary directory, the hub, and the
    /// router of [`api`](crate::http::api) on a free port of 127.0.0.1, with a [`TestClock`] at a fixed time. With the feature
    /// `test-routes`, the router also has the test route `POST /api/auth/_test/echo`.
    ///
    /// # Panics
    ///
    /// When a part does not start: this is a test helper.
    pub async fn start(patch: SettingsPatch) -> TestAuth {
        TestAuth::start_with(patch, test_routes()).await
    }

    /// As [`TestAuth::start`], with the router of [`api`](crate::http::api) alone, as the binary serves it: never the test route.
    ///
    /// # Panics
    ///
    /// As [`TestAuth::start`].
    pub async fn start_without_test_routes(patch: SettingsPatch) -> TestAuth {
        TestAuth::start_with(patch, axum::Router::new()).await
    }

    async fn start_with(patch: SettingsPatch, extra: axum::Router<HttpState>) -> TestAuth {
        let settings = patch.settings();
        let dir = tempfile::tempdir().expect("a temporary directory");
        let clock = TestClock::at(1_700_000_000_000);
        let user_changes: Arc<Mutex<Vec<UserChange>>> = Arc::default();
        let database = Arc::new(open_database(dir.path(), &clock, user_changes.clone()));
        let origin = AllowedOrigin::parse(&settings.public_origin()).expect("the public origin");
        let hub = Hub::with_config(HubConfig { allowed_origins: vec![origin], ..HubConfig::default() });
        let timer: Arc<dyn ferrobase_sync::time::Timer> = Arc::new(clock.clone());
        let state = HttpState { throttle: Arc::new(Throttle::new(&settings, timer.clone())), settings: Arc::new(settings), timer, hub };
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("a port");
        let address = listener.local_addr().expect("the address");
        let service = api_with(state, extra).into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, service).await;
        });
        TestAuth { address, clock, database, user_changes, server, _dir: dir }
    }

    /// A client of this server with no header of its own.
    #[must_use]
    pub fn http(&self) -> HttpClient {
        HttpClient { address: self.address, headers: Vec::new() }
    }

    /// The clock of the server.
    #[must_use]
    pub fn clock(&self) -> &TestClock {
        &self.clock
    }

    /// The database of the server.
    #[must_use]
    pub fn database(&self) -> &Arc<Database> {
        &self.database
    }

    /// The `users` changes that the writer gave so far (ruling R-f).
    #[must_use]
    pub fn user_changes(&self) -> Vec<UserChange> {
        self.user_changes.lock().map(|changes| changes.clone()).unwrap_or_default()
    }

    /// The address of the server.
    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

impl Drop for TestAuth {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn open_database(dir: &Path, clock: &TestClock, user_changes: Arc<Mutex<Vec<UserChange>>>) -> Database {
    let mut schema = Schema::from_compiled(&PackageName::core(), CORE_SCHEMA).expect("the core schema");
    schema.validate().expect("a valid core schema");
    let options = Options {
        on_user_changes: Box::new(move |found| {
            if let Ok(mut changes) = user_changes.lock() {
                changes.extend(found);
            }
        }),
        clock: Arc::new(clock.clone()),
        wait_for_disk: false,
        ..Options::default()
    };
    let database = Database::open(&dir.join("db"), schema.clone(), options).expect("the database opens");
    let statements = ferrobase_migrate::create_statements(&schema, "users").expect("the DDL of users");
    // Before the guard: the test stands for the migrations of `serve`.
    database
        .with_writer(move |conn| statements.iter().try_for_each(|statement| conn.execute_batch(statement)))
        .expect("the writer")
        .expect("the users table");
    crate::schema::install(&database).expect("the auth tables");
    database
}

/// A raw HTTP/1.1 client of a [`TestAuth`]: one connection for each request.
#[derive(Debug, Clone)]
pub struct HttpClient {
    address: SocketAddr,
    headers: Vec<(String, Vec<u8>)>,
}

impl HttpClient {
    /// The client with one more header, of any bytes.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: impl AsRef<[u8]>) -> HttpClient {
        self.headers.push((name.to_string(), value.as_ref().to_vec()));
        self
    }

    /// The client with `Authorization: Bearer <token>`.
    #[must_use]
    pub fn with_bearer(self, token: &str) -> HttpClient {
        self.with_header("Authorization", format!("Bearer {token}"))
    }

    /// The client with an `Origin`.
    #[must_use]
    pub fn with_origin(self, origin: &str) -> HttpClient {
        self.with_header("Origin", origin)
    }

    /// The client with a `Cookie`.
    #[must_use]
    pub fn with_cookie(self, cookie: &str) -> HttpClient {
        self.with_header("Cookie", cookie)
    }

    /// `POST` of `body` as JSON.
    pub async fn post(&self, path: &str, body: &Value) -> Reply {
        let bytes = serde_json::to_vec(body).unwrap_or_default();
        self.send("POST", path, Some("application/json"), bytes).await
    }

    /// `GET`.
    pub async fn get(&self, path: &str) -> Reply {
        self.send("GET", path, None, Vec::new()).await
    }

    /// A request with `Content-Length`.
    pub async fn send(&self, method: &str, path: &str, content_type: Option<&str>, body: Vec<u8>) -> Reply {
        let mut head = self.head(method, path, content_type);
        head.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        head.extend_from_slice(&body);
        self.exchange(head).await
    }

    /// A request with `Transfer-Encoding: chunked` and no length, in chunks of 4 KiB.
    pub async fn send_chunked(&self, method: &str, path: &str, content_type: Option<&str>, body: Vec<u8>) -> Reply {
        let mut head = self.head(method, path, content_type);
        head.extend_from_slice(b"Transfer-Encoding: chunked\r\n\r\n");
        for chunk in body.chunks(4096) {
            head.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            head.extend_from_slice(chunk);
            head.extend_from_slice(b"\r\n");
        }
        head.extend_from_slice(b"0\r\n\r\n");
        self.exchange(head).await
    }

    fn head(&self, method: &str, path: &str, content_type: Option<&str>) -> Vec<u8> {
        let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n", self.address).into_bytes();
        if let Some(content_type) = content_type {
            head.extend_from_slice(format!("Content-Type: {content_type}\r\n").as_bytes());
        }
        for (name, value) in &self.headers {
            head.extend_from_slice(name.as_bytes());
            head.extend_from_slice(b": ");
            head.extend_from_slice(value);
            head.extend_from_slice(b"\r\n");
        }
        head
    }

    async fn exchange(&self, request: Vec<u8>) -> Reply {
        let mut stream = tokio::net::TcpStream::connect(self.address).await.expect("a connection to the test server");
        stream.write_all(&request).await.expect("the request is sent");
        let mut raw = Vec::new();
        // The server may close before it read the whole body (413); the answer is read all the same.
        let _ = stream.read_to_end(&mut raw).await;
        Reply::parse(&raw)
    }
}

/// An answer of the test server.
#[derive(Debug, Clone)]
pub struct Reply {
    /// The status.
    pub status: u16,
    /// The headers, with names in lower case.
    pub headers: Vec<(String, String)>,
    /// The body, with chunks joined.
    pub body: Vec<u8>,
}

impl Reply {
    fn parse(raw: &[u8]) -> Reply {
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or_else(|| panic!("no answer head: {raw:?}"));
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let mut lines = head.split("\r\n");
        let status = lines.next().and_then(|line| line.split(' ').nth(1)).and_then(|code| code.parse().ok()).expect("a status line");
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        let rest = &raw[split + 4..];
        let chunked = headers.iter().any(|(name, value)| name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked"));
        let body = if chunked { dechunk(rest) } else { rest.to_vec() };
        Reply { status, headers, body }
    }

    /// The first header `name` (lower case).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(found, _)| found == name).map(|(_, value)| value.as_str())
    }

    /// The body as JSON.
    ///
    /// # Panics
    ///
    /// When the body is not JSON.
    #[must_use]
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&self.body)))
    }
}

fn dechunk(mut rest: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    while let Some(end) = rest.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&rest[..end]).trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = end + 2;
        body.extend_from_slice(&rest[start..(start + size).min(rest.len())]);
        rest = rest.get(start + size + 2..).unwrap_or_default();
    }
    body
}

/// The test routes, with the feature `test-routes`.
#[cfg(feature = "test-routes")]
fn test_routes() -> axum::Router<HttpState> {
    echo::routes()
}

/// No test route: the feature `test-routes` is off.
#[cfg(not(feature = "test-routes"))]
fn test_routes() -> axum::Router<HttpState> {
    axum::Router::new()
}

/// The test route `POST /api/auth/_test/echo` (feature `test-routes`).
#[cfg(feature = "test-routes")]
mod echo {
    use axum::{Json, Router, routing::post};
    use serde::Deserialize;
    use serde_json::{Value, json};

    use crate::{
        AuthResult,
        http::{
            HttpState,
            address::stored,
            guard::{Bearer, ClientInfo, JsonBody, UlidId, limit_text},
        },
    };

    /// The two paths of the test route.
    pub(super) fn routes() -> Router<HttpState> {
        Router::new().route("/_test/echo", post(echo)).route("/_test/echo/{id}", post(echo_id))
    }

    /// The body of the test route.
    #[derive(Deserialize)]
    struct EchoBody {
        name: String,
        password: Option<String>,
        /// Any text, to make a body of a given size.
        #[serde(default)]
        note: Option<String>,
    }

    /// `POST /api/auth/_test/echo`: it stands for the routes of later tasks. It takes a bearer, the client, and a JSON
    /// body with `name` (at most 1024 bytes) and `password` (at most 256 bytes), and answers what it read.
    async fn echo(bearer: Bearer, client: ClientInfo, JsonBody(body): JsonBody<EchoBody>) -> AuthResult<Json<Value>> {
        answer(None, &bearer, &client, &body)
    }

    /// `POST /api/auth/_test/echo/{id}`: as [`echo`], with a ULID in the path.
    async fn echo_id(
        UlidId(id): UlidId,
        bearer: Bearer,
        client: ClientInfo,
        JsonBody(body): JsonBody<EchoBody>,
    ) -> AuthResult<Json<Value>> {
        answer(Some(id), &bearer, &client, &body)
    }

    fn answer(id: Option<String>, bearer: &Bearer, client: &ClientInfo, body: &EchoBody) -> AuthResult<Json<Value>> {
        limit_text("name", &body.name, 1024)?;
        if let Some(password) = &body.password {
            limit_text("password", password, 256)?;
        }
        Ok(Json(json!({
            "name": body.name,
            "id": id,
            "clientAddress": client.ip.to_string(),
            "storedAddress": stored(client.ip),
            "userAgent": client.user_agent,
            "browser": client.browser,
            "bearer": bearer.0.is_some(),
            "noteBytes": body.note.as_ref().map_or(0, String::len),
        })))
    }
}
