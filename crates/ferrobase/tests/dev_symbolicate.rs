//! `POST /symbolicate` of the dev session (`docs/specs/2026-12-10-native-dev-5e-design.md`, section 17 and S11): a frame
//! of the native bundle or of a patch maps to the source line through the maps that the session keeps, and the request
//! cannot make the server read a file. The app is a copy of `e2e-native/fixture`; each test waits on events, frames and
//! HTTP answers, never on time.
#[path = "common/dev.rs"]
#[expect(dead_code, reason = "the harness is shared with the other tests of the dev session")]
mod dev;

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    response::Response,
};
use dev::{Harness, SharedNative, body, shared_ios};
use ferrobase::dev::symbolicate::{KeptMap, MAX_STACK_FRAMES, MAX_SYMBOLICATE_BODY, StackFrame, symbolicate};
use ferrobase::test_hooks::file_reads;
use ferrobase_build::Platform;
use serde_json::{Value, json};

/// The text of the first source line of `file` (of `app`) that has `needle`, and its 1-based line.
fn source_line(app: &std::path::Path, file: &str, needle: &str) -> (String, u32) {
    let text = std::fs::read_to_string(app.join(file)).unwrap();
    let (index, line) = text.lines().enumerate().find(|(_, line)| line.contains(needle)).unwrap_or_else(|| panic!("no {needle} in {file}"));
    (line.to_string(), u32::try_from(index + 1).unwrap())
}

/// The 1-based line and the 0-based column of the first `needle` in `text`, as a stack frame names a place (the texts
/// are ASCII there).
fn place_of(text: &str, needle: &str) -> (u32, u32) {
    let at = text.find(needle).unwrap_or_else(|| panic!("no {needle} in the text"));
    let line = u32::try_from(text[..at].matches('\n').count()).unwrap() + 1;
    let column = u32::try_from(at - text[..at].rfind('\n').map_or(0, |end| end + 1)).unwrap();
    (line, column)
}

/// One frame as React Native sends it.
fn frame(file: &str, line: u32, column: u32) -> Value {
    json!({"file": file, "lineNumber": line, "column": column, "methodName": "method"})
}

/// The URL of the bundle of iOS as the iOS binary names it in a frame.
fn bundle_url(port: u16) -> String {
    format!("http://localhost:{port}/index.bundle?platform=ios&dev=true&minify=false&hot=false")
}

/// A POST of `text` to `/symbolicate`.
fn post(text: impl Into<Body>) -> Request<Body> {
    Request::post("/symbolicate").header("content-type", "application/json").body(text.into()).unwrap()
}

/// The status and the JSON body of a POST of `stack` (and an `extraData` key that the server ignores).
async fn answer(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let text = body(response).await;
    (status, serde_json::from_str(&text).unwrap_or_else(|error| panic!("{status}: {error}: {text:.300}")))
}

/// The answer of the shared session to `stack`.
async fn ask(shared: &SharedNative, stack: &[Value]) -> Value {
    let (status, value) = answer(shared.request(post(json!({"stack": stack, "extraData": {"a": 1}}).to_string())).await).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value
}

/// A plain bundle of iOS that the shared session served to this process (the peer of the tests): its text.
async fn loaded(shared: &SharedNative) -> String {
    shared.bundle("ios").await.1
}

#[tokio::test]
async fn a_frame_of_the_bundle_maps_to_the_source_line() {
    let shared = shared_ios();
    let text = loaded(shared).await;
    let (line, column) = place_of(&text, "\"compiled-report\"");
    let value = ask(shared, &[frame(&bundle_url(shared.port), line, column)]).await;
    let (_, source) = source_line(&shared.app, "app/memo.tsx", "compiled-report");
    let mapped = &value["stack"][0];
    assert_eq!((mapped["file"].as_str(), mapped["lineNumber"].as_u64()), (Some("app/memo.tsx"), Some(u64::from(source))), "{value}");
    assert_eq!(mapped["methodName"], "method", "{value}");
    assert!(mapped.get("collapse").is_none(), "{value}");
}

