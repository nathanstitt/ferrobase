//! The thumbnail route of the file router (part 1e-5, Task 10, a security task): the access of a thumbnail is the access of
//! its file, only the sizes of the field exist, a bomb is refused and recorded, the decodes are bounded, and a fault of the
//! store is never recorded as a bad image.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. A held decode is
//! `ThumbWork::hold_decode`; time moves only on the clock of the scene; each image is made here from fixed pixels.
use crate::files_scene;
use crate::server_code;

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Request};
use bytes::Bytes;
use ferrobase::file_settings::FileSettings;
use ferrobase::routes_http::{self, RouteService, RouteSettings};
use ferrobase::thumbs_http::{THUMB_COPIES, THUMB_WAIT, THUMB_WAITING};
use ferrobase_data::{FrozenTimer, PackageName, Schema, test_id};
use ferrobase_js::{Pool, PoolSettings};
use ferrobase_s3::S3Limits;
use ferrobase_sync::test_support::CORE_SCHEMA;
use ferrobase_testlog::Capturing;
use files_scene::{Scene, code, guard, s3_server, send_to};
use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, ImageEncoder, ImageFormat, RgbaImage};
use tokio::sync::mpsc;

const CSP: &str = "sandbox; default-src 'none'";

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn json_of(bytes: &Bytes) -> serde_json::Value {
    serde_json::from_slice(bytes).unwrap_or(serde_json::Value::Null)
}

/// The low byte of a number: a fixed pattern of pixels.
#[expect(clippy::cast_possible_truncation, reason = "the value is taken modulo 256")]
fn byte(value: u32) -> u8 {
    (value % 256) as u8
}

/// A PNG of `width` × `height` with a fixed pattern of pixels.
fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let image = RgbaImage::from_fn(width, height, |x, y| image::Rgba([byte(x), byte(y), 128, 255]));
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A PNG with a true header of 30 000 × 30 000 and a short IDAT (the bomb of Task 5, B6).
fn bomb_png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 30_000, 30_000);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::One);
    {
        let mut writer = encoder.write_header().unwrap();
        let mut idat = vec![0x78, 0x01, 0x00, 0xe8, 0x03, 0x17, 0xfc];
        idat.extend_from_slice(&[0u8; 1000]);
        writer.write_chunk(png::chunk::IDAT, &idat).unwrap();
    }
    out
}

/// A little-endian TIFF block with one entry: the orientation.
fn exif_orientation(value: u16) -> Vec<u8> {
    let mut tiff = vec![b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0];
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&value.to_le_bytes());
    tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    tiff
}

/// The JPEG of Task 5's H4: 40 × 20 with the orientation 6 (turned to 20 × 40).
fn turned_jpeg() -> Vec<u8> {
    let mut data = Vec::new();
    for _y in 0..20 {
        for x in 0..40 {
            data.extend_from_slice(&if x < 8 { [255, 0, 0] } else { [0, 0, 255] });
        }
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 95);
    encoder.set_exif_metadata(exif_orientation(6)).unwrap();
    encoder.encode(&data, 40, 20, ExtendedColorType::Rgb8).unwrap();
    out
}

/// The size of a WebP image.
fn webp_size(bytes: &[u8]) -> (u32, u32) {
    let image = image::load_from_memory_with_format(bytes, ImageFormat::WebP).expect("a WebP image");
    (image.width(), image.height())
}

/// Uploads `bytes` as `name` and attaches the file to `field` of a new note of `user`: the id of the file and of the note.
async fn upload_attached(scene: &Scene, user: &str, token: &str, field: &str, name: &str, kind: &str, bytes: &[u8]) -> (String, String) {
    let (status, body) = scene.upload(token, name, kind, bytes).await;
    assert_eq!(status, 200, "{body}");
    let file = body["id"].as_str().unwrap().to_string();
    let note = scene.attach(user, field, &file);
    (file, note.to_string())
}

fn request(token: Option<&str>, path: &str, method: &str, extra: &[(&str, &str)]) -> Request<Body> {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    request.body(Body::empty()).unwrap()
}

async fn get_thumb(scene: &Scene, token: Option<&str>, id: &str, size: &str) -> (u16, HeaderMap, Bytes) {
    scene.send(request(token, &format!("/api/files/{id}/thumb/{size}"), "GET", &[])).await
}

/// The `ETag` of an answer without its quotes: the hash of the thumbnail.
fn etag_of(headers: &HeaderMap) -> String {
    header(headers, "etag").expect("an ETag").trim_matches('"').to_string()
}

fn path_of(url: &str) -> String {
    url[url.find("/api/files/").unwrap()..].to_string()
}

