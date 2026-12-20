//! The routes `/api/push/devices` in `serve` (part 1e-7, Task 8): the routes are in the router of the real binary, which
//! reads its caller from the auth service of the process.
//!
//! No test sleeps or polls. Each wait is a request, an answer or a child process; `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::io::{BufRead as _, BufReader, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use common::{EXAMPLE, Server, example_copy, serve_command, serve_command_public, start_app, token_for};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

async fn answer(request: reqwest::RequestBuilder) -> (u16, Value) {
    let response = tokio::time::timeout(HANG_GUARD, request.send()).await.expect("the request ends").unwrap();
    let status = response.status().as_u16();
    let text = tokio::time::timeout(HANG_GUARD, response.text()).await.expect("the answer ends").unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// H8: `serve` of the example app has the routes.
#[tokio::test]
async fn the_routes_are_in_serve() {
    let data = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
    let server = {
        let data = data.path().to_owned();
        ferrobase_log::spawn_blocking(move || start_app(Path::new(EXAMPLE), &data)).await.unwrap()
    };
    let token = {
        let data = data.path().to_owned();
        ferrobase_log::spawn_blocking(move || token_for(&data, "push-a")).await.unwrap()
    };
    let client = ferrobase_client_tls::builder().unwrap().no_proxy().build().unwrap();
    let url = |path: &str| format!("{}{path}", server.url);

    let body = json!({ "platform": "android", "token": "tok-serve-1", "bundle": "org.example.app", "environment": "production" });
    let (status, made) = answer(client.post(url("/api/push/devices")).bearer_auth(&token).json(&body)).await;
    assert_eq!(status, 200, "{made}");
    let id = made["device"]["id"].as_str().unwrap().to_string();
    let (status, listed) = answer(client.get(url("/api/push/devices")).bearer_auth(&token)).await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["devices"][0]["id"], json!(id));
    // No token in an answer.
    assert!(!listed.to_string().contains("tok-serve-1") && !made.to_string().contains("tok-serve-1"));
    let (status, none) = answer(client.get(url("/api/push/devices"))).await;
    assert_eq!((status, none["error"]["code"].as_str()), (401, Some("invalid_token")));

    // The twin: a path that no route has is a JSON `not_found`, so a `200` above is the route, not a fallback.
    let (status, nothing) = answer(client.get(url("/api/push/nothing")).bearer_auth(&token)).await;
    assert_eq!((status, nothing["error"]["code"].as_str()), (404, Some("not_found")), "{nothing}");

    let (status, _) = answer(client.delete(url(&format!("/api/push/devices/{id}"))).bearer_auth(&token)).await;
    assert_eq!(status, 204);
}

