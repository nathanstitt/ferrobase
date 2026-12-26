//! The harness of the DAV tests (plan dav-2, ruling 19): a seeded copy of the example app, a `serve` on it with port 0,
//! and a DAV client with Basic. Each `tests/dav_*.rs` file declares `mod common;` and `mod dav_support;`.
//!
//! Secrets: no password and no `Authorization` header goes into a panic message, a `Debug` output or the log of a test.
pub mod report;

use std::{collections::BTreeMap, io::Read as _, path::Path};

use ferrobase_data::seed::{seed_row_id, seed_user_id};
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use serde_json::Value;

use crate::common::{self, PUBLIC_URL, Server, auth_json, example_copy, exit_output, ferrobase, serve_command};

/// The password of each seeded user (`example/packages/drive/seed.ts`).
pub const SEED_PASSWORD: &str = "seed-password";

/// The seed environment of the harness.
pub const SEED_ENV: &str = "test";

/// The ids that the seed gives (the same at each run, fact M10).
pub struct Seeded {
    /// The user `ann@example.test`.
    pub ann: String,
    /// The user `bob@example.test`.
    pub bob: String,
    /// The user `carl@example.test`.
    pub carl: String,
    /// Ann's root folder `Documents`.
    pub ann_root: String,
    /// The folder `Documents/Shared`, with a `reader` share to Bob.
    pub shared_folder: String,
    /// The file `Documents/Shared/a.txt`.
    pub file_a: String,
    /// Ann's calendar `Work` (Europe/Berlin).
    pub work: String,
    /// Ann's calendar `Home`, with a `reader` membership of Bob.
    pub home: String,
    /// Bob's calendar `Bob`, with a `writer` membership of Ann.
    pub bob_cal: String,
    /// The weekly Berlin series of `Work`, with an EXDATE, a moved and a cancelled instance.
    pub series: String,
    /// The all-day event of `Work` on 2026-05-01.
    pub allday: String,
    /// The weekly New York series of `Home` that crosses 2026-03-08.
    pub dst_series: String,
    /// The VTODO of `Work`, with a DUE.
    pub todo: String,
    /// Ann's address book `Ann`.
    pub ann_book: String,
    /// Bob's address book `Bob`.
    pub bob_book: String,
    /// Ann's address book `Shared`, with a `reader` membership of Bob.
    pub shared_book: String,
    /// The 4.0 group `Team` of `Ann`, whose two `MEMBER` lines name `card_pref` and `zoe_card`.
    pub ann_group: String,
    /// The 4.0 card of `Ann` with three emails (`PREF=1` on the second) and a `PHOTO`.
    pub card_pref: String,
    /// The 3.0 card of `Ann` from Apple, with `type=pref` on its second email.
    pub apple_card: String,
    /// The card `Zoë Ångström` of `Ann`.
    pub zoe_card: String,
    /// The card of `Shared`.
    pub shared_card: String,
    /// The card of `Bob`.
    pub bob_card: String,
    /// The 3.0 Apple group of `Bob` (`X-ADDRESSBOOKSERVER-KIND:group`), whose member is `bob_card`.
    pub bob_group: String,
}

impl Seeded {
    /// The ids of the seeds of `drive`, `calendar` and `contacts` in the environment [`SEED_ENV`].
    pub fn ids() -> Seeded {
        let row = |package: &str, key: &str| {
            seed_row_id(package, SEED_ENV, key).unwrap_or_else(|| panic!("no seed id for the key {key} of {package}"))
        };
        Seeded {
            ann: seed_user_id("ann@example.test"),
            bob: seed_user_id("bob@example.test"),
            carl: seed_user_id("carl@example.test"),
            ann_root: row("drive", "documents"),
            shared_folder: row("drive", "shared"),
            file_a: row("drive", "a.txt"),
            work: row("calendar", "work"),
            home: row("calendar", "home"),
            bob_cal: row("calendar", "bob_cal"),
            series: row("calendar", "series"),
            allday: row("calendar", "allday"),
            dst_series: row("calendar", "dst_series"),
            todo: row("calendar", "todo"),
            ann_book: row("contacts", "ann_book"),
            bob_book: row("contacts", "bob_book"),
            shared_book: row("contacts", "shared_book"),
            ann_group: row("contacts", "ann_group"),
            card_pref: row("contacts", "card_pref"),
            apple_card: row("contacts", "apple_card"),
            zoe_card: row("contacts", "zoe_card"),
            shared_card: row("contacts", "shared_card"),
            bob_card: row("contacts", "bob_card"),
            bob_group: row("contacts", "bob_group"),
        }
    }
}