/// Requests in flight, whose answers come back by a channel: a test waits for an event and sees an answer that comes too
/// early as a failure at once (no wait for the hang guard).
struct Flight {
    sender: mpsc::UnboundedSender<(&'static str, (u16, HeaderMap, Bytes))>,
    answers: mpsc::UnboundedReceiver<(&'static str, (u16, HeaderMap, Bytes))>,
}

impl Flight {
    fn new() -> Flight {
        let (sender, answers) = mpsc::unbounded_channel();
        Flight { sender, answers }
    }

    fn start(&self, scene: &Scene, tag: &'static str, token: &str, id: &str, size: &str) {
        let router = scene.router.clone();
        let sender = self.sender.clone();
        let request = request(Some(token), &format!("/api/files/{id}/thumb/{size}"), "GET", &[]);
        ferrobase_log::spawn(async move {
            let answer = send_to(&router, request).await;
            let _ = sender.send((tag, answer));
        });
    }

    /// Waits for `event`; an answer that comes first fails the test.
    async fn until<T>(&mut self, what: &str, event: impl std::future::Future<Output = T>) -> T {
        let early = async {
            match self.answers.recv().await {
                Some((tag, (status, _, body))) => panic!("{what}: request {tag} answered {status} first: {}", json_of(&body)),
                None => std::future::pending::<()>().await,
            }
        };
        guard(what, async {
            tokio::select! {
                value = event => value,
                () = early => unreachable!("an early answer panics"),
            }
        })
        .await
    }

    /// The next answer.
    async fn answer(&mut self) -> (&'static str, (u16, HeaderMap, Bytes)) {
        guard("an answer", self.answers.recv()).await.expect("the flight lives")
    }
}

async fn start() -> (Scene, (String, String), (String, String)) {
    let scene = Scene::start(FileSettings::default()).await;
    let a = scene.member().await;
    let b = scene.member().await;
    (scene, a, b)
}

/// The route router of the fixture app `thumb_routes`, over a pool with the files and the thumbnail service of a scene.
struct ServerCode {
    router: axum::Router,
    _pool: Arc<Pool>,
    _app: tempfile::TempDir,
}

impl ServerCode {
    async fn start(scene: &Scene) -> ServerCode {
        let app = server_code::fixture_copy("thumb_routes");
        let bundle = server_code::built_bundle(app.path()).await;
        let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap();
        schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), files_scene::SCHEMA).unwrap()).unwrap();
        let settings = PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() };
        let timer = Arc::new(FrozenTimer::new());
        let schema = Arc::new(schema);
        let pool = ferrobase_log::spawn_blocking(move || Pool::start_with_timer(bundle, schema, settings, timer))
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        pool.attach(scene.auth.database().clone());
        pool.attach_files(scene.files.clone());
        pool.attach_thumbs(scene.app_thumbs());
        pool.hold_limits_for_tests();
        let current = pool.clone();
        let service = Arc::new(RouteService::new(
            Box::new(move || Some(current.clone())),
            scene.caller(),
            RouteSettings::standard(Duration::from_secs(10)),
            scene.auth.auth().settings().public_origin(),
            Arc::new(scene.auth.clock().clone()),
        ));
        ServerCode { router: routes_http::router(service), _pool: pool, _app: app }
    }

    async fn thumb(&self, id: &str, size: &str) -> (u16, HeaderMap, Bytes) {
        send_to(&self.router, request(None, &format!("/api/demo/thumb?id={id}&size={size}"), "GET", &[])).await
    }
}

#[tokio::test]
async fn server_code_gets_the_thumbnail_of_a_held_file() {
    let (scene, (a_id, a), _) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "photo", "face.png", "image/png", &png_bytes(128, 96)).await;
    let code = ServerCode::start(&scene).await;

    let (status, headers, body) = code.thumb(&id, "64x64").await;
    assert_eq!(status, 200, "{}", json_of(&body));
    assert_eq!(header(&headers, "content-type"), Some("image/webp"));
    assert_eq!(webp_size(&body), (64, 64));
    let file: serde_json::Value = serde_json::from_str(header(&headers, "x-file").expect("the file")).unwrap();
    let source = scene.files.get(&id).unwrap().unwrap();
    assert_eq!(
        file,
        serde_json::json!({ "id": id, "name": "face.png", "createdAt": source.created_at, "type": "image/webp", "size": body.len() })
    );
    assert_eq!(scene.work.decodes(), 1);

    // The HTTP route reads the thumbnail that server code made: the same type and bytes, no new decode.
    let (status, headers, route) = get_thumb(&scene, None, &id, "64x64").await;
    assert_eq!(status, 200, "{}", json_of(&route));
    assert_eq!(header(&headers, "content-type"), Some("image/webp"));
    assert_eq!(route, body);
    assert_eq!(scene.work.decodes(), 1);
}