/// `serve` as `command` says, its stderr read on a thread of its own; waits for the ready line.
fn start_with_stderr(command: &mut Command) -> (Server, std::thread::JoinHandle<String>) {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let reader = ferrobase_log::spawn_thread(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    (Server { child, url: ready["url"].as_str().unwrap().to_owned() }, reader)
}

/// The stderr of `server` after it stopped in order (SIGTERM, as an operator stops it).
fn stopped_stderr(server: Server, reader: std::thread::JoinHandle<String>) -> String {
    drop(server);
    reader.join().unwrap()
}

/// A copy of the example app with one more route, `POST /api/notes/push`, that sends a push to the caller.
fn app_with_a_push_route() -> tempfile::TempDir {
    let app = example_copy();
    let server = app.path().join("packages/notes/server");
    std::fs::write(
        server.join("push-route.ts"),
        "import { push, routes } from 'ferrobase:server'\n\
         routes.post('/push', async (_request, ctx) => Response.json(await push.send({ users: [ctx.user.id], title: 'Hi' })))\n",
    )
    .unwrap();
    let mut routes = std::fs::read_to_string(server.join("routes.ts")).unwrap();
    routes.push_str("\nimport './push-route'\n");
    std::fs::write(server.join("routes.ts"), routes).unwrap();
    app
}

/// V1: server code sends a push in `serve`: the route answers the counts, the capture file has one line with the device
/// id and no token.
#[tokio::test]
async fn a_route_of_the_app_sends_a_push_to_the_capture_file() {
    let app = app_with_a_push_route();
    let data = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
    let (server, stderr) = {
        let (app, data) = (app.path().to_owned(), data.path().to_owned());
        ferrobase_log::spawn_blocking(move || start_with_stderr(&mut serve_command(&app, &data))).await.unwrap()
    };
    let token = {
        let data = data.path().to_owned();
        ferrobase_log::spawn_blocking(move || token_for(&data, "push-v1")).await.unwrap()
    };
    let client = ferrobase_client_tls::builder().unwrap().no_proxy().build().unwrap();
    let url = |path: &str| format!("{}{path}", server.url);

    let device_token = "ab".repeat(32);
    let body = json!({ "platform": "ios", "token": device_token, "bundle": "org.example.app", "environment": "production" });
    let (status, made) = answer(client.post(url("/api/push/devices")).bearer_auth(&token).json(&body)).await;
    assert_eq!(status, 200, "{made}");
    let id = made["device"]["id"].as_str().unwrap().to_owned();

    let (status, sent) = answer(client.post(url("/api/notes/push")).bearer_auth(&token)).await;
    assert_eq!((status, &sent), (200, &json!({ "sent": 1, "failed": 0, "disabled": 0 })), "{sent}");

    let log = stopped_stderr(server, stderr);
    let file = std::fs::read_to_string(data.path().join("captured-push.jsonl")).unwrap();
    assert_eq!(file.lines().count(), 1, "{file}");
    let line: Value = serde_json::from_str(file.lines().next().unwrap()).unwrap();
    assert_eq!(line["device"], json!(id));
    assert!(!file.contains(&device_token) && !log.contains(&device_token), "no token in the file or the log");
}

/// V2: a public server with the capture transport warns at each start; a loopback public host does not.
#[test]
fn capture_on_a_public_host_warns() {
    let warning = "push.transport is capture: this public server sends no push";
    for (url, warns) in [("https://push.example", true), (common::PUBLIC_URL, false)] {
        let data = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let (server, stderr) = start_with_stderr(&mut serve_command_public(Path::new(EXAMPLE), data.path(), url));
        let log = stopped_stderr(server, stderr);
        assert!(log.contains("push is captured, not sent"), "{url}: the warning of the capture file: {log}");
        assert_eq!(log.contains(warning), warns, "{url}: {log}");
    }
}

/// V3: the transport `send` warns at the start for each platform with no secret: iOS when the keys of Apple are not set, or
/// are set and the secret is not; Android when the service account is not set. It opens no capture file. The twin: a
/// platform that has all it needs gets no warning.
#[test]
fn the_send_transport_warns_at_the_start_about_a_missing_service() {
    let ios_off = "the keys of APNs are not set: each iOS push fails";
    let android_off = "the secret push.fcm.serviceAccount is not set: each Android push fails";
    let no_key = "the secret push.apns.key is not";
    let run = |env: &[(&str, &str)]| {
        let data = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let mut command = serve_command(Path::new(EXAMPLE), data.path());
        command.env("FERROBASE_PUSH_TRANSPORT", "send");
        for (name, value) in env {
            command.env(name, value);
        }
        let (server, stderr) = start_with_stderr(&mut command);
        let log = stopped_stderr(server, stderr);
        assert!(!data.path().join("captured-push.jsonl").exists(), "the send transport opens no capture file");
        log
    };
    let apns = [
        ("FERROBASE_PUSH_APNS_TEAM_ID", "TEAM123456"),
        ("FERROBASE_PUSH_APNS_KEY_ID", "KEY1234567"),
        ("FERROBASE_PUSH_APNS_TOPIC", "org.example.app"),
    ];
    let with = |more: &[(&'static str, &'static str)]| [&apns[..], more].concat();
    let log = run(&[]);
    assert!(log.contains(ios_off) && log.contains(android_off) && !log.contains(no_key), "{log}");
    let log = run(&[("FERROBASE_PUSH_FCM_SERVICE_ACCOUNT", "an account")]);
    assert!(log.contains(ios_off) && !log.contains(android_off) && !log.contains(no_key), "{log}");
    let log = run(&with(&[]));
    assert!(log.contains(no_key) && log.contains(android_off) && !log.contains(ios_off), "{log}");
    let log = run(&with(&[("FERROBASE_PUSH_APNS_KEY", "a key")]));
    assert!(!log.contains(no_key) && !log.contains(ios_off) && log.contains(android_off), "{log}");
    let log = run(&with(&[("FERROBASE_PUSH_APNS_KEY", "a key"), ("FERROBASE_PUSH_FCM_SERVICE_ACCOUNT", "an account")]));
    assert!(!log.contains(no_key) && !log.contains(ios_off) && !log.contains(android_off), "{log}");
}
