//! The harness of the tests of `ferrobase remote` (plan remote-cli-1, ruling 27): a copy of the example app with the
//! fixture package `rmt`, a `serve` on it (port 0), the client binary with a private home, the users of
//! [`common::token_for`] (fact M25), and fake HTTP listeners for the cases that a real server cannot give.
//!
//! Secrets: no token, password or MFA code goes into a panic message, a `Debug` output or the log of a test. A failure
//! message holds a status, a code and the stderr of the client only (the client never prints a secret).

use std::{
    collections::BTreeSet,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, channel},
    },
};

use ferrobase_sync::test_support::{HANG_GUARD, test_id};
use ferrobase_testlog::private_tempdir;
use serde_json::{Value, json};

use crate::common::{self, Server, example_copy, ferrobase, guarded_output, start_app, token_for};

/// The password of each user of [`common::token_for`].
pub const PASSWORD: &str = "a long password of a test user";

/// The variables of the client. A test gives a child only the ones it names.
pub const REMOTE_VARS: [&str; 3] = ["FERROBASE_REMOTE_URL", "FERROBASE_REMOTE_TOKEN", "FERROBASE_REMOTE_CONTEXT"];

/// The fixture package of the remote tests.
fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/remote/packages/rmt")
}

/// A copy of the example app with the package `rmt`, and a running `serve` on it.
pub struct RemoteApp {
    /// The copy of the example app.
    pub app: tempfile::TempDir,
    /// The data directory (mode 0700).
    pub data: tempfile::TempDir,
    /// The running server; dropping it stops the process.
    pub server: Server,
}

/// A session of a user: its access token and its refresh token. `Debug` is not derived: both are secrets.
pub struct Session {
    /// The access token.
    pub access: String,
    /// The refresh token.
    pub refresh: String,
}

impl RemoteApp {
    /// Copies the example app, adds `rmt` to its `packages/`, and starts `serve` on a new data directory.
    pub fn start() -> RemoteApp {
        let app = remote_app_copy();
        let data = private_tempdir();
        let server = start_app(app.path(), data.path());
        RemoteApp { app, data, server }
    }

    /// As [`RemoteApp::start`], with the stderr of the server: each line comes through the channel, read on a thread of
    /// its own.
    pub fn start_logged() -> (RemoteApp, Receiver<String>) {
        let app = remote_app_copy();
        let data = private_tempdir();
        let mut child = common::serve_command(app.path(), data.path()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (send, lines) = channel();
        ferrobase_log::spawn_thread(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
        let url = ready["url"].as_str().expect("the ready line has the URL").to_owned();
        (RemoteApp { app, data, server: Server { child, url } }, lines)
    }

    /// The ids that the call `rmt.touch` makes for the user `name`, one for each of `count` calls over the sync socket.
    pub async fn touch(&self, name: &str, count: usize) -> BTreeSet<String> {
        let (mut client, _) = common::connect_as(self.server.port(), self.data.path(), name, None).await;
        let mut ids = BTreeSet::new();
        for index in 0..count {
            let id = format!("touch-{index}");
            client.send(json!({"t": "call", "id": id, "name": "rmt.touch", "args": {}})).await;
            let answer = loop {
                let frame = client.next().await;
                if frame["t"] == "callResult" && frame["id"] == id.as_str() {
                    break frame;
                }
            };
            assert_eq!(answer["ok"], true, "rmt.touch: {answer}");
            ids.insert(answer["value"]["id"].as_str().expect("rmt.touch gives the id").to_owned());
        }
        ids
    }

    /// Writes `rows` (objects with `id`, `title`, `rank`) as boards of the user `name`, over the sync socket.
    pub async fn boards(&self, name: &str, rows: &[Value]) {
        let (mut client, _) = common::connect_as(self.server.port(), self.data.path(), name, None).await;
        let owner = test_id(name);
        let ops: Vec<Value> = rows
            .iter()
            .map(|row| {
                let mut row = row.clone();
                row["owner"] = json!(owner);
                json!({"op": "insert", "collection": "rmt/boards", "row": row})
            })
            .collect();
        let answer = client.write("boards", Value::Array(ops)).await;
        assert_eq!(answer["ok"], true, "the write of the boards: {answer}");
    }

    /// The URL of the server.
    pub fn url(&self) -> &str {
        &self.server.url
    }

    /// `ferrobase remote <args> --token-store file` with `HOME` and `XDG_CONFIG_HOME` set to `home`, and no variable of
    /// the client. The keychain of the system is never used (ruling 10).
    pub fn remote(&self, home: &Path, args: &[&str]) -> Command {
        remote_command(home, args)
    }

    /// The email of the user of `name` (a user of [`common::token_for`]); the user is made when it does not exist.
    pub fn user(&self, name: &str) -> String {
        token_for(self.data.path(), name);
        email_of(name)
    }

    /// The id of the user of `name`.
    pub fn user_id(name: &str) -> String {
        test_id(name)
    }

    /// `login --url <server> --context <context> --email <user> --password-stdin <extra>` with the password on stdin.
    pub fn login(&self, home: &Path, context: &str, user: &str, extra: &[&str]) -> Output {
        let email = self.user(user);
        let mut args = vec!["login", "--url", self.url(), "--context", context, "--email", &email, "--password-stdin"];
        args.extend_from_slice(extra);
        run_with_stdin(&mut self.remote(home, &args), &format!("{PASSWORD}\n"))
    }

    /// The credential that the file store holds for `context` below `home`.
    pub fn stored_token(home: &Path, context: &str) -> String {
        let path = credential_file(home, context);
        let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("no credential file {}: {error}", path.display()));
        let stored: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| panic!("{} is not JSON", path.display()));
        stored["token"].as_str().unwrap_or_else(|| panic!("{} has no token", path.display())).to_owned()
    }