#[tokio::test]
async fn server_code_thumbnail_follows_the_route_rules() {
    let (scene, (a_id, a), _) = start().await;
    let (held, _) = upload_attached(&scene, &a_id, &a, "pic", "mine.png", "image/png", &png_bytes(300, 300)).await;
    let (bomb, _) = upload_attached(&scene, &a_id, &a, "photo", "bomb.png", "image/png", &bomb_png()).await;
    let (text, _) = upload_attached(&scene, &a_id, &a, "doc", "note.txt", "text/plain", b"not an image").await;
    let (status, body) = scene.upload(&a, "loose.png", "image/png", &png_bytes(310, 310)).await;
    assert_eq!(status, 200);
    let loose = body["id"].as_str().unwrap().to_string();
    let code = ServerCode::start(&scene).await;
    let refused = |answer: (u16, HeaderMap, Bytes)| {
        assert_eq!(answer.0, 409, "{}", json_of(&answer.2));
        json_of(&answer.2)["code"].as_str().unwrap_or_default().to_string()
    };

    assert_eq!(refused(code.thumb(&loose, "200x200").await), "not_found", "an unattached file");
    assert_eq!(refused(code.thumb(&held, "30x30").await), "not_found", "a size that the field does not have");
    assert_eq!(refused(code.thumb(&text, "200x200").await), "not_found", "a field with no thumbs");
    assert_eq!(scene.work.decodes(), 0);
    assert_eq!(refused(code.thumb(&bomb, "64x64").await), "thumb_unsupported");
    assert_eq!(refused(code.thumb(&bomb, "64x64").await), "thumb_unsupported");
    assert_eq!(scene.work.decodes(), 1, "a recorded failure is not decoded again");

    // Server code has full authority: a file of a field with a read rule needs no caller.
    let (status, headers, body) = code.thumb(&held, "200x200").await;
    assert_eq!(status, 200, "{}", json_of(&body));
    assert_eq!(header(&headers, "content-type"), Some("image/webp"));
}

#[tokio::test]
async fn a_reader_gets_a_thumbnail() {
    let (scene, (a_id, a), _) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;

    let (status, headers, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!(status, 200, "{}", json_of(&body));
    assert_eq!(header(&headers, "content-type"), Some("image/webp"));
    assert_eq!(webp_size(&body), (200, 200));
    let tag = etag_of(&headers);
    assert_eq!(tag.len(), 64);
    assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header(&headers, "content-security-policy"), Some(CSP));
    assert_eq!(header(&headers, "content-disposition"), Some("inline; filename=\"thumb.webp\""));
    assert_eq!(header(&headers, "cache-control"), Some("private, no-cache"));
    assert_eq!(header(&headers, "content-length"), Some(body.len().to_string().as_str()));
    assert_eq!(scene.work.decodes(), 1);

    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "800x0").await;
    assert_eq!(status, 200);
    assert_eq!(webp_size(&body), (800, 400));
    assert_eq!(scene.work.decodes(), 2);

    // The second request of a size reads the recorded thumbnail: no new decode, the same tag.
    let (status, headers, again) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!(status, 200);
    assert_eq!(etag_of(&headers), tag);
    assert_eq!(webp_size(&again), (200, 200));
    assert_eq!(scene.work.decodes(), 2);

    let path = format!("/api/files/{id}/thumb/200x200");
    let (status, headers, body) = scene.send(request(Some(&a), &path, "GET", &[("if-none-match", &format!("\"{tag}\""))])).await;
    assert_eq!((status, body.is_empty()), (304, true));
    assert_eq!(etag_of(&headers), tag);

    let (status, headers, body) = scene.send(request(Some(&a), &path, "HEAD", &[])).await;
    assert_eq!((status, body.is_empty()), (200, true));
    assert_eq!(etag_of(&headers), tag);
    assert_eq!(scene.work.decodes(), 2);
}

