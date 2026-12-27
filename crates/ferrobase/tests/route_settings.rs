//! The flags of routes and of `fetch` (plan 3b, ruling 33, Task 16) on the real binary: each flag is in the `info` event
//! `server_code_settings` with its default and with its given value, a value above its largest value is refused with the
//! name of its flag, a bad range is refused, and the limits of the body and of `fetch` act on a running server. The
//! mapping of each flag to the pool, the routes and `fetch` is in `tests/settings.rs`.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. A test waits on the ready line, on a line of
//! stderr or on an answer; `HANG_GUARD` is a failure path only.
use crate::common;
use crate::dev_server;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Stdio};

use common::{PUBLIC_URL, Server, example_copy, exit_output, ferrobase, serve_command_public};
use dev_server::{dev_copy, start_dev};
use ferrobase::ServerCodeSettings;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

/// The server code of the fixture: a route that counts the bytes of its body, and a route that fetches the URL of its query.
const SERVER: &str = "import { routes } from 'ferrobase:server'\n\n\
    routes.post('/len', async (request) => Response.json({ n: (await request.arrayBuffer()).byteLength }), { public: true })\n\
    routes.get('/fetch', async (request) => {\n\
    \x20   const target = new URL(request.url).searchParams.get('u') ?? ''\n\
    \x20   try {\n\
    \x20       const answer = await fetch(target)\n\
    \x20       return Response.json({ status: answer.status, text: await answer.text() })\n\
    \x20   } catch (error) {\n\
    \x20       const cause = (error as { cause?: { code?: string } }).cause\n\
    \x20       return Response.json({ cause: cause?.code ?? String(error) })\n\
    \x20   }\n\
    }, { public: true })\n";

fn json_of(response: ureq::Response) -> Value {
    serde_json::from_str(&response.into_string().unwrap()).unwrap_or(Value::Null)
}

/// A copy of the example app with the server code of the fixture. Its `notes` asks for `fetch` of each host, because the
/// route calls it (ruling 10 of plan 4f); the egress rules of the server still decide which address it reaches.
fn app_with_routes() -> tempfile::TempDir {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server/index.ts"), SERVER).unwrap();
    let manifest = app.path().join("packages/notes/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    // The example has one `capabilities` already (its listener): a second key of the same name would replace it.
    let asked = text.replace("capabilities: { listen: ['hello'] },", "capabilities: { listen: ['hello'], fetch: ['*'] },");
    assert_ne!(text, asked, "the manifest of the example changed");
    std::fs::write(&manifest, asked).unwrap();
    app
}

/// `serve` of `app` on `data` with stderr piped and `more` arguments; the fields of the event `server_code_settings`.
fn serve(app: &Path, data: &Path, more: &[&str]) -> (Server, Value) {
    let (server, fields, _) = serve_with_log(app, data, more);
    (server, fields)
}

/// As `serve`, and the lines of stderr before the event.
fn serve_with_log(app: &Path, data: &Path, more: &[&str]) -> (Server, Value, Vec<String>) {
    let mut command = serve_command_public(app, data, PUBLIC_URL);
    command.args(["--log-format", "json"]).args(more).env("RUST_LOG", "ferrobase=info");
    let mut child: Child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready");
    let server = Server { child, url: ready["url"].as_str().unwrap().to_string() };
    let (fields, before) = settings_event(stderr);
    (server, fields, before)
}

/// The event `server_code_settings` on `stderr`; the thread that reads goes on to the end of the pipe, so that a full pipe
/// never holds the server.
fn settings_event(stderr: BufReader<std::process::ChildStderr>) -> (Value, Vec<String>) {
    let (sent, got) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let mut lines = stderr.lines();
        let mut before = Vec::new();
        while let Some(Ok(line)) = lines.next() {
            if line.contains("server_code_settings") {
                let _ = sent.send((line, before));
                lines.for_each(drop);
                return;
            }
            before.push(line);
        }
    });
    let (line, before) =
        got.recv_timeout(HANG_GUARD).unwrap_or_else(|_| panic!("no server_code_settings line on stderr in {HANG_GUARD:?}"));
    let event: Value = serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}: {line}"));
    (event["fields"].clone(), before)
}

