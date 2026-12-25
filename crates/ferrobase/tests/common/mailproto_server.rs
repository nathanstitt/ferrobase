//! The harness of the tests of the mail package `mailproto` in a server (plan mail-2, ruling 34): `ferrobase-test serve`
//! of a minimal app that names `mailproto`, with the settings of the package, the binds of its listeners and a file of
//! the test network (`FERROBASE_TEST_MAILPROTO_NET`). The users are made with `ferrobase auth create-user`; a session is
//! an access token of `ferrobase auth token`. Later plans add helpers here.
//!
//! Each wait is on a line, an answer or the exit of the process; `HANG_GUARD` is a failure, not a wait. Each bind uses
//! port 0.
#![allow(dead_code, reason = "each test file that uses the harness uses a part of it, and later tasks use more of it")]
use std::{
    io::{BufRead as _, BufReader, Read as _},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::Stdio,
    thread::JoinHandle,
};

use ferrobase_data::test_id;
use ferrobase_pkg_mailproto::test_support::SmtpClient;
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use serde_json::{Value, json};

use super::common::{EXAMPLE, PUBLIC_URL, Server, auth_json, ferrobase_test};

/// The roles of the server, and its manager roles (`auth.managerRoles`).
const ROLES: &str = "admin,member,guest";
const MANAGER_ROLES: &str = "admin";

/// The options of [`MailServer::start`].
#[derive(Debug, Clone)]
pub struct MailServerOptions {
    /// The app names `mailproto` in its `package.json`.
    pub name_mailproto: bool,
    /// The app has its own JS package `mail` with a screen below `/mail/` (`routes/inbox.tsx`, ruling 60).
    pub app_mail_package: bool,
    /// The two required keys (`hostname`, `outbound`) have a value: the package is active.
    pub active: bool,
    /// The values of `listeners.bind` (for example `mailproto.imaps=127.0.0.1:0/plain`).
    pub binds: Vec<String>,
    /// More env variables of the server (`FERROBASE_PKG_MAILPROTO_<KEY>`).
    pub env: Vec<(String, String)>,
    /// The JSON of the test network file (`{"dns": …, "connect": …}`); `None` sets no file.
    pub net: Option<Value>,
    /// The server code (`server/index.ts`) of the JS package `filterapp` of the app (plan mail-3, rulings T10-a and
    /// T12-a): its entries of the mailproto registries write rows into its collection `filterapp/calls` (the fields
    /// `kind` and `body`, which each signed-in user reads). `None`: the app has no such package.
    pub js_server: Option<String>,
    /// More start-time settings, each given as `--set <key>=<value>` (for example the `tls.*` keys). A value of
    /// `http.publicUrl` replaces the public URL of the server in place of a `--set`.
    pub set: Vec<(String, String)>,
}

impl Default for MailServerOptions {
    fn default() -> MailServerOptions {
        MailServerOptions {
            name_mailproto: true,
            app_mail_package: false,
            active: true,
            binds: Vec::new(),
            env: Vec::new(),
            net: None,
            js_server: None,
            set: Vec::new(),
        }
    }
}

/// The schema of the JS package `filterapp`: one collection `calls` that each signed-in user reads and no client writes.
const FILTERAPP_SCHEMA: &str = "import { and, collection, defineSchema, or, text } from '@ferrobase/client/schema'
export default defineSchema({
    calls: collection({
        fields: { kind: text({ required: true }), body: text({ required: true }) },
        rules: { read: () => and(), create: () => or(), update: () => or(), delete: () => or() },
    }),
})
";

/// The migration of the JS package `filterapp`.
const FILTERAPP_MIGRATION: &str = "-- ferrobase migration, format 1
-- up
CREATE TABLE \"filterapp_calls\" (
    \"id\" TEXT PRIMARY KEY NOT NULL,
    \"kind\" TEXT NOT NULL,
    \"body\" TEXT NOT NULL,
    \"_version\" INTEGER NOT NULL DEFAULT 1,
    \"_seq\" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX \"ix_filterapp_calls:_seq\" ON \"filterapp_calls\" (\"_seq\");
-- down
-- This step loses the data of: filterapp_calls
DROP TABLE \"filterapp_calls\";
";