#[tokio::test]
async fn the_access_of_a_thumbnail() {
    let (scene, (a_id, a), (b_id, b)) = start().await;
    let png = png_bytes(300, 300);
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "mine.png", "image/png", &png).await;
    let (status, body) = scene.upload(&a, "loose.png", "image/png", &png_bytes(310, 310)).await;
    assert_eq!(status, 200);
    let loose = body["id"].as_str().unwrap().to_string();
    let missing = test_id("none");

    // The hidden file and the missing file give one answer; nothing is decoded.
    let hidden = get_thumb(&scene, Some(&b), &id, "200x200").await;
    let absent = get_thumb(&scene, Some(&b), &missing, "200x200").await;
    assert_eq!(hidden.0, 404);
    assert_eq!(code(&json_of(&hidden.2)), "not_found");
    assert_eq!((hidden.0, &hidden.1, &hidden.2), (absent.0, &absent.1, &absent.2));
    let denied = [
        get_thumb(&scene, None, &id, "200x200").await,
        // A size that the field does not have, a size with a leading zero and a size that is no size.
        get_thumb(&scene, Some(&a), &id, "100x100").await,
        get_thumb(&scene, Some(&a), &id, "0200x200").await,
        get_thumb(&scene, Some(&a), &id, "0x0").await,
        get_thumb(&scene, Some(&a), &id, "200x200%20").await,
        // An unattached file, also for its owner.
        get_thumb(&scene, Some(&a), &loose, "200x200").await,
    ];
    for (status, headers, body) in &denied {
        assert_eq!(*status, 404);
        assert_eq!(code(&json_of(body)), "not_found");
        assert!(headers.get("location").is_none());
    }
    assert_eq!(scene.work.decodes(), 0, "no refused request decoded");

    // The signed URL of the file opens its thumbnail when the size is put before the query.
    let url = scene.files.url(&id, Some(scene.files.now_ms() + 60_000)).unwrap();
    let signed = path_of(&url);
    let (path, query) = signed.split_once('?').unwrap();
    let thumb = format!("{path}/thumb/200x200?{query}");
    let (status, headers, body) = scene.send(request(None, &thumb, "GET", &[])).await;
    assert_eq!(status, 200, "{}", json_of(&body));
    assert_eq!(webp_size(&body), (200, 200));
    assert!(header(&headers, "cache-control").unwrap().starts_with("private, max-age="));
    assert_eq!(scene.work.decodes(), 1);

    // A changed signature is refused before any decode.
    let flipped = thumb.replace("sig=", "sig=A");
    let (status, _, body) = scene.send(request(None, &flipped, "GET", &[])).await;
    assert_eq!((status, code(&json_of(&body))), (403, "invalid_signature"));
    // A signature of another file does not open this one.
    let other = path_of(&scene.files.url(&loose, Some(scene.files.now_ms() + 60_000)).unwrap());
    let (_, other_query) = other.split_once('?').unwrap();
    let (status, _, body) = scene.send(request(None, &format!("{path}/thumb/800x0?{other_query}"), "GET", &[])).await;
    assert_eq!((status, code(&json_of(&body))), (403, "invalid_signature"));
    assert_eq!(scene.work.decodes(), 1);

    // After its end the same URL is refused.
    scene.auth.clock().advance(Duration::from_secs(61));
    let (status, _, body) = scene.send(request(None, &thumb, "GET", &[])).await;
    assert_eq!((status, code(&json_of(&body))), (403, "url_expired"));
    assert_eq!(scene.work.decodes(), 1);

    // The public field: an anonymous reader gets the thumbnail, and it caches for a year.
    let (photo, _) = upload_attached(&scene, &b_id, &b, "photo", "face.png", "image/png", &png_bytes(300, 200)).await;
    let (status, headers, body) = get_thumb(&scene, None, &photo, "64x64").await;
    assert_eq!(status, 200, "{}", json_of(&body));
    assert_eq!(webp_size(&body), (64, 64));
    assert_eq!(header(&headers, "cache-control"), Some("public, max-age=31536000, immutable"));
    // A size of `pic` is no size of `photo`.
    let (status, _, _) = get_thumb(&scene, None, &photo, "200x200").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_bomb_is_415_and_recorded() {
    let (scene, (a_id, a), _) = start().await;
    let (status, body) = scene.upload(&a, "bomb.png", "image/png", &bomb_png()).await;
    assert_eq!((status, body["type"].as_str()), (200, Some("image/png")), "{body}");
    let id = body["id"].as_str().unwrap().to_string();
    scene.attach(&a_id, "pic", &id);
    let hash = scene.files.get(&id).unwrap().unwrap().hash;

    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!((status, code(&json_of(&body))), (415, "thumb_unsupported"));
    assert_eq!(scene.work.decodes(), 1);
    assert_eq!(scene.files.thumb(&hash, "200x200").await.unwrap(), Some(None), "the failure is recorded");

    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!((status, code(&json_of(&body))), (415, "thumb_unsupported"));
    assert_eq!(scene.work.decodes(), 1, "a recorded failure is not decoded again");
}

#[tokio::test]
async fn a_type_with_no_thumbnail() {
    let (scene, (a_id, a), _) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "note.txt", "text/plain", b"not an image").await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;

    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!((status, code(&json_of(&body))), (415, "thumb_unsupported"));
    assert_eq!(scene.work.decodes(), 0);
    assert_eq!(scene.files.thumb(&hash, "200x200").await.unwrap(), None, "no record for a type that is not decoded");
}