/// The fields of the event of a start with the flags `more`.
fn started_with(more: &[&str]) -> Value {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (_server, fields) = serve(app.path(), data.path(), more);
    fields
}

/// The event of a start with `flag value` has `field` equal to `expected`.
fn given(flag: &str, value: &str, field: &str, expected: &Value) {
    let fields = started_with(&[flag, value]);
    assert_eq!(&fields[field], expected, "{flag} {value}: {fields}");
}

#[test]
fn the_event_has_the_defaults_of_the_route_and_fetch_settings() {
    let defaults = ServerCodeSettings::default();
    let fields = started_with(&[]);
    assert_eq!(fields["route_calls"], defaults.route_calls, "{fields}");
    assert_eq!(fields["route_wait_ms"], 5000, "{fields}");
    assert_eq!(fields["route_body_limit_mb"], 1, "{fields}");
    assert_eq!(fields["route_stream_limit_mb"], 1024, "{fields}");
    assert_eq!(fields["route_stream_limit_ms"], 600_000, "{fields}");
    assert_eq!(fields["route_stream_calls"], defaults.route_stream_calls, "{fields}");
    assert_eq!(fields["route_stream_grace_ms"], 30_000, "{fields}");
    assert_eq!(fields["route_stream_min_bytes_per_second"], 16_384, "{fields}");
    assert_eq!(fields["fetch_allow_cidr"], "", "{fields}");
    assert_eq!(fields["fetch_calls"], 8, "{fields}");
    assert_eq!(fields["fetch_connections"], 256, "{fields}");
}

#[test]
fn route_calls_is_in_the_event() {
    given("--route-calls", "7", "route_calls", &json!(7));
}

#[test]
fn route_wait_ms_is_in_the_event() {
    given("--route-wait-ms", "1234", "route_wait_ms", &json!(1234));
}

#[test]
fn route_body_limit_mb_is_in_the_event() {
    given("--route-body-limit-mb", "3", "route_body_limit_mb", &json!(3));
}

#[test]
fn route_stream_limit_mb_is_in_the_event() {
    given("--route-stream-limit-mb", "55", "route_stream_limit_mb", &json!(55));
}

#[test]
fn route_stream_limit_ms_is_in_the_event() {
    given("--route-stream-limit-ms", "4321", "route_stream_limit_ms", &json!(4321));
}

/// Task 11: the start names the stream cap in use, which is never above the route calls.
#[test]
fn route_stream_calls_is_in_the_event_at_most_the_route_calls() {
    given("--route-stream-calls", "5", "route_stream_calls", &json!(5));
    let fields = started_with(&["--route-stream-calls", "9", "--route-calls", "3"]);
    assert_eq!(fields["route_stream_calls"], 3, "{fields}");
}

#[test]
fn route_stream_grace_ms_is_in_the_event() {
    given("--route-stream-grace-ms", "4567", "route_stream_grace_ms", &json!(4567));
}

#[test]
fn route_stream_min_bytes_per_second_is_in_the_event() {
    given("--route-stream-min-bytes-per-second", "2048", "route_stream_min_bytes_per_second", &json!(2048));
}

#[test]
fn fetch_allow_cidr_is_in_the_event_for_each_time_it_is_given() {
    let fields = started_with(&["--fetch-allow-cidr", "10.0.0.0/8", "--fetch-allow-cidr", "fd00::/8"]);
    assert_eq!(fields["fetch_allow_cidr"], "10.0.0.0/8,fd00::/8", "{fields}");
}

#[test]
fn fetch_calls_is_in_the_event() {
    given("--fetch-calls", "3", "fetch_calls", &json!(3));
}

#[test]
fn fetch_connections_is_in_the_event() {
    given("--fetch-connections", "77", "fetch_connections", &json!(77));
}