    /// A session of the user `name` by R2 (sign-in with the password): a fresh proof, so R30 accepts it (B6).
    pub fn sign_in(&self, name: &str) -> Session {
        let email = self.user(name);
        let (status, body) = request(self.url(), "POST", "/api/auth/sign-in", None, Some(&json!({"name": email, "password": PASSWORD})));
        assert_eq!(status, 200, "R2 of {name}: {}", body["error"]);
        session_of(&body)
    }

    /// Ends `session` by R4.
    pub fn sign_out(&self, session: &Session) {
        let body = json!({"refreshToken": session.refresh});
        let (status, answer) = request(self.url(), "POST", "/api/auth/sign-out", Some(&session.access), Some(&body));
        assert_eq!(status, 204, "R4: {}", answer["error"]);
    }

    /// A new API token of the user `name` with `scopes`, by R30 with a fresh session (B6); the session ends after it.
    pub fn scoped_token(&self, name: &str, scopes: &[&str]) -> String {
        scoped_token_on(self.url(), self.data.path(), name, scopes)
    }

    /// The ids of the live API tokens of the user `name` (R29 with a session of the user).
    pub fn live_token_ids(&self, name: &str) -> BTreeSet<String> {
        let access = token_for(self.data.path(), name);
        let (status, body) = request(self.url(), "GET", "/api/auth/tokens", Some(&access), None);
        assert_eq!(status, 200, "R29: {}", body["error"]);
        let tokens = body["tokens"].as_array().expect("R29 gives a list");
        tokens.iter().map(|token| token["id"].as_str().expect("an id").to_owned()).collect()
    }

    /// The status and the body of R55 (`GET /api/auth/tokens/current`) with `token`.
    pub fn token_current(&self, token: &str) -> (u16, Value) {
        request(self.url(), "GET", "/api/auth/tokens/current", Some(token), None)
    }
}

/// The email of the user of `name` (fact M25).
pub fn email_of(name: &str) -> String {
    format!("{name}@example.test")
}

/// A copy of the example app with the package `rmt`.
pub fn remote_app_copy() -> tempfile::TempDir {
    let app = example_copy();
    common::copy_dir(&fixture(), &app.path().join("packages/rmt"));
    app
}

/// A new API token of the user `name` (made when it does not exist) with `scopes` on the server at `url` of the data
/// directory `data` (`serve` or `dev`): R2 with the password, R30, then R4.
pub fn scoped_token_on(url: &str, data: &Path, name: &str, scopes: &[&str]) -> String {
    token_for(data, name);
    let (status, body) = request(url, "POST", "/api/auth/sign-in", None, Some(&json!({"name": email_of(name), "password": PASSWORD})));
    assert_eq!(status, 200, "R2 of {name}: {}", body["error"]);
    let session = session_of(&body);
    let new = json!({"name": "a test token", "scopes": scopes, "expiresInDays": 30});
    let (status, answer) = request(url, "POST", "/api/auth/tokens", Some(&session.access), Some(&new));
    assert_eq!(status, 200, "R30: {}", answer["error"]);
    let (status, ended) =
        request(url, "POST", "/api/auth/sign-out", Some(&session.access), Some(&json!({"refreshToken": session.refresh})));
    assert_eq!(status, 204, "R4: {}", ended["error"]);
    answer["token"].as_str().expect("R30 gives the token").to_owned()
}