#[tokio::test]
async fn two_decodes_at_once() {
    let (scene, (a_id, a), _) = start().await;
    let mut ids = Vec::new();
    for width in [1000, 1001, 1002] {
        let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(width, 500)).await;
        ids.push(id);
    }
    let (first_hold, second_hold) = (scene.work.hold_decode(), scene.work.hold_decode());
    let mut waits = scene.work.permit_waits();
    let mut flight = Flight::new();
    flight.start(&scene, "first", &a, &ids[0], "200x200");
    flight.start(&scene, "second", &a, &ids[1], "200x200");
    flight.until("the first decode", first_hold.reached()).await;
    flight.until("the second decode", second_hold.reached()).await;
    assert_eq!(scene.work.decodes(), 2);

    flight.start(&scene, "third", &a, &ids[2], "200x200");
    flight.until("the wait of the third request for a permit", waits.wait_for(|count| *count >= 1)).await.unwrap();
    assert_eq!(scene.work.decodes(), 2, "the third request has no decode");
    scene.auth.clock().advance(THUMB_WAIT);
    let (tag, (status, headers, body)) = flight.answer().await;
    assert_eq!((tag, status, code(&json_of(&body))), ("third", 503, "server_busy"));
    assert_eq!(header(&headers, "retry-after"), Some("1"));

    first_hold.release();
    second_hold.release();
    for _ in 0..2 {
        let (tag, (status, _, body)) = flight.answer().await;
        assert_eq!(status, 200, "{tag}: {}", json_of(&body));
        assert_eq!(webp_size(&body), (200, 200));
    }
    assert_eq!(scene.work.decodes(), 2);
    // The twin: with the permits free, the third thumbnail is made.
    let (status, _, _) = get_thumb(&scene, Some(&a), &ids[2], "200x200").await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn one_decode_for_two_requests() {
    let (scene, (a_id, a), _) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;
    let hold = scene.work.hold_decode();
    let mut key_waits = scene.work.key_waits();
    let mut flight = Flight::new();
    flight.start(&scene, "one", &a, &id, "200x200");
    flight.start(&scene, "two", &a, &id, "200x200");
    flight.until("the decode", hold.reached()).await;
    flight.until("the wait of the second request", key_waits.wait_for(|count| *count >= 1)).await.unwrap();

    hold.release();
    let (_, (status_one, headers_one, _)) = flight.answer().await;
    let (_, (status_two, headers_two, _)) = flight.answer().await;
    assert_eq!((status_one, status_two), (200, 200));
    assert_eq!(etag_of(&headers_one), etag_of(&headers_two));
    assert_eq!(scene.work.decodes(), 1);
}

