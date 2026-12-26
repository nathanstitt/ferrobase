//! The push handle of a Rust package on a real binary (plan mail-1b, Task 5): the route `POST /api/fbtest/push` of the test
//! package `fbtest` calls `cx.push()` on `ferrobase-test serve` with the capture transport. A send of the package reaches the
//! capture file with its title and collapse key, and it is in the same window of `push.sendsPerMinute` as a send of server
//! code (a route of the app).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. No failure message holds a title, body or data value.
use crate::common;

use std::path::Path;

use common::{PUBLIC_URL, Server, example_copy, exit_output, ferrobase_test, start_command, token_for};
use ferrobase_sync::test_support::{Client, test_id};
use serde_json::{Value, json};

const TITLE: &str = "Package title";
const COLLAPSE: &str = "package-collapse";

/// The example app with `fbtest` installed and one more route, `POST /api/notes/push`, that sends a push to the caller.
fn app() -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("package.json")).expect("JSON");
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).expect("package.json");
    let server = app.path().join("packages/notes/server");
    std::fs::write(
        server.join("push-route.ts"),
        "import { push, routes } from 'ferrobase:server'\n\
         routes.post('/push', async (_request, ctx) => {\n\
             try {\n\
                 return Response.json(await push.send({ users: [ctx.user.id], title: 'Hi' }))\n\
             } catch (error) {\n\
                 return Response.json({ error: { code: error.code } }, { status: 429 })\n\
             }\n\
         })\n",
    )
    .expect("the route");
    let mut routes = std::fs::read_to_string(server.join("routes.ts")).expect("routes.ts");
    routes.push_str("\nimport './push-route'\n");
    std::fs::write(server.join("routes.ts"), routes).expect("routes.ts");
    app
}

/// The command `ferrobase-test serve` of `app` with `fbtest` active and the `--set` pairs `set`.
fn serve(app: &Path, data: &Path, set: &[&str]) -> std::process::Command {
    let mut command = serve_without_port(app, data, set);
    command.args(["--port", "0"]);
    command
}

/// [`serve`] with no `--port` flag.
fn serve_without_port(app: &Path, data: &Path, set: &[&str]) -> std::process::Command {
    serve_at(app, data, PUBLIC_URL, set)
}

/// [`serve_without_port`] with the public URL `url`.
fn serve_at(app: &Path, data: &Path, url: &str, set: &[&str]) -> std::process::Command {
    let (app, data) = (app.to_str().expect("a path"), data.to_str().expect("a path"));
    let mut command = ferrobase_test(&["serve", "--app", app, "--data", data, "--public-url", url]);
    for pair in set {
        command.args(["--set", pair]);
    }
    command.env("FERROBASE_PKG_FBTEST_TOKEN", "t1");
    command
}

/// `ferrobase-test serve` of `app` with `push.sendsPerMinute` of `budget`.
fn start(app: &Path, data: &Path, budget: u32) -> Server {
    start_command(&mut serve(app, data, &[&format!("push.sendsPerMinute={budget}")]))
}

