//! The shared top-level paths that a Rust package claims (plan dav-1c, Task 3; spec 8.5 and 10.3): the package `fbtest`
//! claims each label of `fbtest.labels` that starts with `/`, with the predicate of spec 10.3 (a method that is not `GET`
//! or `HEAD`, or Basic credentials). The servers are `ferrobase serve` with JSON logs.
//!
//! The transport rule on a claimed path from a peer that is not loopback is tested on the dispatch itself
//! (`rust_runtime::tests::the_transport_rule_holds_on_a_claimed_path`): `serve` with TLS off listens on loopback only
//! (`tests/serve_plain_http.rs`), so no peer of this file can be one that the rule refuses.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. A test waits on the ready
//! line, on a log event, and on the exit of the process. `HANG_GUARD` is a failure path only.
#![cfg(unix)]
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::Receiver;

use common::{PUBLIC_URL, Server, example_copy, ferrobase};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const TOKEN_ENV: (&str, &str) = ("FERROBASE_PKG_FBTEST_TOKEN", "t1");

/// Basic credentials (`u:p`): the predicate of `fbtest` admits a `GET` with them.
const BASIC: &str = "Basic dTpw";

/// The app of the example, with `ferrobase.packages` of its `package.json` set to `["fbtest"]`.
fn fbtest_app() -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => json!({}),
    };
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

/// The server code of a JS package that gives each of `labels` to `fbtest.labels`, and an entry of `fbtest.echo` that
/// answers `<name>:<text>`.
fn server_code(name: &str, labels: &[&str]) -> String {
    let mut code = format!(
        "import {{ registries }} from 'ferrobase:server'\nregistries.provide('fbtest.echo', (input: {{ text: string }}) => ({{ text: '{name}:' + input.text }}))\n"
    );
    for label in labels {
        code.push_str(&format!("registries.provide('fbtest.labels', '{label}')\n"));
    }
    code
}

/// Adds the JS package `name` with the peer `fbtest` to `app` (fact R10: one label for each call of `provide`).
fn js_package(app: &Path, name: &str, labels: &[&str]) {
    let dir = app.join("packages").join(name);
    std::fs::create_dir_all(dir.join("server")).unwrap();
    std::fs::write(
        dir.join("manifest.ts"),
        format!(
            "export default {{ name: '{name}', version: '1.0.0', description: 'Test package {name}', peerVersions: {{ ferrobase: '*', fbtest: '*' }}, server: 'server/index.ts' }}\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("server/index.ts"), server_code(name, labels)).unwrap();
}

/// The app with `fbtest` and `crm`, whose labels are `/fbalias`, `/api` and `plain`.
fn crm_app() -> tempfile::TempDir {
    let app = fbtest_app();
    js_package(app.path(), "crm", &["/fbalias", "/api", "plain"]);
    app
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// A server of `ferrobase serve` and the receiver of each line of its stderr, as JSON.
struct Logged {
    server: Server,
    lines: Receiver<Value>,
}

impl Logged {
    /// The next event whose field `event` is `name`, and each line before it. `HANG_GUARD` is a failure path only.
    fn next_event(&self, name: &str) -> (Value, Vec<Value>) {
        let mut before = Vec::new();
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) if line["fields"]["event"] == name => return (line, before),
                Ok(line) => before.push(line),
                Err(error) => panic!("no event {name} on stderr in {HANG_GUARD:?}: {error}"),
            }
        }
    }

    /// Stops the server in order and gives each line of its log after the lines that `next_event` read.
    fn stop(self) -> Vec<Value> {
        let Logged { server, lines } = self;
        drop(server);
        let mut rest = Vec::new();
        loop {
            match lines.recv_timeout(HANG_GUARD) {
                Ok(line) => rest.push(line),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return rest,
                Err(error) => panic!("the log did not end in {HANG_GUARD:?}: {error}"),
            }
        }
    }
}

/// Starts the server and waits for its ready line.
fn start(app: &Path, data: &Path, env: &[(&str, &str)]) -> Logged {
    // `ferrobase` (not `ferrobase-test`): it has `--log-format`, and the feature `test-support` of these tests gives it `fbtest`.
    let mut command = ferrobase(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
        "--log-format",
        "json",
    ]);
    command.env("RUST_LOG", "ferrobase=info");
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let (sent, lines) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        for line in stderr.lines() {
            let Ok(line) = line else { break };
            if let Ok(value) = serde_json::from_str::<Value>(&line)
                && sent.send(value).is_err()
            {
                break;
            }
        }
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    Logged { server: Server { child, url: ready["url"].as_str().unwrap().to_string() }, lines }
}

