//! The push handle of a Rust package on a real binary (plan mail-1b, Task 5): the route `POST /api/fbtest/push` of the test
//! package `fbtest` calls `cx.push()` on `ferrobase serve` with the capture transport. A send of the package reaches the
//! capture file with its title and collapse key, and it is in the same window of `push.sendsPerMinute` as a send of server
//! code (a route of the app).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. No failure message holds a title, body or data value.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::path::Path;

use common::{Server, example_copy, private_dir, serve_command, start_command, token_for};
use ferrobase_sync::test_support::test_id;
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
         routes.post('/push', async (_request, ctx) => Response.json(await push.send({ users: [ctx.user.id], title: 'Hi' })))\n",
    )
    .expect("the route");
    let mut routes = std::fs::read_to_string(server.join("routes.ts")).expect("routes.ts");
    routes.push_str("\nimport './push-route'\n");
    std::fs::write(server.join("routes.ts"), routes).expect("routes.ts");
    app
}

/// `serve` of `app` with `fbtest` active and `push.sendsPerMinute` of `budget`.
fn start(app: &Path, data: &Path, budget: u32) -> Server {
    let mut command = serve_command(app, data);
    command.args(["--set", &format!("push.sendsPerMinute={budget}")]).env("FERROBASE_PKG_FBTEST_TOKEN", "t1");
    start_command(&mut command)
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
    let (app, data) = (app(), private_dir());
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
    let (app, data) = (app(), private_dir());
    let server = start(app.path(), data.path(), 2);
    let (user, token) = user_with_device(&server, data.path(), "push-p2");
    // The budget counts devices and the user has one, so each of the first two sends fits: the twin of the refusal.
    let (status, answer) = post(&server, "/api/notes/push", Some(&token), &json!({}));
    assert_eq!((status, &answer), (200, &json!({ "sent": 1, "failed": 0, "disabled": 0 })), "server code passes");
    let (status, answer) = package_send(&server, &user);
    assert_eq!((status, &answer), (200, &json!({ "sent": 1, "failed": 0, "disabled": 0 })), "the package passes");

    let (status, answer) = package_send(&server, &user);
    assert_eq!((status, answer["error"]["code"].as_str()), (429, Some("rate_limited")), "the third send of the package");
    let (status, answer) = post(&server, "/api/notes/push", Some(&token), &json!({}));
    assert_ne!(status, 200, "the third send of server code is refused too");
    assert!(answer.to_string().contains("rate_limited"), "the refusal of server code is rate_limited");
    assert_eq!(captured(data.path()).len(), 2, "the refused sends reach no device");
}
