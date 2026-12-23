//! The two file paths of the v1 data API (plan remote-cli-1, Task 15, fix round 1): they count in the limit of the
//! credential (ruling 21), and each answer has `X-Request-Id` (ruling 20). The router is the v1 router of the scene,
//! with `oneshot`. A download holds its place until its body ends.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. `HANG_GUARD` is a failure
//! path only.
use crate::files_scene;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use axum::response::Response;
use ferrobase::data_http::limit::LimitSettings;
use ferrobase::file_settings::FileSettings;
use files_scene::{Scene, guard};
use serde_json::Value;

/// One request to `router` from a loopback peer; the answer with its body not read.
async fn answer_of(router: &Router, request: Request<Body>) -> Response {
    let mut request = request;
    request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:5000".parse::<std::net::SocketAddr>().unwrap()));
    guard("a request", tower::ServiceExt::oneshot(router.clone(), request)).await.unwrap()
}

/// The status, the error code (a JSON body) and the request id of an answer; reads the whole body.
async fn read(response: Response) -> (u16, Option<String>, Option<String>, Vec<u8>) {
    let (parts, body) = response.into_parts();
    let bytes = guard("a body", axum::body::to_bytes(body, usize::MAX)).await.unwrap().to_vec();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let code = json["error"]["code"].as_str().map(str::to_owned);
    (parts.status.as_u16(), code, request_id(&parts.headers), bytes)
}

fn request_id(headers: &HeaderMap) -> Option<String> {
    headers.get("x-request-id").and_then(|value| value.to_str().ok()).map(str::to_owned)
}

fn upload(token: Option<&str>, bytes: &[u8]) -> Request<Body> {
    let mut request = Request::builder().method("POST").uri("/api/ferrobase/v1/files").header("x-file-name", "v1.txt");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.body(Body::from(bytes.to_vec())).unwrap()
}

fn download(method: &str, token: &str, id: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(format!("/api/ferrobase/v1/files/{id}"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

/// With a burst of 1 and no refill, the first v1 file request passes (an upload) and the next is 429 `rate_limited`.
/// Each answer has a request id: the success, the 429, a 401 with no bearer, a 404 and the JSON 405. Twin: `/api/files`
/// is not in the limit (its upload still passes).
#[tokio::test]
async fn the_v1_file_paths_count_in_the_limit() {
    let scene = Scene::start(FileSettings::default()).await;
    let (_, token) = scene.member().await;
    let one = LimitSettings { rate_per_second: 0, burst: 1, ..LimitSettings::STANDARD };
    let v1 = scene.v1_router(one);

    let (status, code, id, body) = read(answer_of(&v1, upload(Some(&token), b"v1 bytes")).await).await;
    assert_eq!((status, code), (200, None), "{}", String::from_utf8_lossy(&body));
    assert!(id.is_some(), "a success has a request id");
    let file: Value = serde_json::from_slice(&body).unwrap();
    let file_id = file["id"].as_str().unwrap().to_owned();

    let (status, code, id, _) = read(answer_of(&v1, download("GET", &token, &file_id)).await).await;
    assert_eq!((status, code.as_deref()), (429, Some("rate_limited")));
    assert!(id.is_some(), "a 429 has a request id");
    let (status, code, id, _) = read(answer_of(&v1, upload(None, b"x")).await).await;
    assert_eq!((status, code.as_deref(), id.is_some()), (401, Some("unauthenticated"), true), "no bearer");
    let (status, _) = scene.upload(&token, "plain.txt", "text/plain", b"plain").await;
    assert_eq!(status, 200, "/api/files is not in the limit of the v1 data API");

    let v1 = scene.v1_router(LimitSettings::STANDARD);
    let (status, code, id, _) = read(answer_of(&v1, download("GET", &token, "01ZZZZZZZZZZZZZZZZZZZZZZZZ")).await).await;
    assert_eq!((status, code.as_deref(), id.is_some()), (404, Some("not_found"), true));
    let (status, code, id, _) = read(answer_of(&v1, download("DELETE", &token, &file_id)).await).await;
    assert_eq!((status, code.as_deref(), id.is_some()), (405, Some("method_not_allowed"), true));
    let other = Request::builder().method("GET").uri("/api/ferrobase/v1/files").header("authorization", format!("Bearer {token}"));
    let (status, code, id, _) = read(answer_of(&v1, other.body(Body::empty()).unwrap()).await).await;
    assert_eq!((status, code.as_deref(), id.is_some()), (405, Some("method_not_allowed"), true));
}

/// One id for each request (ruling 20): the 500 of a v1 download (a blob that is gone under its row) has in its body
/// the id of its `X-Request-Id`. Twin: the 500 of `/api/files/{id}` keeps the id of the file service.
#[tokio::test]
async fn a_v1_file_error_has_the_id_of_its_header() {
    let scene = Scene::start(FileSettings::default()).await;
    let (_, token) = scene.member().await;
    let (status, file) = scene.upload(&token, "gone.txt", "text/plain", b"gone").await;
    assert_eq!(status, 200, "{file}");
    let file_id = file["id"].as_str().unwrap().to_owned();
    let hash = scene.files.get(&file_id).unwrap().unwrap().hash;
    let blobs = ferrobase_data::files::LocalBlobs::at(&scene.auth.data_dir().join("files")).unwrap();
    std::fs::remove_file(blobs.path_of(&hash).unwrap()).unwrap();

    let v1 = scene.v1_router(LimitSettings::STANDARD);
    let (status, code, header_id, bytes) = read(answer_of(&v1, download("GET", &token, &file_id)).await).await;
    assert_eq!((status, code.as_deref()), (500, Some("server_error")));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let body_id = body["error"]["requestId"].as_str().map(str::to_owned);
    assert!(header_id.is_some(), "the 500 has X-Request-Id");
    assert_eq!(body_id, header_id, "the body and the header have one id: {body}");

    let plain = Request::builder().uri(format!("/api/files/{file_id}")).header("authorization", format!("Bearer {token}"));
    let (status, _, bytes) = files_scene::send_to(&scene.router, plain.body(Body::empty()).unwrap()).await;
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, 500);
    assert!(body["error"]["requestId"].as_str().is_some_and(|id| id.starts_with("download-")), "{body}");
}

/// With one place in flight, a download whose body is not read yet holds the place: the next request is 429. When the
/// body ends, the place goes back and the next download passes with the bytes.
#[tokio::test]
async fn a_v1_download_holds_its_place_until_its_body_ends() {
    let scene = Scene::start(FileSettings::default()).await;
    let (_, token) = scene.member().await;
    let (status, file) = scene.upload(&token, "held.txt", "text/plain", b"held bytes").await;
    assert_eq!(status, 200, "{file}");
    let file_id = file["id"].as_str().unwrap().to_owned();
    let v1 = scene.v1_router(LimitSettings { in_flight: 1, ..LimitSettings::STANDARD });

    let open = answer_of(&v1, download("GET", &token, &file_id)).await;
    assert_eq!(open.status().as_u16(), 200);
    let (status, code, _, _) = read(answer_of(&v1, download("GET", &token, &file_id)).await).await;
    assert_eq!((status, code.as_deref()), (429, Some("rate_limited")), "the open body holds the place");

    let (status, _, _, bytes) = read(open).await;
    assert_eq!((status, bytes.as_slice()), (200, b"held bytes".as_slice()));
    let (status, _, _, bytes) = read(answer_of(&v1, download("GET", &token, &file_id)).await).await;
    assert_eq!((status, bytes.as_slice()), (200, b"held bytes".as_slice()), "the place went back at the end of the body");
}