/// The text of the file `path` of `app` with `from` replaced by `to`; the file must hold `from`.
pub(crate) fn replace_in(app: &Path, path: &str, from: &str, to: &str) {
    let file = app.join(path);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(from), "{path} has no {from}");
    std::fs::write(&file, text.replace(from, to)).unwrap();
}

/// An edit for [`DavApp::start_edited`]: the read rule of the collection of `packages/<package>/schema.ts` whose rule is
/// `read: (<var>): RuleExpr =>` with an `or(` hides each row whose `field` is `Hidden`. `shown` is a rule text that
/// starts with a comma (a further term that lets a user read a `Hidden` row), or empty (no user reads it). `close` is the
/// start of the line after the end of the read rule (`create: (<var>)`). The schema must not import `isNull` or `ne`.
pub fn hide_hidden(app: &Path, package: &str, var: &str, field: &str, close: &str, shown: &str) {
    let schema = format!("packages/{package}/schema.ts");
    replace_in(app, &schema, "import { and,", "import { and, isNull, ne,");
    let read = format!("read: ({var}): RuleExpr =>\n            ");
    replace_in(
        app,
        &schema,
        &format!("{read}or("),
        &format!("{read}and(or(isNull({var}.{field}), ne({var}.{field}, 'Hidden'){shown}), or("),
    );
    replace_in(app, &schema, &format!("\n            ),\n        {close}"), &format!("\n            )),\n        {close}"));
}

/// An edit for [`DavApp::start_edited`]: the read rule of `calendar/events` hides each event whose title is `Hidden`,
/// from each user.
pub fn hide_titled(app: &Path) {
    hide_hidden(app, "calendar", "event", "title", "create: (event)", "");
}

/// An edit for [`DavApp::start_edited`]: as [`hide_titled`], but the owner of the calendar reads the event, so the owner
/// can change it while it stays hidden from each member.
pub fn hide_titled_from_members(app: &Path) {
    let owner = ", exists(calendars, (calendar) => and(eq(calendar.id, event.calendar), eq(calendar.owner, user.id)))";
    hide_hidden(app, "calendar", "event", "title", "create: (event)", owner);
}

/// An edit for [`DavApp::start_edited`]: the `read` hook of the calendar entry throws for each event whose title is
/// `Throws` (a failed hook, S33), and gives no change for each other event.
pub fn read_hook_throws(app: &Path) {
    let file = app.join("packages/calendar/server/index.ts");
    let old = std::fs::read_to_string(&file).unwrap();
    let hook = "\nregistries.provide('dav.hooks', async (input) => {\n\
        if (input.event === 'read' && input.row?.title === 'Throws') throw new Error('the hook fails')\n\
        return { ok: true }\n\
    })\n";
    std::fs::write(&file, old + hook).unwrap();
}

/// A seeded copy of the example app and a running `serve` (port 0) on it.
pub struct DavApp {
    /// The copy of the example app (without its `node_modules`, which is a link).
    pub app: tempfile::TempDir,
    /// The data directory of the server (mode 0700), which the seed made.
    pub data: tempfile::TempDir,
    /// The running `serve` on `app` and `data`; dropping it stops the process.
    pub server: Server,
    /// The ids that the seed gave.
    pub seeded: Seeded,
    /// The standard error of the seed run (its `info` lines).
    pub seed_log: String,
}

impl DavApp {
    /// A seeded copy and a server on it, with no setting.
    pub fn start() -> DavApp {
        DavApp::start_with(&[])
    }

    /// A seeded copy and a server on it, with one `--set` flag for each item of `set` (`key=value`).
    pub fn start_with(set: &[&str]) -> DavApp {
        DavApp::start_edited(|_| {}, set)
    }