/// A session of a user: its access token.
#[derive(Debug, Clone)]
pub struct Session {
    /// The access token.
    pub token: String,
}

impl Session {
    /// The value of the `Authorization` header.
    pub fn bearer(&self) -> String {
        format!("Bearer {}", self.token)
    }
}

/// One HTTP answer.
#[derive(Debug)]
pub struct Answer {
    /// The status.
    pub status: u16,
    /// The `Content-Type`.
    pub content_type: String,
    /// The `Content-Security-Policy` (empty when the answer has none).
    pub csp: String,
    /// The `X-Content-Type-Options` (empty when the answer has none).
    pub content_type_options: String,
    /// The body.
    pub body: String,
}

impl Answer {
    /// The body as JSON.
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|error| panic!("{error}: {}", self.body))
    }
}

/// A running server of the mail package.
pub struct MailServer {
    server: Option<Server>,
    ready: Value,
    log: Option<JoinHandle<String>>,
    _app: tempfile::TempDir,
    data: tempfile::TempDir,
}

/// The app of `options`: a `package.json` (with `mailproto` when the options name it), the dependencies of the example,
/// and the JS package `mail` when the options ask for it.
fn mail_app(options: &MailServerOptions) -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    let packages: Vec<&str> = if options.name_mailproto { vec!["mailproto"] } else { Vec::new() };
    std::fs::write(app.path().join("package.json"), json!({"ferrobase": {"packages": packages}}).to_string()).unwrap();
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    if options.app_mail_package {
        let dir = app.path().join("packages/mail");
        std::fs::create_dir_all(dir.join("routes")).unwrap();
        std::fs::write(
            dir.join("manifest.ts"),
            "export default { name: 'mail', version: '1.0.0', description: 'The mail screens of the app', peerVersions: { ferrobase: '*' } }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("routes/inbox.tsx"),
            "import { Text } from 'react-native'\n\nexport default function Inbox() {\n    return <Text>Inbox</Text>\n}\n",
        )
        .unwrap();
    }
    if let Some(code) = &options.js_server {
        let dir = app.path().join("packages/filterapp");
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::create_dir_all(dir.join("server")).unwrap();
        std::fs::write(
            dir.join("manifest.ts"),
            "export default { name: 'filterapp', version: '1.0.0', description: 'The mail filters of the test app', peerVersions: { ferrobase: '*', mailproto: '*' }, server: 'server/index.ts' }\n",
        )
        .unwrap();
        std::fs::write(dir.join("schema.ts"), FILTERAPP_SCHEMA).unwrap();
        std::fs::write(dir.join("migrations/0001_init.sql"), FILTERAPP_MIGRATION).unwrap();
        std::fs::write(dir.join("server/index.ts"), code).unwrap();
    }
    app
}