#[tokio::test]
async fn a_frame_of_a_patch_maps_to_the_source_line() {
    let mut h = Harness::start_native(&[Platform::Ios], &[], |options| options.fast_refresh = true).await;
    h.web_only = true;
    let (mut phone, head, _) = h.phone("ios").await;
    let text = h.read("app/index.tsx");
    h.send_one(h.write("app/index.tsx", &text.replace("MARKER_HOME", "MARKER_PATCH_FRAME")));
    h.engine_events(2).await;
    let (update, _) = phone.next_of("update").await;
    let url = update["js"]["url"].as_str().unwrap().to_string();
    let request = Request::get(&url).header("x-ferrobase-dev-secret", head["secret"].as_str().unwrap()).body(Body::empty()).unwrap();
    let code = body(h.request(request).await).await;
    let (line, column) = place_of(&code, "MARKER_PATCH_FRAME");
    let file = format!("http://localhost:{}{url}", h.port);
    let stack = json!({"stack": [frame(&file, line, column)]}).to_string();
    let (status, value) = answer(h.request(post(stack)).await).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let (_, source) = source_line(&h.app, "app/index.tsx", "MARKER_PATCH_FRAME");
    let mapped = &value["stack"][0];
    assert_eq!((mapped["file"].as_str(), mapped["lineNumber"].as_u64()), (Some("app/index.tsx"), Some(u64::from(source))), "{value}");
    h.stop().await;
}

#[tokio::test]
async fn a_frame_of_node_modules_has_collapse_true() {
    let shared = shared_ios();
    let text = loaded(shared).await;
    let (line, column) = place_of(&text, "\"RNSScreen\"");
    let value = ask(shared, &[frame(&bundle_url(shared.port), line, column)]).await;
    let mapped = &value["stack"][0];
    let file = mapped["file"].as_str().unwrap();
    assert!(file.starts_with("node_modules/react-native-screens/"), "{value}");
    assert_eq!(mapped["collapse"], true, "{value}");
    assert_eq!(value["codeFrame"], Value::Null, "a file of a package gives no code frame: {value}");
}

#[tokio::test]
async fn the_code_frame_is_of_the_first_frame_inside_the_app() {
    let shared = shared_ios();
    let text = loaded(shared).await;
    let (package_line, package_column) = place_of(&text, "\"RNSScreen\"");
    let (line, column) = place_of(&text, "\"compiled-report\"");
    let url = bundle_url(shared.port);
    let value = ask(shared, &[frame(&url, package_line, package_column), frame(&url, line, column)]).await;
    let (source_text, source) = source_line(&shared.app, "app/memo.tsx", "compiled-report");
    let code = &value["codeFrame"];
    assert_eq!(code["fileName"], "app/memo.tsx", "{value}");
    assert_eq!(code["location"]["row"], source, "{value}");
    let content = code["content"].as_str().unwrap();
    let marked: Vec<&str> = content.lines().filter(|line| line.starts_with("> ")).collect();
    assert_eq!(marked.len(), 1, "{content}");
    assert!(marked[0].contains(source_text.trim()), "{content}");
    assert!(content.lines().count() <= 6, "five lines and a caret line at most: {content}");
}

/// S11: a frame names no file to read. Each text below is a frame that the server leaves as it is, and the server reads
/// no file for it.
#[tokio::test]
async fn a_frame_cannot_name_a_file_to_read() {
    let shared = shared_ios();
    let _ = loaded(shared).await;
    let app = shared.app.display().to_string();
    let port = shared.port;
    let files = [
        "/etc/passwd".to_string(),
        "file:///etc/passwd".to_string(),
        "../../secret".to_string(),
        format!("{app}/.env"),
        format!("{app}/app/memo.tsx"),
        format!("http://127.0.0.1:{port}/.env"),
        format!("http://localhost:{port}/.env"),
        format!("http://localhost:{port}/app/memo.tsx"),
        format!("http://localhost:{port}/__ferrobase/dev/payload/2/../../../../etc/passwd"),
        // A bundle URL of the peer, at the head line of the bundle: the map has no token there.
        bundle_url(port),
    ];
    let frames: Vec<Value> = files.iter().map(|file| frame(file, 1, 0)).chain([frame(&bundle_url(port), 4_000_000_000, 0)]).collect();
    let reads = file_reads(&shared.app);
    let value = ask(shared, &frames).await;
    assert_eq!(value["stack"], json!(frames), "{value}");
    assert_eq!(value["codeFrame"], Value::Null, "{value}");
    assert_eq!(file_reads(&shared.app), reads, "a frame made the server read a file");
}