    /// As [`DavApp::start_with`], on a copy that `edit` changes before the seed.
    pub fn start_edited(edit: impl FnOnce(&Path), set: &[&str]) -> DavApp {
        let (app, data, seed_log) = DavApp::seeded_copy(edit);
        let server = DavApp::serve(&app, &data, set, &[]);
        DavApp { app, data, server, seeded: Seeded::ids(), seed_log }
    }

    /// As [`DavApp::start_edited`] with no setting, and the environment variables `env` for the server.
    pub fn start_env(edit: impl FnOnce(&Path), env: &[(&str, &str)]) -> DavApp {
        let (app, data, seed_log) = DavApp::seeded_copy(edit);
        let server = DavApp::serve(&app, &data, &[], env);
        DavApp { app, data, server, seeded: Seeded::ids(), seed_log }
    }

    /// Stops the server in order (SIGTERM, then the wait for its end) and starts a new one on the same copy and data
    /// directory, with the environment variables `env`.
    pub fn restart(self, env: &[(&str, &str)]) -> DavApp {
        let DavApp { app, data, server, seeded, seed_log } = self;
        drop(server);
        let server = DavApp::serve(&app, &data, &[], env);
        DavApp { app, data, server, seeded, seed_log }
    }

    /// A running `serve` on `app` and `data`, with one `--set` flag for each item of `set` and the environment `env`.
    fn serve(app: &tempfile::TempDir, data: &tempfile::TempDir, set: &[&str], env: &[(&str, &str)]) -> Server {
        let mut serve = serve_command(app.path(), data.path());
        for item in set {
            serve.args(["--set", item]);
        }
        for (name, value) in env {
            serve.env(name, value);
        }
        common::start_command(&mut serve)
    }

    /// As [`DavApp::start_edited`] with no setting, and the log of the server in JSON, which the second value gives.
    pub fn start_logged(edit: impl FnOnce(&Path)) -> (DavApp, ServerLog) {
        let (app, data, seed_log) = DavApp::seeded_copy(edit);
        let (server, log) = DavApp::serve_logged(&app, &data, &[]);
        (DavApp { app, data, server, seeded: Seeded::ids(), seed_log }, log)
    }

    /// As [`DavApp::start_logged`], with the debug line at the end of each name task of a listing
    /// (`dav_listed_names_done`), which [`ServerLog::names_done`] waits for.
    pub fn start_names_logged(edit: impl FnOnce(&Path)) -> (DavApp, ServerLog) {
        let (app, data, seed_log) = DavApp::seeded_copy(edit);
        let (server, log) = DavApp::serve_logged(&app, &data, &[("RUST_LOG", "info,ferrobase_pkg_dav::names=debug")]);
        (DavApp { app, data, server, seeded: Seeded::ids(), seed_log }, log)
    }

    /// As [`DavApp::restart`], with the log of the new server in JSON, which the second value gives.
    pub fn restart_logged(self, env: &[(&str, &str)]) -> (DavApp, ServerLog) {
        let DavApp { app, data, server, seeded, seed_log } = self;
        drop(server);
        let (server, log) = DavApp::serve_logged(&app, &data, env);
        (DavApp { app, data, server, seeded, seed_log }, log)
    }

    /// As [`DavApp::start_logged`] with no edit, and the hold after the guards of a write (`--test-hold-after-guards`): a
    /// line `arm` on the third value arms the hold (the log says `guards_armed`), the next user's write whose guards ran
    /// waits after them (the log says `guards_held`), and each other line lets the oldest held write go on.
    pub fn start_held_guards() -> (DavApp, ServerLog, std::process::ChildStdin) {
        DavApp::start_held_guards_edited(|_| {})
    }

    /// As [`DavApp::start_held_guards`], with `edit` run on the copy of the app before the seed.
    pub fn start_held_guards_edited(edit: impl FnOnce(&Path)) -> (DavApp, ServerLog, std::process::ChildStdin) {
        let (app, data, seed_log) = DavApp::seeded_copy(edit);
        let (mut server, log) = DavApp::serve_logged_with(&app, &data, &[], &["--test-hold-after-guards"]);
        let stdin = server.child.stdin.take().expect("the stdin of the server is a pipe");
        (DavApp { app, data, server, seeded: Seeded::ids(), seed_log }, log, stdin)
    }