/// The status, the `X-Request-Id` and the JSON body of a request with the raw body `body` (for a body that a JSON
/// value of the test cannot hold, such as one over the limit).
pub fn request_raw(url: &str, method: &str, path: &str, token: Option<&str>, body: &[u8]) -> (u16, Option<String>, Value) {
    let mut request = ureq::request(method, &format!("{url}{path}"));
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let answer = request.set("Content-Type", "application/json").send_bytes(body);
    let response = match answer {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{method} {path}: {error}"),
    };
    let (status, id) = (response.status(), response.header("x-request-id").map(str::to_owned));
    let text = response.into_string().expect("a body");
    let body = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).expect("a JSON body") };
    (status, id, body)
}

/// The command of [`RemoteApp::remote`], for a test with no server.
pub fn remote_command(home: &Path, args: &[&str]) -> Command {
    let mut command = ferrobase(&["remote"]);
    command.args(args).args(["--token-store", "file"]).env("HOME", home).env("XDG_CONFIG_HOME", home);
    for name in REMOTE_VARS {
        command.env_remove(name);
    }
    command
}

/// The file of the credential of `context` in the file store below `home` (the configuration directory of spec 2b).
pub fn credential_file(home: &Path, context: &str) -> PathBuf {
    let config = if cfg!(target_os = "linux") { home.join("ferrobase") } else { home.join(".config/ferrobase") };
    config.join("credentials").join(context)
}

/// The output of `command` with `stdin` as its standard input, under the guard of [`guarded_output`].
pub fn run_with_stdin(command: &mut Command, stdin: &str) -> Output {
    let path = private_tempdir();
    let input = path.path().join("stdin");
    std::fs::write(&input, stdin).unwrap();
    command.stdin(std::fs::File::open(&input).unwrap());
    guarded_output(command)
}

/// The output of `command` with a closed standard input.
pub fn run(command: &mut Command) -> Output {
    guarded_output(command.stdin(Stdio::null()))
}

/// The JSON document of the stdout of `output`.
pub fn document(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("stdout is not one JSON document; stderr: {}", String::from_utf8_lossy(&output.stderr)))
}

/// The session of an answer of R2 or R24.
fn session_of(body: &Value) -> Session {
    let text = |key: &str| body[key].as_str().unwrap_or_else(|| panic!("the session answer has no {key}")).to_owned();
    Session { access: text("accessToken"), refresh: text("refreshToken") }
}

/// A request to `path` of `url` with the bearer `token` and the JSON `body`; the status and the JSON body (`Null` for
/// an empty body).
pub fn request(url: &str, method: &str, path: &str, token: Option<&str>, body: Option<&Value>) -> (u16, Value) {
    let mut request = ureq::request(method, &format!("{url}{path}"));
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let answer = match body {
        Some(body) => request.set("Content-Type", "application/json").send_string(&body.to_string()),
        None => request.call(),
    };
    let response = match answer {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{method} {path}: {error}"),
    };
    let status = response.status();
    let text = response.into_string().expect("a body");
    let body = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).expect("a JSON body") };
    (status, body)
}

/// The status and the JSON body of `POST records/write` with the bearer `token`, the header `Idempotency-Key: key` when
/// `key` is given, and the JSON `body`.
pub fn write_request(url: &str, token: &str, key: Option<&str>, body: &Value) -> (u16, Value) {
    let (status, _, answer) = write_request_with_id(url, token, key, body);
    (status, answer)
}

/// [`write_request`] that also gives the `X-Request-Id` of the answer.
pub fn write_request_with_id(url: &str, token: &str, key: Option<&str>, body: &Value) -> (u16, Option<String>, Value) {
    let mut request = ureq::request("POST", &format!("{url}/api/ferrobase/v1/records/write"))
        .set("Authorization", &format!("Bearer {token}"))
        .set("Content-Type", "application/json");
    if let Some(key) = key {
        request = request.set("Idempotency-Key", key);
    }
    let response = match request.send_string(&body.to_string()) {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("POST records/write: {error}"),
    };
    let (status, id) = (response.status(), response.header("x-request-id").map(str::to_owned));
    let text = response.into_string().expect("a body");
    (status, id, serde_json::from_str(&text).expect("a JSON body"))
}