/// One request: `method` of `path`, with `authorization` when given and `Accept: text/html`. The answer: status and body.
fn send(server: &Server, method: &str, path: &str, authorization: Option<&str>) -> (u16, String) {
    let mut request = ureq::request(method, &format!("{}{path}", server.url)).set("accept", "text/html");
    if let Some(value) = authorization {
        request = request.set("authorization", value);
    }
    match request.call() {
        Ok(response) => (response.status(), response.into_string().unwrap()),
        Err(ureq::Error::Status(code, response)) => (code, response.into_string().unwrap()),
        Err(error) => panic!("{method} {path}: {error}"),
    }
}

/// The status and the JSON body; a body that is not JSON comes as a JSON text, so that the assertion shows it.
fn json_of(answer: (u16, String)) -> (u16, Value) {
    let (status, body) = answer;
    (status, serde_json::from_str(&body).unwrap_or(Value::String(body)))
}

/// The answer of the package's fallback for `path` and `method`.
fn claimed(path: &str, method: &str) -> (u16, Value) {
    (200, json!({ "claimed": path, "method": method }))
}

/// The `path_claim_refused` lines of `lines` for `path`, as (package, reason).
fn refused_lines<'a>(lines: &'a [Value], path: &str) -> Vec<(&'a str, &'a str)> {
    lines
        .iter()
        .filter(|line| line["fields"]["event"] == "path_claim_refused" && line["fields"]["path"] == path)
        .map(|line| (line["fields"]["package"].as_str().unwrap_or_default(), line["fields"]["reason"].as_str().unwrap_or_default()))
        .collect()
}

fn sighup(server: &Server) {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(server.child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGHUP).unwrap();
}

/// Q1 (B1): the static site answers a method that is not `GET` or `HEAD` with 405 and no panic, and the server serves
/// after it. The app has `fbtest` and no label: no claim.
#[test]
fn the_web_shell_answers_each_method() {
    let app = fbtest_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    for method in ["PROPFIND", "REPORT", "PUT", "DELETE"] {
        let (status, body) = send(&logged.server, method, "/", None);
        assert_eq!(status, 405, "{method}: {body}");
        assert!(!body.contains("claimed"), "{method}: {body}");
    }
    let (status, page) = send(&logged.server, "GET", "/", None);
    assert_eq!(status, 200, "the server serves after the other methods: {page}");
    let lines = logged.stop();
    assert!(!lines.iter().any(|line| line.to_string().contains("panicked")), "{lines:?}");
}

/// C1: a request that the claim admits goes to the package with its full path (a `PROPFIND` with no credentials, a `GET`
/// with Basic); a browser's `GET` with no credentials gets the page of the web build.
#[test]
fn a_claim_serves_the_package_and_a_browser_gets_the_page() {
    let app = crm_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    assert_eq!(json_of(send(&logged.server, "PROPFIND", "/fbalias/x", None)), claimed("/fbalias/x", "PROPFIND"));
    assert_eq!(json_of(send(&logged.server, "GET", "/fbalias/x", Some(BASIC))), claimed("/fbalias/x", "GET"));
    assert_eq!(json_of(send(&logged.server, "PROPFIND", "/fbalias", None)), claimed("/fbalias", "PROPFIND"));

    let index = send(&logged.server, "GET", "/", None);
    assert_eq!(index.0, 200, "{index:?}");
    assert!(index.1.to_ascii_lowercase().contains("<html"), "{index:?}");
    let browser = send(&logged.server, "GET", "/fbalias/", None);
    assert_eq!(browser, index, "a browser gets the index page of the web build");
    assert!(!browser.1.contains("claimed"), "{browser:?}");
    // A path that only starts with the letters of the claim is not claimed.
    let (status, body) = send(&logged.server, "PROPFIND", "/fbaliasx", None);
    assert_eq!(status, 405, "{body}");
    drop(logged.stop());
}

/// C2: a refused claim (`/api`, a core path) writes one `path_claim_refused` line for the generation, also after three
/// requests, and the core answers its path. The good claim of the same package serves.
#[test]
fn a_refused_claim_logs_once_and_serves_the_shell() {
    let app = crm_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    for _ in 0..3 {
        assert_eq!(json_of(send(&logged.server, "PROPFIND", "/fbalias/x", None)), claimed("/fbalias/x", "PROPFIND"));
    }
    let (status, body) = json_of(send(&logged.server, "PROPFIND", "/api/x", None));
    assert_eq!((status, &body["error"]["code"]), (404, &json!("not_found")), "the core's 404 JSON of /api: {body}");
    assert!(body.get("claimed").is_none(), "{body}");
    let lines = logged.stop();
    assert_eq!(refused_lines(&lines, "/api"), [("fbtest", "core_path")], "one line for the generation");
    assert!(refused_lines(&lines, "/fbalias").is_empty(), "the good claim is not refused");
    let line = lines.iter().find(|line| line["fields"]["event"] == "path_claim_refused").unwrap();
    assert_eq!(line["level"], "WARN", "{line}");
    assert!(refused_lines(&lines, "plain").is_empty(), "a label with no '/' is no claim");
}