/// The status and the JSON body of `POST <path>` with `body` and the optional bearer `token`.
fn post(server: &Server, path: &str, token: Option<&str>, body: &Value) -> (u16, Value) {
    let mut request = ureq::post(&format!("{}{path}", server.url)).set("Content-Type", "application/json");
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let response = match request.send_string(&body.to_string()) {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("the request did not reach the server: {error}"),
    };
    let status = response.status();
    let text = response.into_string().expect("the body");
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// A user with one iOS device, made through the device route: the user id and its token.
fn user_with_device(server: &Server, data: &Path, name: &str) -> (String, String) {
    let token = token_for(data, name);
    let device = json!({ "platform": "ios", "token": "ab".repeat(32), "bundle": "org.example.app", "environment": "production" });
    let (status, made) = post(server, "/api/push/devices", Some(&token), &device);
    assert_eq!(status, 200, "the device route answered {status}, {}", made["error"]["code"]);
    (test_id(name), token)
}

/// The lines of the capture file.
fn captured(data: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(data.join("captured-push.jsonl")).unwrap_or_default();
    text.lines().map(|line| serde_json::from_str(line).expect("a JSON line")).collect()
}

fn package_send(server: &Server, user: &str) -> (u16, Value) {
    post(server, "/api/fbtest/push", None, &json!({ "users": [user], "title": TITLE, "collapse_key": COLLAPSE }))
}

/// P1: a send of the package reaches the capture file: one message with the title and the collapse key, `sent == 1`.
#[test]
fn a_package_push_reaches_the_capture() {
    let (app, data) = (app(), ferrobase_testlog::private_tempdir());
    let server = start(app.path(), data.path(), 600);
    let (user, _token) = user_with_device(&server, data.path(), "push-p1");

    let (status, answer) = package_send(&server, &user);
    assert_eq!((status, &answer), (200, &json!({ "sent": 1, "failed": 0, "disabled": 0 })), "the code is {}", answer["error"]["code"]);

    let lines = captured(data.path());
    assert_eq!(lines.len(), 1, "one captured message");
    assert!(lines[0]["payload"].to_string().contains(TITLE), "the capture has the title");
    assert!(lines[0]["payload"]["headers"]["apns-collapse-id"] == json!(COLLAPSE), "the capture has the collapse key");
}

/// P2: with `push.sendsPerMinute = 2`, one send of server code and one of the package pass; the third, from either side,
/// is `rate_limited`: the package and server code use one window.
#[test]
fn the_package_shares_the_budget() {
    let (app, data) = (app(), ferrobase_testlog::private_tempdir());
    let server = start(app.path(), data.path(), 2);
    let (user, token) = user_with_device(&server, data.path(), "push-p2");
    // The budget counts devices and the user has one, so each of the first two sends fits: the twin of the refusal.
    let (status, answer) = post(&server, "/api/notes/push", Some(&token), &json!({}));
    // Server code also gets one entry for each device; the package gets the counts only.
    let counts = (&answer["sent"], &answer["failed"], &answer["disabled"]);
    assert_eq!((status, counts), (200, (&json!(1), &json!(0), &json!(0))), "server code passes");
    assert_eq!(answer["devices"].as_array().map(Vec::len), Some(1));
    let (status, answer) = package_send(&server, &user);
    assert_eq!((status, &answer), (200, &json!({ "sent": 1, "failed": 0, "disabled": 0 })), "the package passes");

    let (status, answer) = package_send(&server, &user);
    assert_eq!((status, answer["error"]["code"].as_str()), (429, Some("rate_limited")), "the third send of the package");
    let (status, answer) = post(&server, "/api/notes/push", Some(&token), &json!({}));
    assert_eq!((status, answer["error"]["code"].as_str()), (429, Some("rate_limited")), "the third send of server code");
    assert_eq!(captured(data.path()).len(), 2, "the refused sends reach no device");
}

/// P4: `ferrobase-test serve` reads `--set` as `serve` does, also for the keys that are not auth keys: with
/// `push.sendsPerMinute = 1` the second package send is `rate_limited`; the twin: the first one passes.
#[test]
fn the_test_server_applies_a_push_set() {
    let (app, data) = (app(), ferrobase_testlog::private_tempdir());
    let server = start(app.path(), data.path(), 1);
    let (user, _token) = user_with_device(&server, data.path(), "push-p4");
    let (status, answer) = package_send(&server, &user);
    assert_eq!((status, &answer), (200, &json!({ "sent": 1, "failed": 0, "disabled": 0 })), "the first send passes");
    let (status, answer) = package_send(&server, &user);
    assert_eq!((status, answer["error"]["code"].as_str()), (429, Some("rate_limited")), "the second send");
}

/// P5: the twin of P4 for another group of keys (`sync.*`): with `sync.maxConnectionsPerUser = 1` the second socket of
/// one user is `too_many_connections`; the first one is ready.
#[tokio::test]
async fn the_test_server_applies_a_sync_set() {
    let (app, data) = (app(), ferrobase_testlog::private_tempdir());
    let server = start_command(&mut serve(app.path(), data.path(), &["sync.maxConnectionsPerUser=1"]));
    let port = server.port();
    let token = token_for(data.path(), "push-p5");
    let (_first, ready) = Client::hello_with_token(port, &token).await;
    assert_eq!(ready["t"], "ready", "the first socket is ready");
    let (_second, refused) = Client::hello_with_token(port, &token).await;
    assert_eq!(refused["code"], "too_many_connections", "the second socket of the user");
}

/// P6: a misspelled key in `--set` refuses the start, as for `serve`, and the message names the key. The twin: the
/// right key starts (P4).
#[test]
fn the_test_server_refuses_a_misspelled_set_key() {
    let (app, data) = (app(), ferrobase_testlog::private_tempdir());
    let output = exit_output(&mut serve(app.path(), data.path(), &["push.sendsPerMinut=1"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the start stops");
    assert!(stderr.contains("push.sendsPerMinut"), "the message names the key: {stderr}");
}

/// The names in the data directory `data`, in order.
fn entries(data: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(data)
        .expect("the data directory")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Final wave of mail-1b, item R28: the misspelled key of a group that is not auth is refused by the check of
/// `serve_settings::read`, before the start takes the lock of the data directory. The start of auth refuses it too, but
/// only after the lock: so the data directory stays empty only when the shared check refused it. The twin: a start
/// with the right key takes the lock.
#[test]
fn the_shared_check_refuses_a_misspelled_key_before_the_start() {
    let (app, data) = (app(), ferrobase_testlog::private_tempdir());
    let output = exit_output(&mut serve(app.path(), data.path(), &["push.sendsPerMinut=1"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the start stops");
    assert!(stderr.contains("push.sendsPerMinut"), "the message names the key: {stderr}");
    assert_eq!(entries(data.path()), Vec::<String>::new(), "the check refused before the start: {stderr}");
    let twin = ferrobase_testlog::private_tempdir();
    let server = start_command(&mut serve(app.path(), twin.path(), &["push.sendsPerMinute=1"]));
    assert!(entries(twin.path()).contains(&"lock".to_string()), "the twin takes the lock");
    drop(server);
}

/// Final wave of mail-1b, item R28: `ferrobase-test serve` reads `http.port` as `serve` does. With no `--port` flag, a
/// `--set http.port` value out of range refuses the start (the value is read, not dropped); the twin: a value in range
/// starts. A `--port` flag and a `--set http.port` together are refused as in `serve`.
#[test]
fn the_test_server_reads_http_port() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let output = exit_output(&mut serve_without_port(app.path(), data.path(), &["http.port=70000"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && stderr.contains("http.port"), "a value out of range is refused: {stderr}");
    let twin = ferrobase_testlog::private_tempdir();
    let server = start_command(&mut serve_without_port(app.path(), twin.path(), &["http.port=0"]));
    assert_ne!(server.port(), 0, "the twin starts on a free port");
    drop(server);
    let doubled = ferrobase_testlog::private_tempdir();
    let output = exit_output(&mut serve(app.path(), doubled.path(), &["http.port=0"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the start stops");
    assert!(stderr.contains("--port and --set http.port"), "the doubled value is refused: {stderr}");
}

/// Mail-1b ruling R38: the check of the TLS ports of `ferrobase-test serve` sees the port that it binds. With no
/// `--port` and no value of `http.port` the port is 0, so `tls.port = 8080` starts. The twin: with `--set http.port=8080`
/// the same `tls.port` is refused for `http.port`, before any bind.
#[test]
fn the_test_server_checks_the_tls_port_with_its_own_port() {
    // The mode `acme` needs an https public URL. `ferrobase-test` starts no TLS service, so nothing binds port 8080.
    const HTTPS_URL: &str = "https://a.example";
    let app = app();
    let tls = ["tls.mode=acme", "tls.port=8080"];
    let data = ferrobase_testlog::private_tempdir();
    let server = start_command(&mut serve_at(app.path(), data.path(), HTTPS_URL, &tls));
    assert_ne!(server.port(), 0, "the server starts on a free port");
    drop(server);
    let twin = ferrobase_testlog::private_tempdir();
    let output = exit_output(&mut serve_at(app.path(), twin.path(), HTTPS_URL, &["tls.mode=acme", "tls.port=8080", "http.port=8080"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the twin stops");
    assert!(stderr.contains("tls.port") && stderr.contains("http.port"), "the twin is refused for http.port: {stderr}");
}

/// The source maps in the build directory of `data`.
fn map_files(data: &Path) -> Vec<String> {
    let mut maps: Vec<String> = std::fs::read_dir(data.join("build/assets"))
        .expect("the assets of the build")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".map"))
        .collect();
    maps.sort();
    maps
}

/// Final wave of mail-1b, item R28: `ferrobase-test serve` reads `http.sourceMaps` as `serve` does: with the key true,
/// the build has source maps. The twin: with no key, it has none.
#[test]
fn the_test_server_reads_http_source_maps() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_command(&mut serve(app.path(), data.path(), &["http.sourceMaps=true"]));
    assert!(!map_files(data.path()).is_empty(), "with http.sourceMaps the build has maps");
    drop(server);
    let twin = ferrobase_testlog::private_tempdir();
    let server = start_command(&mut serve(app.path(), twin.path(), &[]));
    assert_eq!(map_files(twin.path()), Vec::<String>::new(), "the twin: no maps");
    drop(server);
}