#[tokio::test]
async fn a_thumbnail_on_s3() {
    let server = s3_server().await;
    let scene = Scene::start_s3(FileSettings::default(), &server, true, S3Limits::default()).await;
    let (a_id, a) = scene.member().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;

    let (status, headers, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!((status, body.is_empty()), (302, true));
    let location = header(&headers, "location").expect("a Location").to_string();
    assert!(location.starts_with(&server.endpoint()));
    assert_eq!(header(&headers, "cache-control"), Some("no-store"));
    let client = ferrobase_client_tls::builder().unwrap().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let response = guard("the S3 answer", client.get(&location).send()).await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(header(response.headers(), "content-type"), Some("image/webp"));
    let bytes = guard("the S3 body", response.bytes()).await.unwrap();
    assert_eq!(webp_size(&bytes), (200, 200));
    // The redirect has no `ETag`: the row of the thumbnail gives its hash.
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    let (thumb, length) = scene.files.thumb(&hash, "200x200").await.unwrap().flatten().expect("a recorded thumbnail");
    assert_eq!(length, u64::try_from(bytes.len()).unwrap());
    let key = format!("sha256/{}/{}/{thumb}", &thumb[..2], &thumb[2..4]);
    assert_eq!(server.object(&key).as_deref(), Some(&bytes[..]), "the thumbnail blob is at its object key");

    // Redirect off: the server sends the bytes.
    let server = s3_server().await;
    let scene = Scene::start_s3(FileSettings::default(), &server, false, S3Limits::default()).await;
    let (a_id, a) = scene.member().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;
    let (status, headers, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!(status, 200);
    assert_eq!(webp_size(&body), (200, 200));
    assert_eq!(header(&headers, "content-security-policy"), Some(CSP));
    assert!(headers.get("location").is_none());
}

/// A HEAD of a thumbnail on S3 is answered from the rows, with the redirect on and off: never a 302 (a presigned URL is
/// signed for a GET). A thumbnail that is not made yet is made by the HEAD (Task 10); a made one sends no S3 request.
#[tokio::test]
async fn a_thumbnail_head_on_s3() {
    for redirect in [true, false] {
        let server = s3_server().await;
        let scene = Scene::start_s3(FileSettings::default(), &server, redirect, S3Limits::default()).await;
        let (a_id, a) = scene.member().await;
        let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;
        let hash = scene.files.get(&id).unwrap().unwrap().hash;
        let path = format!("/api/files/{id}/thumb/200x200");

        let (status, headers, body) = scene.send(request(Some(&a), &path, "HEAD", &[])).await;
        assert_eq!((status, body.is_empty()), (200, true), "redirect {redirect}: the HEAD that makes the thumbnail");
        assert!(headers.get("location").is_none());
        assert_eq!(scene.work.decodes(), 1);
        let (thumb, length) = scene.files.thumb(&hash, "200x200").await.unwrap().flatten().expect("a recorded thumbnail");

        let seen = server.seen();
        let (status, headers, body) = scene.send(request(Some(&a), &path, "HEAD", &[])).await;
        assert_eq!((status, body.is_empty()), (200, true), "redirect {redirect}");
        assert!(headers.get("location").is_none(), "redirect {redirect}: no Location");
        assert_eq!(header(&headers, "content-type"), Some("image/webp"));
        assert_eq!(header(&headers, "content-length"), Some(length.to_string().as_str()));
        assert_eq!(etag_of(&headers), thumb);
        assert_eq!(header(&headers, "cache-control"), Some("private, no-cache"));
        assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
        assert_eq!(header(&headers, "content-security-policy"), Some(CSP));
        assert_eq!(header(&headers, "content-disposition"), Some("inline; filename=\"thumb.webp\""));
        assert_eq!(server.seen(), seen, "redirect {redirect}: a HEAD of a made thumbnail sends no S3 request");
        assert_eq!(scene.work.decodes(), 1);
    }
}

/// The copy of the source runs before the decode permit: a stalled S3 GET of one source holds no permit, so two other
/// thumbnails get the two permits with no wait.
#[tokio::test]
async fn a_stalled_source_copy_holds_no_decode_permit() {
    let server = s3_server().await;
    let scene = Scene::start_s3(FileSettings::default(), &server, false, S3Limits::default()).await;
    let (a_id, a) = scene.member().await;
    let mut ids = Vec::new();
    for width in [1000, 1001, 1002] {
        let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(width, 500)).await;
        ids.push(id);
    }
    let stalled = server.hold("GET");
    let decode = scene.work.hold_decode();
    let mut waits = scene.work.permit_waits();
    let mut flight = Flight::new();
    flight.start(&scene, "stalled", &a, &ids[0], "200x200");
    flight.until("the stalled copy of the source", stalled.reached()).await;
    flight.start(&scene, "held", &a, &ids[1], "200x200");
    flight.until("the held decode", decode.reached()).await;

    flight.start(&scene, "third", &a, &ids[2], "200x200");
    let (tag, (status, _, body)) = guard("the third request", async {
        tokio::select! {
            answer = flight.answer() => answer,
            _ = waits.wait_for(|count| *count >= 1) => panic!("the third request waited for a permit: the stalled copy holds one"),
        }
    })
    .await;
    assert_eq!((tag, status), ("third", 200), "{}", json_of(&body));
    assert_eq!(*waits.borrow(), 0);

    decode.release();
    stalled.release();
    for _ in 0..2 {
        let (tag, (status, _, body)) = flight.answer().await;
        assert_eq!(status, 200, "{tag}: {}", json_of(&body));
    }
    assert_eq!(scene.work.decodes(), 3);
}

/// At most `THUMB_COPIES` source copies run at one time (the temp disk is bounded): with four copies held at the S3
/// server, a fifth request waits for a copy permit and sends no GET.
#[tokio::test]
async fn at_most_four_source_copies() {
    let server = s3_server().await;
    let scene = Scene::start_s3(FileSettings::default(), &server, false, S3Limits::default()).await;
    let (a_id, a) = scene.member().await;
    let mut ids = Vec::new();
    for width in [1000, 1001, 1002, 1003, 1004] {
        let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(width, 500)).await;
        ids.push(id);
    }
    assert_eq!(THUMB_COPIES, 4);
    let holds: Vec<_> = (0..THUMB_COPIES).map(|_| server.hold("GET")).collect();
    let mut copy_waits = scene.work.copy_waits();
    let mut flight = Flight::new();
    for (id, hold) in ids.iter().zip(&holds) {
        flight.start(&scene, "copy", &a, id, "200x200");
        flight.until("a held copy of a source", hold.reached()).await;
    }
    flight.start(&scene, "fifth", &a, &ids[4], "200x200");
    flight.until("the wait of the fifth request for a copy permit", copy_waits.wait_for(|count| *count >= 1)).await.unwrap();
    assert_eq!(server.count("GET"), THUMB_COPIES, "the fifth request sent a GET");

    drop(holds);
    for _ in 0..=THUMB_COPIES {
        let (tag, (status, _, body)) = flight.answer().await;
        assert_eq!(status, 200, "{tag}: {}", json_of(&body));
    }
    assert_eq!(scene.work.decodes(), THUMB_COPIES + 1);
}

/// The store of the WebP runs while the request still counts in `THUMB_WAITING`: no encoded thumbnail is held outside
/// that bound.
#[tokio::test]
async fn the_put_of_a_thumbnail_counts_in_the_bound() {
    let server = s3_server().await;
    let scene = Scene::start_s3(FileSettings::default(), &server, false, S3Limits::default()).await;
    let (a_id, a) = scene.member().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;
    let put = server.hold("PUT");
    let mut flight = Flight::new();
    flight.start(&scene, "put", &a, &id, "200x200");
    flight.until("the PUT of the thumbnail", put.reached()).await;
    assert_eq!(scene.work.waiting_now(), 1, "the request with the encoded thumbnail does not count");

    put.release();
    let (_, (status, _, body)) = flight.answer().await;
    assert_eq!(status, 200, "{}", json_of(&body));
    assert_eq!(scene.work.waiting_now(), 0);
}

#[tokio::test]
async fn the_orientation() {
    let (scene, (a_id, a), _) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "turned.jpg", "image/jpeg", &turned_jpeg()).await;
    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "800x0").await;
    assert_eq!(status, 200, "{}", json_of(&body));
    assert_eq!(webp_size(&body), (20, 40));
}