/// The start of `command` that must stop: its error text.
fn refusal(command: &mut std::process::Command) -> String {
    let output = exit_output(command);
    assert!(!output.status.success(), "the start was not refused");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The command lines of `serve`, `dev` and `test-server` with the flag `flag value`.
fn lines_with(app: &str, data: &str, flag: &str, value: &str) -> Vec<Vec<String>> {
    let to_strings = |words: &[&str]| words.iter().map(|word| (*word).to_string()).collect::<Vec<_>>();
    let common = ["--app", app, "--port", "0", "--data", data, flag, value];
    let serve = to_strings(&[&["serve"], &common[..]].concat());
    let dev = to_strings(&[&["dev"], &common[..]].concat());
    let test_server = to_strings(&["test-server", "--app", app, flag, value]);
    vec![serve, dev, test_server]
}

/// A value above its largest value refuses the start of `serve`, `dev` and `test-server`, with the name of the flag.
#[test]
fn a_value_above_its_largest_value_is_refused_with_its_flag() {
    let largest: [(&str, u64); 10] = [
        ("--route-calls", ferrobase::MAX_ROUTE_CALLS as u64),
        ("--route-wait-ms", ferrobase::MAX_ROUTE_WAIT_MS),
        ("--route-body-limit-mb", ferrobase::MAX_ROUTE_BODY_LIMIT_MB as u64),
        ("--route-stream-limit-mb", ferrobase::MAX_ROUTE_STREAM_LIMIT_MB as u64),
        ("--route-stream-limit-ms", ferrobase::MAX_ROUTE_STREAM_LIMIT_MS),
        ("--route-stream-calls", ferrobase::MAX_ROUTE_CALLS as u64),
        ("--route-stream-grace-ms", ferrobase::MAX_ROUTE_STREAM_GRACE_MS),
        ("--route-stream-min-bytes-per-second", ferrobase::MAX_ROUTE_STREAM_MIN_RATE),
        ("--fetch-calls", ferrobase::MAX_FETCH_CALLS as u64),
        ("--fetch-connections", ferrobase::MAX_FETCH_CONNECTIONS as u64),
    ];
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (app, data) = (app.path().to_str().unwrap(), data.path().to_str().unwrap());
    for (flag, most) in largest {
        for line in lines_with(app, data, flag, &(most + 1).to_string()) {
            let words: Vec<&str> = line.iter().map(String::as_str).collect();
            let error = refusal(&mut ferrobase(&words));
            assert!(error.contains(flag), "{words:?}: {error}");
        }
    }
}

/// A range that is not a CIDR refuses the start of each of the three commands, with the flag and the bad text.
#[test]
fn a_bad_cidr_refuses_the_start_of_each_command() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (app, data) = (app.path().to_str().unwrap(), data.path().to_str().unwrap());
    for line in lines_with(app, data, "--fetch-allow-cidr", "10.0.0.0/33") {
        let words: Vec<&str> = line.iter().map(String::as_str).collect();
        let error = refusal(&mut ferrobase(&words));
        assert!(error.contains("--fetch-allow-cidr") && error.contains("10.0.0.0/33"), "{words:?}: {error}");
    }
}

/// A range of all addresses refuses the start of each of the three commands, with the flag.
#[test]
fn a_range_of_all_addresses_refuses_the_start_of_each_command() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (app, data) = (app.path().to_str().unwrap(), data.path().to_str().unwrap());
    for all in ["0.0.0.0/0", "::/0"] {
        for line in lines_with(app, data, "--fetch-allow-cidr", all) {
            let words: Vec<&str> = line.iter().map(String::as_str).collect();
            let error = refusal(&mut ferrobase(&words));
            assert!(error.contains("--fetch-allow-cidr") && error.contains(all), "{words:?}: {error}");
        }
    }
}

/// The lines of the log before the event of the settings that are warnings about a range of `fetch`.
fn range_warnings(before: &[String]) -> Vec<Value> {
    let events = before.iter().filter_map(|line| serde_json::from_str::<Value>(line).ok());
    events.filter(|event| event["fields"]["event"] == "fetch_allow_cidr_sensitive").collect()
}