/// C3: the twin of the refusal of `rust_runtime::tests::the_transport_rule_holds_on_a_claimed_path` on a real server:
/// a request with Basic credentials over plain HTTP from loopback reaches the package of a claimed path.
#[test]
fn the_transport_rule_holds_on_a_claimed_path() {
    let app = crm_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    assert_eq!(json_of(send(&logged.server, "PROPFIND", "/fbalias/x", Some(BASIC))), claimed("/fbalias/x", "PROPFIND"));
    drop(logged.stop());
}

/// C4: two JS packages give the label `/fbalias`: the second claim (in the order of the registry) is refused as
/// `claimed_path` in one line, and the first serves.
#[test]
fn two_equal_claims_keep_the_first() {
    let app = crm_app();
    js_package(app.path(), "crm2", &["/fbalias"]);
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    for _ in 0..2 {
        assert_eq!(json_of(send(&logged.server, "PROPFIND", "/fbalias/x", None)), claimed("/fbalias/x", "PROPFIND"));
    }
    let lines = logged.stop();
    assert_eq!(refused_lines(&lines, "/fbalias"), [("fbtest", "claimed_path")], "{lines:?}");
}

/// C5 (B2): a `SIGHUP` that changes only the server code (the label `/fbalias` becomes `/fbother`) changes the pool
/// generation, and the next request reads the new claims; the old path goes to the web shell. Each generation writes its
/// refused line once.
#[test]
fn a_reload_changes_the_claims() {
    let app = crm_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    for _ in 0..2 {
        assert_eq!(json_of(send(&logged.server, "PROPFIND", "/fbalias/x", None)), claimed("/fbalias/x", "PROPFIND"));
    }
    let (status, _) = send(&logged.server, "PROPFIND", "/fbother/x", None);
    assert_eq!(status, 405, "/fbother is not claimed before the reload");
    std::fs::write(app.path().join("packages/crm/server/index.ts"), server_code("crm", &["/fbother", "/api", "plain"])).unwrap();
    sighup(&logged.server);
    let (event, before) = logged.next_event("reloaded");
    assert_eq!(event["level"], "INFO", "{event}");
    assert_eq!(refused_lines(&before, "/api"), [("fbtest", "core_path")], "one line for the first generation");
    for _ in 0..2 {
        assert_eq!(json_of(send(&logged.server, "PROPFIND", "/fbother/x", None)), claimed("/fbother/x", "PROPFIND"));
        let (status, body) = send(&logged.server, "PROPFIND", "/fbalias/x", None);
        assert_eq!(status, 405, "the old path goes to the web shell: {body}");
    }
    let lines = logged.stop();
    // The line of the first generation came before the reload event: only the line of the new one is here.
    assert_eq!(refused_lines(&lines, "/api"), [("fbtest", "core_path")], "one line for the new generation");
}

/// C6: the claim of an inactive package (no `pkg.fbtest.token`) answers 503 `package_inactive`.
#[test]
fn an_inactive_package_claim_is_503() {
    let app = crm_app();
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[]);
    let (status, body) = json_of(send(&logged.server, "PROPFIND", "/fbalias/x", None));
    assert_eq!((status, &body["error"]["code"]), (503, &json!("package_inactive")), "{body}");
    let (status, _) = send(&logged.server, "GET", "/fbalias/x", None);
    assert_eq!(status, 200, "a browser still gets the page");
    drop(logged.stop());
}

/// C7: `echo-of` calls the entry of one package only. The twin: the plain echo calls both.
#[test]
fn echo_of_calls_one_package() {
    let app = crm_app();
    js_package(app.path(), "crm2", &[]);
    let data = private_dir();
    let logged = start(app.path(), data.path(), &[TOKEN_ENV]);
    assert_eq!(
        json_of(send(&logged.server, "GET", "/api/fbtest/echo-of?package=crm2&text=a", None)),
        (200, json!([{"package": "crm2", "answer": {"text": "crm2:a"}}]))
    );
    let (status, both) = json_of(send(&logged.server, "GET", "/api/fbtest/echo?text=a", None));
    assert_eq!(status, 200, "{both}");
    assert_eq!(both.as_array().map(Vec::len), Some(2), "{both}");
    drop(logged.stop());
}