impl MailServer {
    /// Starts `ferrobase-test serve` of the app of `options` and waits for its ready line.
    pub fn start(options: MailServerOptions) -> MailServer {
        let app = mail_app(&options);
        let data = ferrobase_testlog::private_tempdir();
        let public_url = options.set.iter().find(|(key, _)| key == "http.publicUrl").map_or(PUBLIC_URL, |(_, value)| value.as_str());
        let mut command = ferrobase_test(&[
            "serve",
            "--app",
            app.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "--port",
            "0",
            "--public-url",
            public_url,
            "--set",
            &format!("auth.roles={ROLES}"),
            "--set",
            &format!("auth.managerRoles={MANAGER_ROLES}"),
        ]);
        for bind in &options.binds {
            command.args(["--set", &format!("listeners.bind={bind}")]);
        }
        for (key, value) in options.set.iter().filter(|(key, _)| key != "http.publicUrl") {
            command.args(["--set", &format!("{key}={value}")]);
        }
        command.env("RUST_LOG", "ferrobase=info");
        if options.active {
            command.env("FERROBASE_PKG_MAILPROTO_HOSTNAME", "mx.example.test").env("FERROBASE_PKG_MAILPROTO_OUTBOUND", "direct");
        }
        for (name, value) in &options.env {
            command.env(name, value);
        }
        if let Some(net) = &options.net {
            let file = app.path().join("testnet.json");
            std::fs::write(&file, net.to_string()).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            command.env("FERROBASE_TEST_MAILPROTO_NET", &file);
        }
        let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let log = ferrobase_log::spawn_thread(move || {
            let mut text = String::new();
            stderr.read_to_string(&mut text).unwrap();
            text
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let Ok(ready) = serde_json::from_str::<Value>(&line) else {
            drop(child.kill());
            panic!("no ready line: {line:?}\nstderr of the server:\n{}", log.join().unwrap());
        };
        assert_eq!(ready["event"], "ready", "{ready}");
        let url = ready["url"].as_str().unwrap().to_owned();
        MailServer { server: Some(Server { child, url }), ready, log: Some(log), _app: app, data }
    }

    /// The URL of the server.
    pub fn url(&self) -> &str {
        self.server.as_ref().map(|server| server.url.as_str()).unwrap()
    }

    /// The port of the bound listener `mailproto.<listener>`.
    pub fn port(&self, listener: &str) -> u16 {
        let port = self.ready["listeners"][format!("mailproto.{listener}")].as_u64();
        u16::try_from(port.unwrap_or_else(|| panic!("no listener {listener} in {}", self.ready))).unwrap()
    }

    /// Makes the user with the test id of `name`, the email `<name>@example.test` and `role`; gives its id.
    pub fn make_user(&self, name: &str, role: &str) -> String {
        let id = test_id(name);
        let email = format!("{name}@example.test");
        let created = auth_json(
            self.data.path(),
            &["create-user", "--id", &id, "--email", &email, "--role", role, "--password-stdin"],
            "a long password of a test user\n",
        );
        assert_eq!(created["ok"], true, "{created}");
        id
    }

    /// A new session of the user `user` (an id of [`MailServer::make_user`]).
    pub fn sign_in(&self, user: &str) -> Session {
        let answer = auth_json(self.data.path(), &["token", "--user", user], "");
        assert_eq!(answer["ok"], true, "{answer}");
        Session { token: answer["result"]["accessToken"].as_str().unwrap().to_string() }
    }

    /// A new API token of the user of `session` with `scopes` (`read`, `write`).
    pub fn api_token(&self, session: &Session, scopes: &[&str]) -> Session {
        let body = json!({"name": "a mail client", "scopes": scopes, "expiresInDays": 30});
        let answer = self.call(
            "POST",
            "/api/auth/tokens",
            &[("Authorization", &session.bearer()), ("Content-Type", "application/json")],
            &body.to_string(),
        );
        assert_eq!(answer.status, 200, "{}", answer.body);
        Session { token: answer.json()["token"].as_str().unwrap_or_else(|| panic!("no token: {}", answer.body)).to_string() }
    }

    /// Moves the clock of the server to `ms` (the test clock of `ferrobase-test`, which never moves back).
    pub fn set_clock(&self, ms: i64) {
        let now = self.advance(0);
        assert!(ms >= now, "the clock never moves back: {ms} < {now}");
        assert_eq!(self.advance(ms - now), ms);
    }

    /// `POST /api/auth/_test/clock` with `advance_ms`; gives the new time.
    fn advance(&self, advance_ms: i64) -> i64 {
        let body = json!({"advanceMs": advance_ms}).to_string();
        let answer = self.call("POST", "/api/auth/_test/clock", &[("Content-Type", "application/json")], &body);
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()["now"].as_i64().unwrap()
    }

    /// `method path` with `headers` and `body`.
    pub fn call(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Answer {
        let mut request = ureq::request(method, &format!("{}{path}", self.url()));
        for (name, value) in headers {
            request = request.set(name, value);
        }
        answer_of(request.send_string(body), &format!("{method} {path}"))
    }

    /// Delivers the fixture file `fixture` of `crates/ferrobase-pkg-mailproto/tests/fixtures/` to the personal mailbox of
    /// `user` (an id of [`MailServer::make_user`]) with the test route `POST /api/mailproto/_test/deliver/{user}` (an
    /// inbound copy; the route sends the id to the extraction job); gives the id of the message.
    pub fn deliver_fixture(&self, user: &str, fixture: &str) -> String {
        self.deliver_fixture_as(user, fixture, "accept")
    }

    /// [`MailServer::deliver_fixture`] with the verdict `verdict` (for example `virus`) on the copy.
    pub fn deliver_fixture_as(&self, user: &str, fixture: &str, verdict: &str) -> String {
        self.store_fixture(user, fixture, &format!("verdict={verdict}"))
    }

    /// Stores the fixture file `fixture` as a draft of `user` in the Drafts folder of the personal mailbox of `user` (the
    /// query `direction=draft` of the test route); gives the id of the message.
    pub fn draft_fixture(&self, user: &str, fixture: &str) -> String {
        self.store_fixture(user, fixture, "direction=draft")
    }

    /// `POST /api/mailproto/_test/deliver/{user}?{query}` with the bytes of the fixture file `fixture`; gives the id of
    /// the one copy.
    fn store_fixture(&self, user: &str, fixture: &str, query: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-pkg-mailproto/tests/fixtures").join(fixture);
        let raw = std::fs::read(&path).unwrap_or_else(|error| panic!("the fixture {}: {error}", path.display()));
        let url = format!("{}/api/mailproto/_test/deliver/{user}?{query}", self.url());
        let answer = answer_of(ureq::post(&url).timeout(HANG_GUARD).send_bytes(&raw), &url);
        assert_eq!(answer.status, 200, "{}", answer.body);
        let messages = answer.json()["messages"].as_array().cloned().unwrap_or_default();
        assert_eq!(messages.len(), 1, "one copy: {}", answer.body);
        messages[0].as_str().unwrap_or_else(|| panic!("an id: {}", answer.body)).to_string()
    }

    /// Waits until the extraction job wrote the text of at least `count` messages (the test route
    /// `GET /api/mailproto/_test/extracted/{count}`); gives the count that the job wrote.
    pub fn extracted(&self, count: u64) -> u64 {
        let url = format!("{}/api/mailproto/_test/extracted/{count}", self.url());
        let answer = answer_of(ureq::get(&url).timeout(HANG_GUARD).call(), &url);
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()["done"].as_u64().unwrap_or_else(|| panic!("a count: {}", answer.body))
    }

    /// The ids of the rows of `collection` that a sync subscription of `session` with the search `text` gives (`prefix`:
    /// the last word is a prefix), newest id first.
    pub fn search(&self, session: &Session, collection: &str, text: &str, prefix: bool) -> Vec<String> {
        let port = self.port_of_url();
        let search = json!({ "text": text, "prefix": prefix });
        let order = json!([{ "field": "id", "direction": "desc", "nulls": "last" }]);
        let answer = in_runtime(async move {
            let (mut client, ready) = Client::connect_with_token(port, &session.token).await;
            assert_eq!(ready["t"], "ready", "{ready}");
            client.sub_search("search", collection, Value::Null, search, order, 100).await
        });
        assert_eq!(answer["t"], "snapshot", "{answer}");
        let rows = answer["rows"].as_array().unwrap_or_else(|| panic!("rows: {answer}"));
        rows.iter().map(|row| row["id"].as_str().unwrap_or_else(|| panic!("an id: {row}")).to_string()).collect()
    }

    /// The rows of `collection` that a sync subscription of `session` with no filter gives.
    pub fn rows(&self, session: &Session, collection: &str) -> Vec<Value> {
        let port = self.port_of_url();
        let answer = in_runtime(async move {
            let (mut client, ready) = Client::connect_with_token(port, &session.token).await;
            assert_eq!(ready["t"], "ready", "{ready}");
            client.send(json!({ "t": "sub", "id": "rows", "collection": collection, "where": null })).await;
            client.answer_of("rows").await
        });
        assert_eq!(answer["t"], "snapshot", "{answer}");
        answer["rows"].as_array().cloned().unwrap_or_else(|| panic!("rows: {answer}"))
    }

    /// The `writeResult` of a sync write of `ops` by `session`.
    pub fn sync_write(&self, session: &Session, ops: Value) -> Value {
        let port = self.port_of_url();
        in_runtime(async move {
            let (mut client, ready) = Client::connect_with_token(port, &session.token).await;
            assert_eq!(ready["t"], "ready", "{ready}");
            client.write("write", ops).await
        })
    }

    /// Gives `user` the role `role` in `mailbox` with a `members` row (the id is the test id of `key`), written by the
    /// manager `manager` through sync.
    pub fn add_member(&self, manager: &Session, key: &str, mailbox: &str, user: &str, role: &str) {
        let row = json!({ "id": test_id(key), "mailbox": mailbox, "user": user, "role": role });
        let written = self.sync_write(manager, json!([{ "op": "insert", "collection": "mailproto/members", "row": row }]));
        assert!(written["error"].is_null(), "{written}");
    }

    /// The ready line of the server.
    pub fn ready(&self) -> &Value {
        &self.ready
    }

    /// The data directory of the server.
    pub fn data(&self) -> &Path {
        self.data.path()
    }

    /// The domain `example.test` with `inbound` and the coverage `everyone`, written by the manager `manager` through
    /// sync, then the reconcile route: each user who is not a guest gets a personal mailbox and the address
    /// `<name>@example.test`.
    pub fn add_inbound_domain(&self, manager: &Session) {
        let row =
            json!({ "id": test_id("dom-example"), "name": "example.test", "coverage": "everyone", "inbound": true, "outbound": true });
        let written = self.sync_write(manager, json!([{ "op": "insert", "collection": "mailproto/domains", "row": row }]));
        assert!(written["error"].is_null(), "{written}");
        let answer = self.call("POST", "/api/mailproto/reconcile", &[("Authorization", &manager.bearer())], "");
        assert_eq!(answer.status, 200, "{}", answer.body);
    }

    /// Sends `raw` to `rcpt` on the listener `smtp` in one plain session (the greeting, `EHLO`, one transaction, `QUIT`);
    /// gives the reply to the end of the data.
    pub fn send_mail(&self, rcpt: &str, raw: &str) -> (u16, String) {
        let address = std::net::SocketAddr::from(([127, 0, 0, 1], self.port("smtp")));
        let (rcpt, raw) = (rcpt.to_string(), raw.to_string());
        in_runtime(async move {
            let mut client = SmtpClient::connect(address).await;
            let (code, text) = client.reply().await;
            assert_eq!(code, 220, "the greeting: {text}");
            let reply = smtp_transaction(&mut client, &rcpt, &raw).await;
            client.send(b"QUIT\r\n").await;
            reply
        })
    }

    /// Waits (test route `GET /api/mailproto/_test/after-commit`) until the after-commit runner ended at least `done`
    /// rows and batched at least `batched` push rows, and the drains made at least `pushed` push calls; gives the counts.
    pub fn after_commit(&self, done: u64, batched: u64, pushed: u64) -> Value {
        let url = format!("{}/api/mailproto/_test/after-commit?done={done}&batched={batched}&pushed={pushed}", self.url());
        let answer = answer_of(ureq::get(&url).timeout(HANG_GUARD).call(), &url);
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()
    }

    /// Drains the push batch now (test route `POST /api/mailproto/_test/drain`); gives the push calls of the drain.
    pub fn drain(&self) -> u64 {
        let answer = self.call("POST", "/api/mailproto/_test/drain", &[], "");
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()["sent"].as_u64().unwrap_or_else(|| panic!("a count: {}", answer.body))
    }

    /// Gives the user of `session` one iOS device through the device route.
    pub fn add_device(&self, session: &Session) {
        let device = json!({ "platform": "ios", "token": "ab".repeat(32), "bundle": "org.example.app", "environment": "production" });
        let answer = self.call(
            "POST",
            "/api/push/devices",
            &[("Authorization", &session.bearer()), ("Content-Type", "application/json")],
            &device.to_string(),
        );
        assert_eq!(answer.status, 200, "{}", answer.body);
    }

    /// The lines of the push capture file (`<data>/captured-push.jsonl`); none when the file does not exist.
    pub fn captured_push(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.data.path().join("captured-push.jsonl")).unwrap_or_default();
        text.lines().map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}"))).collect()
    }

    /// The port of the HTTP server.
    fn port_of_url(&self) -> u16 {
        self.url().rsplit(':').next().and_then(|port| port.parse().ok()).unwrap_or_else(|| panic!("a port in {}", self.url()))
    }

    /// Stops the server in order, and gives its whole log.
    pub fn stop(mut self) -> String {
        drop(self.server.take());
        self.log.take().map_or_default(|log| log.join().unwrap())
    }
}

/// The [`Answer`] of a ureq result; an error status is an answer too. `what` names the request in a panic.
fn answer_of(result: Result<ureq::Response, ureq::Error>, what: &str) -> Answer {
    let response = match result {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{what}: {error}"),
    };
    let status = response.status();
    let header = |name: &str| response.header(name).unwrap_or("").to_string();
    let (content_type, csp, content_type_options) =
        (header("content-type"), header("content-security-policy"), header("x-content-type-options"));
    Answer { status, content_type, csp, content_type_options, body: response.into_string().unwrap() }
}

/// A server of inbound mail (plan mail-3, Task 13): the manager `mgr`, the member `ann`, and the domain `example.test`
/// with `inbound` (each of the two has a personal mailbox and the address `<name>@example.test`).
pub struct InboundScene {
    /// The server.
    pub server: MailServer,
    /// The id of `ann`.
    pub ann_id: String,
    /// A session of `ann`.
    pub ann: Session,
}

impl InboundScene {
    /// The scene on a server of `options` (which must hold a `net`: the DNS of the package then has no real network).
    pub fn start(options: MailServerOptions) -> InboundScene {
        assert!(options.net.is_some(), "an inbound server needs the test network");
        let server = MailServer::start(options);
        let manager = server.make_user("mgr", "admin");
        let ann_id = server.make_user("ann", "member");
        let manager = server.sign_in(&manager);
        server.add_inbound_domain(&manager);
        let ann = server.sign_in(&ann_id);
        InboundScene { server, ann_id, ann }
    }

