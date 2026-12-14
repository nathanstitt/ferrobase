//! The routes `/api/push/devices` in `serve` (part 1e-7, Task 8): the routes are in the router of the real binary, which
//! reads its caller from the auth service of the process.
//!
//! No test sleeps or polls. Each wait is a request, an answer or a child process; `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use common::{EXAMPLE, start_app, token_for};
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
        tokio::task::spawn_blocking(move || start_app(Path::new(EXAMPLE), &data)).await.unwrap()
    };
    let token = {
        let data = data.path().to_owned();
        tokio::task::spawn_blocking(move || token_for(&data, "push-a")).await.unwrap()
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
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