/// S11, the hidden file: a map that names `.env.local` as a source (a map that the test makes) gives a mapped frame and
/// no code frame; the first frame of a file that can show source gives the code frame.
#[test]
fn a_hidden_source_of_a_map_gives_a_mapped_frame_and_no_code_frame() {
    let map = KeptMap::new(Arc::from(
        r#"{"version":3,"sources":[".env.local","../outside.ts","app/x.tsx"],"sourcesContent":["SECRET=1\n","secret\n","let a = 1\n"],"names":[],"mappings":"AAAA;ACAA;ACAA"}"#,
    ));
    let at = |line: u32| StackFrame {
        file: Some("http://h/index.bundle".into()),
        line_number: Some(line),
        column: Some(0),
        method_name: Some("m".into()),
        collapse: None,
    };
    let hidden = symbolicate(vec![at(1), at(2)], |_| Some(map.clone()));
    assert_eq!(hidden.stack[0].file.as_deref(), Some(".env.local"));
    assert_eq!(hidden.stack[1].file.as_deref(), Some("../outside.ts"));
    assert!(hidden.code_frame.is_none(), "{hidden:?}");
    let shown = symbolicate(vec![at(1), at(2), at(3)], |_| Some(map.clone()));
    let code = shown.code_frame.expect("the third frame is a file of the app");
    assert_eq!((code.file_name.as_str(), code.location.row), ("app/x.tsx", 1));
    assert!(code.content.contains("let a = 1"), "{}", code.content);
}