    /// A running `serve` on `app` and `data` with the environment `env` and its log in JSON (level `info`).
    fn serve_logged(app: &tempfile::TempDir, data: &tempfile::TempDir, env: &[(&str, &str)]) -> (Server, ServerLog) {
        DavApp::serve_logged_with(app, data, env, &[])
    }

    /// As [`DavApp::serve_logged`], with the arguments `args` and a pipe on the standard input of the server.
    fn serve_logged_with(app: &tempfile::TempDir, data: &tempfile::TempDir, env: &[(&str, &str)], args: &[&str]) -> (Server, ServerLog) {
        let mut serve = serve_command(app.path(), data.path());
        serve.args(["--log-format", "json"]).args(args).env("RUST_LOG", "info").stdin(std::process::Stdio::piped());
        for (name, value) in env {
            serve.env(name, value);
        }
        let mut child = serve.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        // The reader starts before the wait for the ready line: a full pipe would stop the server before it is ready.
        let stderr = child.stderr.take().expect("the stderr of the server is a pipe");
        let (sent, lines) = std::sync::mpsc::channel();
        ferrobase_log::spawn_thread(move || {
            for line in std::io::BufRead::lines(std::io::BufReader::new(stderr)).map_while(Result::ok) {
                if sent.send(serde_json::from_str(&line).unwrap_or(Value::String(line))).is_err() {
                    return;
                }
            }
        });
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().unwrap()), &mut line).unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
        assert_eq!(ready["event"], "ready", "{ready}");
        (Server { child, url: ready["url"].as_str().unwrap().to_string() }, ServerLog { lines })
    }

    /// A DAV client of the server that signs in as `user` with `password`. The password goes into no message.
    pub fn client_with(&self, user: &str, password: &str) -> DavClient {
        DavClient { base: self.server.url.clone(), user: Some(user.to_string()), password: password.to_string() }
    }

    /// A copy of the example that `edit` changed, and its data directory after the seed, with the log of the seed.
    fn seeded_copy(edit: impl FnOnce(&Path)) -> (tempfile::TempDir, tempfile::TempDir, String) {
        let app = example_copy();
        edit(app.path());
        let data = ferrobase_testlog::private_tempdir();
        let mut seed = ferrobase(&[
            "seed",
            "--data",
            data.path().to_str().unwrap(),
            "--app",
            app.path().to_str().unwrap(),
            "--env",
            SEED_ENV,
            "--json",
            // As the server of the harness (`serve_command`): no hook limit of the seed comes by the clock, so that a
            // loaded machine does not fail the seed (g105 Task 9).
            "--test-held-limits",
        ]);
        seed.env("FERROBASE_HTTP_PUBLIC_URL", PUBLIC_URL).env("RUST_LOG", "info");
        let output = exit_output(&mut seed);
        let seed_log = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "the seed of the example copy failed: {seed_log}");
        (app, data, seed_log)
    }

    /// A DAV client of the server that signs in as `user` (an email of the seed) with [`SEED_PASSWORD`].
    pub fn client(&self, user: &str) -> DavClient {
        DavClient { base: self.server.url.clone(), user: Some(user.to_string()), password: SEED_PASSWORD.to_string() }
    }

    /// The `writeResult` of a sync write of `ops` by the user `user_id` (the web app's path of a write).
    pub fn sync_write(&self, user_id: &str, ops: Value) -> Value {
        let token = access_token(self.data.path(), user_id);
        let port = self.server.port();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            let (mut client, ready) = Client::connect_with_token(port, &token).await;
            assert_eq!(ready["t"], "ready", "the sync socket of {user_id} did not get ready: {ready}");
            tokio::time::timeout(HANG_GUARD, client.write("write", ops)).await.expect("no writeResult of the write")
        })
    }

    /// The `callResult` of a call of the server function `name` with `args` by the user `user_id`.
    pub fn sync_call(&self, user_id: &str, name: &str, args: Value) -> Value {
        let token = access_token(self.data.path(), user_id);
        let port = self.server.port();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            let (mut client, ready) = Client::connect_with_token(port, &token).await;
            assert_eq!(ready["t"], "ready", "the sync socket of {user_id} did not get ready: {ready}");
            client.send(serde_json::json!({ "t": "call", "id": "call", "name": name, "args": args })).await;
            tokio::time::timeout(HANG_GUARD, async {
                loop {
                    let message = client.next().await;
                    if message["t"] == "callResult" && message["id"] == "call" {
                        return message;
                    }
                }
            })
            .await
            .expect("no callResult of the call")
        })
    }

    /// The rows of `collection` (by id) that a sync read of the user `user_id` holds when `done` first holds for them: the
    /// snapshot, then each `change` frame. A wait for work that the server does after a commit (a job): it ends on the
    /// frame that makes `done` true. A state that never comes fails at the hang guard, with the rows of that moment.
    pub fn sync_rows_until(
        &self,
        user_id: &str,
        collection: &str,
        done: impl Fn(&BTreeMap<String, Value>) -> bool,
    ) -> BTreeMap<String, Value> {
        let token = access_token(self.data.path(), user_id);
        let port = self.server.port();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            let (mut client, ready) = Client::connect_with_token(port, &token).await;
            assert_eq!(ready["t"], "ready", "the sync socket of {user_id} did not get ready: {ready}");
            client.send(serde_json::json!({ "t": "sub", "id": "rows", "collection": collection, "where": null })).await;
            let mut rows = BTreeMap::new();
            let mut loaded = false;
            let id_of = |row: &Value| row["id"].as_str().unwrap_or_default().to_string();
            let waited = tokio::time::timeout(HANG_GUARD, async {
                loop {
                    if loaded && done(&rows) {
                        return;
                    }
                    let frame = client.next().await;
                    if frame["sub"] != "rows" {
                        assert!(!(frame["t"] == "error" && frame["id"] == "rows"), "the sub of {collection} was refused: {frame}");
                        continue;
                    }
                    match frame["t"].as_str() {
                        Some("snapshot") => {
                            let list = frame["rows"].as_array().cloned().unwrap_or_default();
                            rows = list.iter().map(|row| (id_of(row), row.clone())).collect();
                            loaded = true;
                        }
                        Some("change") if frame["event"] == "delete" => {
                            rows.remove(frame["id"].as_str().unwrap_or_default());
                        }
                        Some("change") => {
                            rows.insert(id_of(&frame["row"]), frame["row"].clone());
                        }
                        _ => {}
                    }
                }
            })
            .await;
            assert!(waited.is_ok(), "the rows of {collection} never reached the state; they are: {rows:?}");
            rows
        })
    }

    /// The rows of `collection` that a sync read of the user `user_id` gives (a `sub` with no filter), each a JSON
    /// object.
    pub fn sync_rows(&self, user_id: &str, collection: &str) -> Vec<Value> {
        let token = access_token(self.data.path(), user_id);
        let port = self.server.port();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            let (mut client, ready) = Client::connect_with_token(port, &token).await;
            assert_eq!(ready["t"], "ready", "the sync socket of {user_id} did not get ready: {ready}");
            client.send(serde_json::json!({ "t": "sub", "id": "rows", "collection": collection, "where": null })).await;
            tokio::time::timeout(HANG_GUARD, async {
                loop {
                    let message = client.next().await;
                    if message["t"] == "snapshot" && message["sub"] == "rows" {
                        return message["rows"].as_array().cloned().unwrap_or_default();
                    }
                    assert!(!(message["t"] == "error" && message["id"] == "rows"), "the sub of {collection} was refused: {message}");
                }
            })
            .await
            .expect("no snapshot of the sub")
        })
    }
}