/// The start warns for a range that reaches loopback or a metadata address, once for each kind, with the range; a private
/// range that reaches none gives no warning.
#[test]
fn the_start_warns_for_a_range_that_reaches_a_sensitive_address() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (_server, _, before) = serve_with_log(app.path(), data.path(), &["--fetch-allow-cidr", "127.0.0.0/8"]);
    let warnings = range_warnings(&before);
    assert_eq!(warnings.len(), 1, "{before:?}");
    assert_eq!(warnings[0]["level"], "WARN", "{}", warnings[0]);
    assert_eq!(warnings[0]["fields"]["range"], "127.0.0.0/8");
    assert_eq!(warnings[0]["fields"]["reaches"], "loopback");
    let data = ferrobase_testlog::private_tempdir();
    let (_quiet, _, before) = serve_with_log(app.path(), data.path(), &["--fetch-allow-cidr", "10.0.0.0/8"]);
    assert!(range_warnings(&before).is_empty(), "{before:?}");
}

fn post_bytes(url: &str, count: usize) -> (u16, Value) {
    let answer = ureq::post(&format!("{url}/api/notes/len")).send_bytes(&vec![b'x'; count]);
    let response = match answer {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{error}"),
    };
    (response.status(), json_of(response))
}

/// A body of 1.5 MiB is over the default limit of 1 MiB (413), and under `--route-body-limit-mb 2` (served).
#[test]
fn route_body_limit_mb_sets_the_limit_of_a_body_on_serve() {
    let app = app_with_routes();
    let count = 1536 * 1024;
    let data = ferrobase_testlog::private_tempdir();
    let (default, _) = serve(app.path(), data.path(), &[]);
    let (status, body) = post_bytes(&default.url, count);
    assert_eq!(status, 413, "{body}");
    assert_eq!(body["error"]["code"], "too_large", "{body}");
    drop(default);
    let data = ferrobase_testlog::private_tempdir();
    let (raised, _) = serve(app.path(), data.path(), &["--route-body-limit-mb", "2"]);
    assert_eq!(post_bytes(&raised.url, count), (200, json!({ "n": count })));
}

/// The same flag on `dev`.
#[test]
fn route_body_limit_mb_sets_the_limit_of_a_body_on_dev() {
    let (_dir, app, data) = dev_copy();
    std::fs::write(app.join("packages/notes/server/index.ts"), SERVER).unwrap();
    let count = 1536 * 1024;
    let default = start_dev(&app, &data, &[]);
    assert_eq!(post_bytes(&default.url, count).0, 413);
    drop(default);
    let raised = start_dev(&app, &data, &["--route-body-limit-mb", "2"]);
    assert_eq!(post_bytes(&raised.url, count), (200, json!({ "n": count })));
}

/// A listener that answers each request with `ok`; `connections` has one item for each connection that it took.
struct Site {
    port: u16,
    connections: std::sync::mpsc::Receiver<()>,
}

fn site() -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (taken, connections) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let _ = taken.send(());
            let mut head = [0_u8; 1024];
            let _ = stream.read(&mut head);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    Site { port, connections }
}

fn fetched(url: &str, site: &Site) -> Value {
    let target = format!("http://127.0.0.1:{}/", site.port);
    json_of(ureq::get(&format!("{url}/api/notes/fetch")).query("u", &target).call().unwrap())
}

/// Server code reaches a loopback address only when `--fetch-allow-cidr` opens its range.
#[test]
fn fetch_allow_cidr_opens_a_range_to_fetch() {
    let app = app_with_routes();
    let site = site();
    let data = ferrobase_testlog::private_tempdir();
    let (closed, _) = serve(app.path(), data.path(), &[]);
    assert_eq!(fetched(&closed.url, &site), json!({ "cause": "egress_refused" }));
    assert!(site.connections.try_recv().is_err(), "the refused fetch made a connection");
    drop(closed);
    let data = ferrobase_testlog::private_tempdir();
    let (open, _) = serve(app.path(), data.path(), &["--fetch-allow-cidr", "127.0.0.0/8"]);
    assert_eq!(fetched(&open.url, &site), json!({ "status": 200, "text": "ok" }));
}