/// A frame whose file has no map, a frame with no file and a frame with no place come back as they are.
#[test]
fn a_frame_with_no_map_or_no_place_comes_back_as_it_is() {
    let frames = vec![
        StackFrame { file: Some("native".into()), line_number: Some(3), column: Some(4), method_name: None, collapse: Some(true) },
        StackFrame { file: None, line_number: None, column: None, method_name: Some("m".into()), collapse: None },
        StackFrame { file: Some("http://h/index.bundle".into()), line_number: None, column: None, method_name: None, collapse: None },
    ];
    let map = KeptMap::new(Arc::from(r#"{"version":3,"sources":["app/x.tsx"],"sourcesContent":["a\n"],"names":[],"mappings":"AAAA"}"#));
    let answer = symbolicate(frames.clone(), |file| file.starts_with("http").then(|| map.clone()));
    assert_eq!(answer.stack, frames);
    assert!(answer.code_frame.is_none());
    // A map that is no map is no map.
    let broken = symbolicate(frames.clone(), |_| Some(KeptMap::new(Arc::from("not json"))));
    assert_eq!(broken.stack, frames);
}

/// Review 27: many requests at the same time for one bundle parse its map one time.
#[tokio::test]
async fn parallel_requests_parse_the_map_of_a_bundle_one_time() {
    let h = Harness::start_native(&[Platform::Ios], &[], |_| {}).await;
    let (_, text) = h.bundle("ios").await;
    let (line, column) = place_of(&text, "\"compiled-report\"");
    let stack = json!({"stack": [frame(&bundle_url(h.port), line, column)]}).to_string();
    let responses = futures_util::future::join_all((0..8).map(|_| h.request(post(stack.clone())))).await;
    for response in responses {
        let (status, value) = answer(response).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["stack"][0]["file"], "app/memo.tsx", "{value}");
    }
    assert_eq!(h.native_hooks.symbolicate_parses(), 1);
    h.stop().await;
}

#[tokio::test]
async fn a_body_over_the_limit_is_400() {
    let shared = shared_ios();
    let mut text = br#"{"stack":[],"extraData":""#.to_vec();
    text.resize(MAX_SYMBOLICATE_BODY + 1, b'x');
    let (status, value) = answer(shared.request(post(text)).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert!(value["error"].as_str().is_some_and(|error| !error.is_empty()), "{value}");
}

#[tokio::test]
async fn more_than_500_frames_is_400() {
    let shared = shared_ios();
    for (count, wanted) in [(MAX_STACK_FRAMES, StatusCode::OK), (MAX_STACK_FRAMES + 1, StatusCode::BAD_REQUEST)] {
        let stack = vec![frame("native", 1, 0); count];
        let (status, value) = answer(shared.request(post(json!({"stack": stack}).to_string())).await).await;
        assert_eq!(status, wanted, "{count} frames: {value}");
        if wanted == StatusCode::BAD_REQUEST {
            assert!(value["error"].as_str().is_some_and(|error| !error.is_empty()), "{value}");
        }
    }
}

#[tokio::test]
async fn a_body_that_is_no_json_is_400() {
    let shared = shared_ios();
    for text in
        ["not json", "", "[]", "{}", r#"{"stack": "x"}"#, r#"{"stack": [1]}"#, r#"{"stack": [{"lineNumber": -1}]}"#, "{\"stack\": [}"]
    {
        let (status, value) = answer(shared.request(post(text)).await).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text:?}: {value}");
        assert!(value["error"].as_str().is_some_and(|error| !error.is_empty()), "{text:?}: {value}");
    }
}

#[tokio::test]
async fn get_is_405() {
    let shared = shared_ios();
    for method in [Method::GET, Method::PUT, Method::DELETE, Method::PATCH] {
        let request = Request::builder().method(method.clone()).uri("/symbolicate").body(Body::empty()).unwrap();
        let response = shared.request(request).await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
        assert_eq!(response.headers().get("allow").and_then(|value| value.to_str().ok()), Some("POST"), "{method}");
    }
}

/// The spec's refused paths stay 404 for a POST.
#[tokio::test]
async fn open_stack_frame_and_open_url_answer_404() {
    let shared = shared_ios();
    for path in ["/open-stack-frame", "/open-url"] {
        for method in [Method::GET, Method::POST] {
            let request = Request::builder().method(method.clone()).uri(path).body(Body::from("{}")).unwrap();
            let response = shared.request(request).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
            assert!(!body(response).await.contains("<html"), "{method} {path} is the page");
        }
    }
}

#[tokio::test]
async fn with_no_bundle_loaded_by_this_peer_each_frame_comes_back() {
    let h = Harness::start_native(&[Platform::Ios], &[], |_| {}).await;
    let frames = [frame(&bundle_url(h.port), 100, 0), frame(&bundle_url(h.port), 3, 4)];
    let (status, value) = answer(h.request(post(json!({"stack": frames}).to_string())).await).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["stack"], json!(frames), "{value}");
    assert_eq!(value["codeFrame"], Value::Null, "{value}");
    h.stop().await;
}

#[tokio::test]
async fn with_no_native_engine_symbolicate_is_404() {
    let h = Harness::start_native(&[], &[], |_| {}).await;
    for method in [Method::GET, Method::POST] {
        let request = Request::builder().method(method.clone()).uri("/symbolicate").body(Body::from("{}")).unwrap();
        let response = h.request(request).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method}");
        assert!(!body(response).await.contains("<html"), "{method} is the page");
    }
    h.stop().await;
}

#[tokio::test]
async fn the_answer_has_the_guard_headers() {
    let shared = shared_ios();
    let text = loaded(shared).await;
    let (line, column) = place_of(&text, "\"compiled-report\"");
    let stack = json!({"stack": [frame(&bundle_url(shared.port), line, column)]}).to_string();
    for response in [shared.request(post(stack)).await, shared.request(post("not json")).await] {
        let headers = response.headers();
        let get = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default().to_string();
        assert_eq!(get("cross-origin-resource-policy"), "same-origin");
        assert_eq!(get("x-content-type-options"), "nosniff");
        assert_eq!(get("cache-control"), "no-store");
        assert!(get("content-type").starts_with("application/json"), "{}", get("content-type"));
        assert!(!headers.keys().any(|name| name.as_str().starts_with("access-control-")), "{headers:?}");
    }
}