/// An access token of the user `user_id`, from `ferrobase auth token` through the control socket of the server.
fn access_token(data: &Path, user_id: &str) -> String {
    let answer = auth_json(data, &["token", "--user", user_id], "");
    assert_eq!(answer["ok"], true, "no token for the user {user_id}: the answer has ok {}", answer["ok"]);
    answer["result"]["accessToken"].as_str().unwrap().to_string()
}

/// A DAV client: Basic with the seed password, `ureq` with no redirect.
pub struct DavClient {
    base: String,
    user: Option<String>,
    password: String,
}

/// The answer of one DAV request.
pub struct DavAnswer {
    /// The HTTP status.
    pub status: u16,
    /// Each header of the answer as (name, value), in the order of the answer; a header with many values gives one
    /// item for each value.
    pub headers: Vec<(String, String)>,
    /// The bytes of the body.
    pub body: Vec<u8>,
}

impl DavClient {
    /// Sends `method` to `path` (from the root of the server) with `headers` and `body`. Each status is an answer; a
    /// failure of the transport fails the test, with no header in the message.
    pub fn send(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> DavAnswer {
        let agent = ureq::AgentBuilder::new().redirects(0).build();
        let url = format!("{}{path}", self.base);
        let mut request = agent.request(method, &url);
        for (name, value) in headers {
            request = request.set(name, value);
        }
        if let Some(user) = &self.user {
            let pair = format!("{user}:{}", self.password);
            request = request.set("Authorization", &format!("Basic {}", data_encoding::BASE64.encode(pair.as_bytes())));
        }
        let response = match request.send_bytes(body) {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(transport)) => panic!("{method} {path}: no answer (transport: {})", transport.kind()),
        };
        let status = response.status();
        let headers = response
            .headers_names()
            .into_iter()
            .flat_map(|name| response.all(&name).into_iter().map(|value| (name.clone(), value.to_string())).collect::<Vec<_>>())
            .collect();
        let mut body = Vec::new();
        response.into_reader().read_to_end(&mut body).unwrap_or_else(|error| panic!("{method} {path}: the body did not read: {error}"));
        DavAnswer { status, headers, body }
    }