/// The status and the JSON body of `POST records/write` sent as raw HTTP/1.1 bytes, with the bearer `token`, each
/// header line of `headers` (a name may come two times, which an HTTP client of a test does not send), and the JSON
/// `body`.
pub fn raw_write(url: &str, token: &str, headers: &[(&str, &str)], body: &Value) -> (u16, Value) {
    let host = url.strip_prefix("http://").expect("a plain URL of a test server");
    let mut stream = TcpStream::connect(host).unwrap();
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let body = body.to_string();
    let extra: String = headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    let head = format!(
        "POST /api/ferrobase/v1/records/write HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body.as_bytes())).unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let text = String::from_utf8_lossy(&answer);
    let status = text.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or_else(|| panic!("no status line: {text}"));
    let json = text.split_once("\r\n\r\n").map_or("", |(_, json)| json);
    (status, serde_json::from_str(json).unwrap_or_else(|_| panic!("the answer body is not one JSON value: {text}")))
}

/// A private home where the user `name` is signed in to `app` as the context `main` with `extra` login flags.
pub fn signed_in_home(app: &RemoteApp, name: &str, extra: &[&str]) -> tempfile::TempDir {
    let home = private_tempdir();
    let login = app.login(home.path(), "main", name, extra);
    assert_eq!(login.status.code(), Some(0), "login of {name}: {}", String::from_utf8_lossy(&login.stderr));
    home
}

/// [`RemoteApp::remote`] with the pair of the environment: the URL of `app` and `token`.
pub fn env_remote(app: &RemoteApp, home: &Path, token: &str, args: &[&str]) -> Command {
    let mut command = app.remote(home, args);
    command.env("FERROBASE_REMOTE_URL", app.url()).env("FERROBASE_REMOTE_TOKEN", token);
    command
}

/// The log line of the guard of `rmt/items` in the fixture (`server/index.ts`).
pub const GUARD_LINE: &str = "rmt_items_guard_ran";

/// Reads the stderr lines of a server of [`RemoteApp::start_logged`] up to the next `data_api` line of `route` (such as
/// `records.write`), and gives the number of lines of the guard of `rmt/items` before it, and that line. The guard of a
/// write runs before the write ends, so its line comes before the `data_api` line of its request.
pub fn guard_lines_until(lines: &Receiver<String>, route: &str) -> (usize, String) {
    let mut guards = 0;
    loop {
        let line = lines.recv_timeout(HANG_GUARD).unwrap_or_else(|_| panic!("no data_api line of {route} came"));
        if line.contains(GUARD_LINE) {
            guards += 1;
        } else if line.contains("data_api") && line.contains(route) {
            return (guards, line);
        }
    }
}

/// The parts of 8 characters of `secret` that are in `text`.
pub fn secret_parts_in(secret: &str, text: &str) -> usize {
    (0..=secret.len().saturating_sub(8)).filter(|start| text.contains(&secret[*start..(*start + 8).min(secret.len())])).count()
}

/// A fake HTTP server on a loopback port: its thread answers each connection with one fixed answer and records the
/// head of each request. The thread records a request before it answers, so after the client has ended the record is
/// complete: a test reads it with no wait. A client that a change sends here by mistake gets the answer at once and
/// does not hang the test. The drop stops the thread.
pub struct FakeServer {
    port: u16,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeServer {
    /// A server on `127.0.0.1`, port 0, that answers `answer` (see [`http_answer`]).
    pub fn start(answer: String) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (requests, stop) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
        let (record, stopped) = (requests.clone(), stop.clone());
        let thread = ferrobase_log::spawn_thread(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(mut stream) = stream else { continue };
                stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
                let request = read_head(&mut stream);
                record.lock().unwrap_or_else(PoisonError::into_inner).push(request);
                let _ = stream.write_all(answer.as_bytes()).and_then(|()| stream.flush());
            }
        });
        FakeServer { port, requests, stop, thread: Some(thread) }
    }

    /// The port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The URL of the server.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The head of each request so far (a connection with no byte gives an empty one).
    pub fn requests(&self) -> Vec<Vec<u8>> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // A connection wakes the accept of the thread, which then sees the stop.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The head of the request on `stream` (up to the empty line), or the bytes up to the end of the stream.
fn read_head(stream: &mut TcpStream) -> Vec<u8> {
    let (mut request, mut buffer) = (Vec::new(), [0_u8; 4096]);
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }
    request
}

/// The answer of a fake server: 404 with an error document.
pub fn not_found() -> String {
    http_answer("404 Not Found", &[], &json!({"error": {"code": "not_found", "message": "no such route"}}))
}

/// An HTTP/1.1 answer with `status` (such as `404 Not Found`), the extra header lines `headers`, and the JSON `body`.
pub fn http_answer(status: &str, headers: &[&str], body: &Value) -> String {
    let body = body.to_string();
    let extra: String = headers.iter().map(|line| format!("{line}\r\n")).collect();
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}",
        body.len()
    )
}

/// The TOTP code of `secret` (base32 with no padding, as R25 gives it) for the step `step` (30 s each).
pub fn totp_code(secret: &str, step: u64) -> String {
    let bytes = data_encoding::BASE32_NOPAD.decode(secret.as_bytes()).expect("a base32 secret");
    format!("{:06}", ferrobase_auth::totp::code_at(&bytes, step))
}

/// The TOTP step of now.
pub fn totp_step_now() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    now.as_secs() / 30
}