#[tokio::test]
async fn a_thumbnail_goes_with_its_file() {
    let (scene, (a_id, a), _) = start().await;
    let (id, note) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    let mut thumbs = Vec::new();
    for size in ["200x200", "800x0"] {
        let (status, headers, _) = get_thumb(&scene, Some(&a), &id, size).await;
        assert_eq!(status, 200);
        thumbs.push((size, etag_of(&headers)));
    }

    // The twin: while the file lives, a sweep keeps the thumbnails.
    scene.files.sweep().await.unwrap();
    for (size, thumb) in &thumbs {
        assert!(scene.files.store().exists(thumb).await.unwrap(), "the sweep kept the blob of {size}");
        assert!(scene.files.thumb(&hash, size).await.unwrap().is_some());
    }

    scene.delete_note(&a_id, &ferrobase_data::RowId::from(note));
    let retention = FileSettings::default().limits().unattached;
    scene.auth.clock().advance(retention + Duration::from_secs(1));
    scene.files.trim().await.unwrap();
    assert_eq!(scene.file_rows(), 0, "the file is gone");
    for (size, thumb) in &thumbs {
        assert_eq!(scene.files.thumb(&hash, size).await.unwrap(), None, "the row of {size} went");
        assert!(!scene.files.store().exists(thumb).await.unwrap(), "the blob of {size} went");
    }
}

/// A fault of the store is a 500 and is not recorded as a bad image; the next request makes the thumbnail.
#[tokio::test]
async fn a_store_fault_is_not_recorded() {
    let server = s3_server().await;
    let scene = Scene::start_s3(FileSettings::default(), &server, false, S3Limits::default()).await;
    let (a_id, a) = scene.member().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;

    server.fail_next("GET", 500, 1, "marker");
    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!((status, code(&json_of(&body))), (500, "server_error"));
    assert_eq!(scene.files.thumb(&hash, "200x200").await.unwrap(), None, "a store fault records nothing");

    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!(status, 200, "{}", json_of(&body));
    assert_eq!(webp_size(&body), (200, 200));
}

/// A blob that is gone under its row is a 500 and is not recorded.
#[tokio::test]
async fn a_missing_blob_is_not_recorded() {
    let (scene, (a_id, a), _) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    assert!(scene.files.store().delete(&hash).await.unwrap());

    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!((status, code(&json_of(&body))), (500, "server_error"));
    assert_eq!(scene.files.thumb(&hash, "200x200").await.unwrap(), None, "a missing blob records nothing");
    assert_eq!(scene.work.decodes(), 0);
}

/// A failed decode is one `warn` line with the first 12 characters of the hash, and no byte of the image.
#[tokio::test]
async fn a_failed_decode_is_logged_without_the_image() {
    ferrobase_testlog::keep_call_sites_open();
    let (scene, (a_id, a), _) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "bomb.png", "image/png", &bomb_png()).await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    let capture = Capturing::start();
    let (status, _, _) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!(status, 415);
    let events = capture.named("thumb_failed");
    assert_eq!(events.len(), 1, "{:?}", capture.all());
    let event = &events[0];
    assert_eq!(event.level, tracing::Level::WARN);
    assert_eq!(event.field("hash"), Some(&hash[..12]));
    assert_eq!(event.field("size"), Some("200x200"));
    assert_eq!(event.field("error"), Some("the image has more than 50 000 000 pixels"));
}

/// Three requests for one thumbnail while both permits are busy: one deadline from the start of each covers the wait for
/// the key and the wait for the permit, so one move of the clock answers all three.
#[tokio::test]
async fn one_deadline_for_all_waiters() {
    let (scene, (a_id, a), _) = start().await;
    let mut ids = Vec::new();
    for width in [1000, 1001, 1002] {
        let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(width, 500)).await;
        ids.push(id);
    }
    let (first_hold, second_hold) = (scene.work.hold_decode(), scene.work.hold_decode());
    let (mut permit_waits, mut key_waits) = (scene.work.permit_waits(), scene.work.key_waits());
    let mut flight = Flight::new();
    flight.start(&scene, "first", &a, &ids[0], "200x200");
    flight.start(&scene, "second", &a, &ids[1], "200x200");
    flight.until("the first decode", first_hold.reached()).await;
    flight.until("the second decode", second_hold.reached()).await;
    for tag in ["r1", "r2", "r3"] {
        flight.start(&scene, tag, &a, &ids[2], "200x200");
    }
    flight.until("the wait for a permit", permit_waits.wait_for(|count| *count >= 1)).await.unwrap();
    flight.until("the waits for the key", key_waits.wait_for(|count| *count >= 2)).await.unwrap();

    scene.auth.clock().advance(THUMB_WAIT);
    for _ in 0..3 {
        let (tag, (status, headers, body)) = flight.answer().await;
        assert_eq!((status, code(&json_of(&body))), (503, "server_busy"), "{tag}");
        assert_eq!(header(&headers, "retry-after"), Some("1"));
    }
    first_hold.release();
    second_hold.release();
}