    /// The same client with no `Authorization` header.
    pub fn anonymous(&self) -> DavClient {
        DavClient { base: self.base.clone(), user: None, password: String::new() }
    }
}

impl DavAnswer {
    /// The first value of the header `name` (any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// The body as text (an XML answer).
    pub fn xml(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// The log lines of a server of [`DavApp::start_logged`], each a JSON value (a line that is not JSON is a string).
pub struct ServerLog {
    lines: std::sync::mpsc::Receiver<Value>,
}

impl ServerLog {
    /// The first line from now on whose `fields.event` is one of `events`. A line that never comes fails at the hang
    /// guard; a log that ends before it fails at once.
    pub fn first_of(&self, events: &[&str]) -> Value {
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) if events.iter().any(|event| line["fields"]["event"] == *event) => return line,
                Ok(_) => {}
                Err(error) => panic!("no line of {events:?} in the log: {error}"),
            }
        }
    }

    /// Each line from now on, up to and with the first one whose `fields.event` is `event`: for work that the server does
    /// after it answered, which a stop can end. A line that never comes fails at the hang guard.
    pub fn until(&self, event: &str) -> Vec<Value> {
        let mut all = Vec::new();
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) => {
                    let found = line["fields"]["event"] == event;
                    all.push(line);
                    if found {
                        return all;
                    }
                }
                Err(error) => panic!("no line of {event:?} in the log: {error}\n{all:?}"),
            }
        }
    }

    /// The line at the end of the next name task of a listing (`dav_listed_names_done`, with `written` or `code`), or of
    /// a listing whose names were dropped (`dav_listed_names_dropped`). A server of [`DavApp::start_names_logged`] writes
    /// it; a test waits here after a listing, so the next step does not race the write.
    pub fn names_done(&self) -> Value {
        self.first_of(&["dav_listed_names_done", "dav_listed_names_dropped"])
    }

    /// Stops `app` in order and gives each line of its log. A log that does not end fails at the hang guard.
    pub fn stop(self, app: DavApp) -> Vec<Value> {
        drop(app);
        let mut all = Vec::new();
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) => all.push(line),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return all,
                Err(error) => panic!("the log did not end in {HANG_GUARD:?}: {error}"),
            }
        }
    }
}
