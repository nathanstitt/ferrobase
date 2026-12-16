//! The public routes of the fixture `route_keys` on a real server: the test binaries that start `serve` or `test-server`
//! and check that tokens and codes have a key (review of Task 18, item I1).
use std::path::Path;

/// Adds the public routes of the fixture `route_keys` (`/keys/sign`, `/keys/verify/:token`, `/keys/issue`,
/// `/keys/redeem/:id/:code`) to the app copy `app`: its server module imports them.
pub fn add_key_routes(app: &Path) {
    let routes = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/route_keys/packages/demo/server/index.ts");
    std::fs::copy(routes, app.join("packages/notes/server/route_keys.ts")).unwrap();
    let index = app.join("packages/notes/server/index.ts");
    let mut text = std::fs::read_to_string(&index).unwrap();
    text.push_str("\nimport './route_keys'\n");
    std::fs::write(index, text).unwrap();
}

/// The status and the JSON body of a request that a server answers.
pub fn call_json(method: &str, url: &str) -> (u16, serde_json::Value) {
    let answer = match ureq::request(method, url).set("Content-Type", "application/json").send_string("") {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{method} {url}: {error}"),
    };
    let status = answer.status();
    let text = answer.into_string().unwrap();
    (status, serde_json::from_str(&text).unwrap_or(serde_json::Value::Null))
}

/// Signs a token, verifies it, issues a code and redeems it through the routes of [`add_key_routes`] of the server at
/// `base` (its `/api/<package>` url): each answers its real result, so the server has a key for tokens and codes.
/// The twins: a text that is no token and a second redeem of the same code are refused.
pub fn assert_keys_work(base: &str) {
    let (status, body) = call_json("POST", &format!("{base}/keys/sign"));
    assert_eq!(status, 200, "{body}");
    let token = body["token"].as_str().unwrap_or_else(|| panic!("no token in {body}")).to_string();
    assert_eq!(call_json("GET", &format!("{base}/keys/verify/{token}")), (200, serde_json::json!({ "subject": "who" })));
    let (status, body) = call_json("GET", &format!("{base}/keys/verify/not-a-token"));
    assert_eq!((status, body["error"]["code"].as_str()), (401, Some("invalid_token")), "{body}");
    let (status, body) = call_json("POST", &format!("{base}/keys/issue"));
    assert_eq!(status, 200, "{body}");
    let (id, code) = (body["id"].as_str().unwrap().to_string(), body["code"].as_str().unwrap().to_string());
    assert_eq!(call_json("GET", &format!("{base}/keys/redeem/{id}/{code}")), (200, serde_json::json!({ "subject": "who" })));
    let (status, body) = call_json("GET", &format!("{base}/keys/redeem/{id}/{code}"));
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("invalid_code")), "{body}");
}