/// More than `THUMB_WAITING` requests that make or wait for a thumbnail: the one over the limit answers 503 at once. The
/// two requests in their decode count too.
#[tokio::test]
async fn the_wait_is_bounded_in_count() {
    let (scene, (a_id, a), _) = start().await;
    let mut ids = Vec::new();
    for width in [1000, 1001, 1002] {
        let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(width, 500)).await;
        ids.push(id);
    }
    let (first_hold, second_hold) = (scene.work.hold_decode(), scene.work.hold_decode());
    let (mut permit_waits, mut key_waits) = (scene.work.permit_waits(), scene.work.key_waits());
    let mut flight = Flight::new();
    flight.start(&scene, "first", &a, &ids[0], "200x200");
    flight.start(&scene, "second", &a, &ids[1], "200x200");
    flight.until("the first decode", first_hold.reached()).await;
    flight.until("the second decode", second_hold.reached()).await;
    let waiters = THUMB_WAITING - 2;
    for _ in 0..waiters {
        flight.start(&scene, "waiter", &a, &ids[2], "200x200");
    }
    let others = u64::try_from(waiters).unwrap() - 1;
    flight.until("the wait for a permit", permit_waits.wait_for(|count| *count >= 1)).await.unwrap();
    flight.until("the waits for the key", key_waits.wait_for(|count| *count >= others)).await.unwrap();
    assert_eq!(scene.work.waiting_now(), THUMB_WAITING);

    flight.start(&scene, "over", &a, &ids[2], "200x200");
    let (tag, (status, headers, body)) = flight.answer().await;
    assert_eq!((tag, status, code(&json_of(&body))), ("over", 503, "server_busy"));
    assert_eq!(header(&headers, "retry-after"), Some("1"));

    scene.auth.clock().advance(THUMB_WAIT);
    for _ in 0..waiters {
        let (tag, (status, _, _)) = flight.answer().await;
        assert_eq!((tag, status), ("waiter", 503));
    }
    first_hold.release();
    second_hold.release();
}

/// A panic of the decoder is a property of the bytes: it is recorded, and the image is not decoded again.
#[tokio::test]
async fn a_decoder_panic_is_recorded() {
    ferrobase_testlog::keep_call_sites_open();
    let (scene, (a_id, a), _) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(1000, 500)).await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    let capture = Capturing::start();
    scene.work.panic_next_decode();
    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!((status, code(&json_of(&body))), (415, "thumb_unsupported"));
    assert_eq!(scene.work.decodes(), 1);
    assert_eq!(scene.files.thumb(&hash, "200x200").await.unwrap(), Some(None));
    assert_eq!(capture.named("thumb_failed").len(), 1);

    let (status, _, _) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!(status, 415);
    assert_eq!(scene.work.decodes(), 1, "the image is not decoded again");
}

#[tokio::test]
async fn a_field_with_no_sizes_has_no_thumbnail() {
    let (scene, (a_id, a), _) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "doc", "wide.png", "image/png", &png_bytes(300, 300)).await;
    let (status, _, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
    assert_eq!((status, code(&json_of(&body))), (404, "not_found"));
    assert_eq!(scene.work.decodes(), 0);
}

#[tokio::test]
async fn a_head_with_no_access_starts_no_decode() {
    let (scene, (a_id, a), (_, b)) = start().await;
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "wide.png", "image/png", &png_bytes(300, 300)).await;
    let path = format!("/api/files/{id}/thumb/200x200");
    for token in [Some(b.as_str()), None] {
        let (status, _, body) = scene.send(request(token, &path, "HEAD", &[])).await;
        assert_eq!((status, body.is_empty()), (404, true));
    }
    assert_eq!(scene.work.decodes(), 0);
    // The twin: the owner's HEAD makes the thumbnail.
    let (status, _, _) = scene.send(request(Some(&a), &path, "HEAD", &[])).await;
    assert_eq!(status, 200);
    assert_eq!(scene.work.decodes(), 1);
}

/// A source over the limit of the decode is recorded by its row, with no read of its bytes.
#[tokio::test]
async fn a_source_over_the_limit_is_recorded() {
    let (scene, (a_id, a), _) = start().await;
    let mut big = png_bytes(10, 10);
    big.resize(64 * 1024 * 1024 + 1, 0);
    let (id, _) = upload_attached(&scene, &a_id, &a, "pic", "big.png", "image/png", &big).await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    for _ in 0..2 {
        let (status, _, body) = get_thumb(&scene, Some(&a), &id, "200x200").await;
        assert_eq!((status, code(&json_of(&body))), (415, "thumb_unsupported"));
    }
    assert_eq!(scene.files.thumb(&hash, "200x200").await.unwrap(), Some(None));
    assert_eq!(scene.work.decodes(), 0, "no decode of a source over the limit");
}