    /// The rows of `collection` that `ann` reads.
    pub fn rows(&self, collection: &str) -> Vec<Value> {
        self.server.rows(&self.ann, collection)
    }

    /// The id of the folder `special` (for example `inbox`) of the mailbox `mailbox`, as `ann` reads it.
    pub fn folder(&self, mailbox: &str, special: &str) -> String {
        let folders = self.rows("mailproto/folders");
        let found = folders.iter().find(|folder| folder["mailbox"] == mailbox && folder["special"] == special);
        found
            .and_then(|folder| folder["id"].as_str())
            .unwrap_or_else(|| panic!("no folder {special} of {mailbox}: {folders:?}"))
            .to_string()
    }
}

/// The test network of an inbound server: an empty DNS table, so each lookup of the package has an answer of the table
/// (no record) and none reaches the network.
pub fn empty_net() -> Value {
    json!({ "dns": {} })
}

/// A message from `bob@b.test` to `to` with the id `<id@b.test>`, `subject` and the one body line `body`, with its CRLF
/// line ends; it has a `Date` and a `Message-ID`, so the built-in filter gives it no score.
pub fn message(id: &str, to: &str, subject: &str, body: &str) -> String {
    format!(
        "Message-ID: <{id}@b.test>\r\nDate: Wed, 23 Dec 2026 10:00:00 +0000\r\nFrom: Bob Sender <bob@b.test>\r\nTo: <{to}>\r\nSubject: {subject}\r\n\r\n{body}\r\n"
    )
}

/// One transaction on `client` after its greeting: `EHLO`, `MAIL FROM:<bob@b.test>`, `RCPT TO:<rcpt>`, `DATA` and `raw`
/// (with its CRLF line ends and no line that starts with a dot); each step before the end of the data must pass. Gives
/// the reply to the end of the data.
pub async fn smtp_transaction(client: &mut SmtpClient, rcpt: &str, raw: &str) -> (u16, String) {
    for (command, expected) in [
        ("EHLO client.b.test".to_string(), 250),
        ("MAIL FROM:<bob@b.test>".to_string(), 250),
        (format!("RCPT TO:<{rcpt}>"), 250),
        ("DATA".to_string(), 354),
    ] {
        client.send(format!("{command}\r\n").as_bytes()).await;
        let (code, text) = client.reply().await;
        assert_eq!(code, expected, "{command}: {text}");
    }
    client.send(format!("{raw}.\r\n").as_bytes()).await;
    client.reply().await
}

/// The output of `step` in a runtime of its own; `HANG_GUARD` is a failure.
fn in_runtime<T>(step: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move { tokio::time::timeout(HANG_GUARD, step).await.expect("the sync step ends within HANG_GUARD") })
}

impl Drop for MailServer {
    fn drop(&mut self) {
        drop(self.server.take());
        if let Some(log) = self.log.take() {
            drop(log.join());
        }
    }
}
