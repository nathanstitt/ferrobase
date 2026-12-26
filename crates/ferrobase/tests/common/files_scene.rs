//! The scene of the file route tests (part 1e-2): a `TestAuth` with the schema `SCHEMA`, a `Files` service at
//! `<data>/files` with the file-URL key of the master key, and the file router.
//!
//! The clock of the router is a wrapper of the clock of the auth service that tells each wait it is given, so that a test
//! moves the clock only after the upload waits for its next frame (an event, never a poll or a sleep).
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use bytes::Bytes;
use ferrobase::file_settings::FileSettings;
use ferrobase::files_http::{FileService, MasterFileKey, router};
use ferrobase::routes_http::{AuthRouteCaller, RouteCaller};
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use ferrobase_data::files::{BlobStore, Files};
use ferrobase_data::scalar::test_user;
use ferrobase_data::{Clock, CollectionName, Op, Row, RowId, Value as Cell, test_id};
use ferrobase_s3::test_server::S3Server;
use ferrobase_s3::{S3Blobs, S3Config, S3Error, S3Limits, S3Secret};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};
use zeroize::Zeroizing;

/// The schema of the file tests: format 7, a package `app` with the collections `notes` and `private_notes`.
pub const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": false },
                "doc": { "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] },
                "pic": { "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": ["200x200", "800x0"],
                         "read": { "owner": { "_eq": { "_user": "id" } } } },
                "photo": { "type": "file", "required": false, "public": true, "maxBytes": null, "types": [], "thumbs": ["64x64"] },
                "secret": {
                    "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [],
                    "read": { "owner": { "_eq": { "_user": "id" } } }
                }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "private_notes": {
            "fields": {
                "owner": { "type": "text", "required": false },
                "doc": { "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] }
            },
            "indexes": [],
            "rules": { "read": { "owner": { "_eq": { "_user": "id" } } }, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The wait of the upload for its next frame: the time between the wait and its end.
pub const IDLE_MS: i64 = 30_000;

/// The chunks that a held upload sends: more than the 4 that the channel of the service holds.
const HELD_CHUNKS: usize = 5;

/// The clock of the auth service that tells, for each wait it is given, the length of the wait.
struct WatchedClock {
    inner: ferrobase_sync::test_support::TestClock,
    waits: mpsc::UnboundedSender<i64>,
}

impl Clock for WatchedClock {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        // The receiver is gone only when the scene is dropped.
        let _ = self.waits.send(at_ms - self.inner.now_ms());
        self.inner.sleep_until(at_ms)
    }
}

pub struct Scene {
    pub auth: TestAuth,
    pub files: Arc<Files>,
    /// The thumbnail work of the scene's router: its counters and holds.
    pub work: Arc<ferrobase::thumbs_http::ThumbWork>,
    pub router: Router,
    /// The service of the scene's router, for the file paths of the v1 data API.
    service: Arc<FileService>,
    waits: Mutex<mpsc::UnboundedReceiver<i64>>,
    settings: FileSettings,
    clock: Arc<dyn Clock>,
    notes: AtomicU32,
    s3_secret: Option<Arc<SceneSecret>>,
}

/// The access key id of the S3 server of the scene.
pub const S3_KEY: &str = "AKIASCENEKEYID";
/// The secret key of the S3 server of the scene.
pub const S3_SECRET: &str = "scene-secret-of-the-s3-server";
/// The bucket of the S3 server of the scene.
pub const S3_BUCKET: &str = "scene-bucket";
/// The region of the S3 server of the scene.
pub const S3_REGION: &str = "eu-test-1";

/// An S3 server for `Scene::start_s3`, which gives it the clock of the scene (`S3Server::set_clock`).
pub async fn s3_server() -> S3Server {
    S3Server::start(Arc::new(ferrobase_data::TestClock::at(0)), S3_BUCKET, S3_REGION, S3_KEY, S3_SECRET).await
}

/// The secret of the S3 store of a scene: a test changes it, and the generation changes with it.
struct SceneSecret(std::sync::Mutex<(u64, Option<String>)>);

impl S3Secret for SceneSecret {
    fn generation(&self) -> u64 {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).1.clone().map(Zeroizing::new))
    }
}

/// Waits for `future`; a future that does not end in `HANG_GUARD` fails the test.
pub async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

/// An upload that a test holds open: its body is a channel that the test fills.
pub struct Held {
    sender: mpsc::Sender<Result<Bytes, io::Error>>,
    answer: tokio::task::JoinHandle<(u16, HeaderMap, Bytes)>,
}

impl Held {
    /// Cuts the body with a read error, as a client that goes away, and gives the answer.
    ///
    /// The cut is an explicit `Err` and not a dropped sender: in this harness (`oneshot` with a channel body) a dropped
    /// sender is a clean end of the body, which is a whole upload. A real connection that drops gives a read error from
    /// hyper, and that is what the `Err` stands for.
    pub async fn cut(self) -> (u16, Value) {
        let (status, _, bytes) = self.cut_full().await;
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// [`Held::cut`] with the headers and the raw body.
    pub async fn cut_full(self) -> (u16, HeaderMap, Bytes) {
        let _ = self.sender.send(Err(io::Error::other("the client went away"))).await;
        guard("the held upload", self.answer).await.unwrap()
    }

    /// Ends the body clean (the whole upload) and gives the answer.
    pub async fn finish(self) -> (u16, Value) {
        drop(self.sender);
        let (status, _, bytes) = guard("the held upload", self.answer).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// [`Held::answer`] with the headers and the raw body.
    pub async fn answer_full(self) -> (u16, HeaderMap, Bytes) {
        guard("the held upload", self.answer).await.unwrap()
    }

    /// Drops the request, as a client that closes its connection does, and returns when its handler is gone.
    pub async fn abort(self) {
        self.answer.abort();
        let _ = guard("the dropped upload", self.answer).await;
    }

    /// Gives the answer of the upload that the test did not end by itself (an idle upload).
    pub async fn answer(self) -> (u16, Value) {
        let (status, _, bytes) = guard("the held upload", self.answer).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
}

impl Scene {
    pub async fn start(settings: FileSettings) -> Scene {
        Scene::start_with_store(settings, |_root| None).await
    }

    /// The scene with the store that `make_store` gives for the files root (`None`: the local store).
    pub async fn start_with_store(
        settings: FileSettings,
        make_store: impl FnOnce(&std::path::Path) -> Option<Arc<dyn BlobStore>>,
    ) -> Scene {
        let auth = TestAuth::start(SettingsPatch::default().app_schema(SCHEMA)).await;
        let root = auth.data_dir().join("files");
        let key = Arc::new(MasterFileKey::of(auth.auth()));
        let mut opened = Files::open(&root, auth.database().clone(), key, settings.limits(), auth.auth().settings().public_origin())
            .unwrap_or_else(|error| panic!("the files service does not open: {error}"))
            .with_upload_slots(settings.uploads);
        if let Some(store) = make_store(&root) {
            opened = opened.with_store(store);
        }
        let files = Arc::new(opened);
        let (waits_in, waits) = mpsc::unbounded_channel();
        let clock: Arc<dyn Clock> = Arc::new(WatchedClock { inner: auth.clock().clone(), waits: waits_in });
        let current = files.clone();
        let service = Arc::new(FileService::new(
            Box::new(move || Some(current.clone())),
            Arc::new(AuthRouteCaller::of(auth.auth())),
            &settings,
            clock.clone(),
        ));
        Scene {
            auth,
            files,
            work: service.thumb_work().clone(),
            router: router(service.clone()),
            service,
            waits: Mutex::new(waits),
            settings,
            clock,
            notes: AtomicU32::new(1),
            s3_secret: None,
        }
    }

    /// The scene with an `S3Blobs` on `server` (the scene's test clock, `limits`, a test secret that `set_s3_secret`
    /// changes) as the store, and the redirect on or off. `server` comes from [`s3_server`].
    pub async fn start_s3(settings: FileSettings, server: &S3Server, redirect: bool, limits: S3Limits) -> Scene {
        let auth = TestAuth::start(SettingsPatch::default().app_schema(SCHEMA)).await;
        let clock_of_scene: Arc<dyn Clock> = Arc::new(auth.clock().clone());
        let endpoint = server.endpoint();
        server.set_clock(clock_of_scene.clone());
        let config = S3Config::new(&endpoint, S3_REGION, S3_BUCKET, "", true, S3_KEY).expect("a config");
        let secret = Arc::new(SceneSecret(std::sync::Mutex::new((0, Some(S3_SECRET.to_string())))));
        let store = S3Blobs::new(config, secret.clone(), clock_of_scene).expect("a store").with_limits(limits);
        let root = auth.data_dir().join("files");
        let key = Arc::new(MasterFileKey::of(auth.auth()));
        let files = Arc::new(
            Files::open(&root, auth.database().clone(), key, settings.limits(), auth.auth().settings().public_origin())
                .unwrap_or_else(|error| panic!("the files service does not open: {error}"))
                .with_upload_slots(settings.uploads)
                .with_store(Arc::new(store)),
        );
        let (waits_in, waits) = mpsc::unbounded_channel();
        let clock: Arc<dyn Clock> = Arc::new(WatchedClock { inner: auth.clock().clone(), waits: waits_in });
        let current = files.clone();
        let service = Arc::new(
            FileService::new(Box::new(move || Some(current.clone())), Arc::new(AuthRouteCaller::of(auth.auth())), &settings, clock.clone())
                .with_redirect(redirect),
        );
        Scene {
            auth,
            files,
            work: service.thumb_work().clone(),
            router: router(service.clone()),
            service,
            waits: Mutex::new(waits),
            settings,
            clock,
            notes: AtomicU32::new(1),
            s3_secret: Some(secret),
        }
    }

    /// Sets the secret of the scene's S3 store (`None` removes it) with a new generation.
    pub fn set_s3_secret(&self, secret: Option<&str>) {
        let held = self.s3_secret.as_ref().expect("a scene with an S3 store");
        let mut state = held.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *state = (state.0 + 1, secret.map(str::to_string));
    }

    /// The thumbnail service of server code, on the work of the scene's router.
    pub fn app_thumbs(&self) -> Arc<dyn ferrobase_js::AppThumbs> {
        self.service.app_thumbs()
    }

    /// A second router over the same files and clock, with another caller source and rule of plain HTTP.
    pub fn router_with(&self, caller: Arc<dyn RouteCaller>, plain_http: PlainHttpPeers) -> Router {
        let current = self.files.clone();
        let service = FileService::new(Box::new(move || Some(current.clone())), caller, &self.settings, self.clock.clone())
            .with_plain_http(plain_http);
        router(Arc::new(service))
    }

    /// The router of the v1 data API over the scene's file service, with no backend and the limit numbers `limits`.
    pub fn v1_router(&self, limits: ferrobase::data_http::limit::LimitSettings) -> Router {
        let backend: ferrobase::data_http::BackendSource = Arc::new(|| None);
        let api = ferrobase::data_http::DataApi::new(backend, self.caller(), PlainHttpPeers::loopback_only(), self.clock.clone())
            .with_limits(limits)
            .with_files(self.service.clone());
        ferrobase::data_http::router(Arc::new(api))
    }

    /// The caller source of the auth service.
    pub fn caller(&self) -> Arc<AuthRouteCaller> {
        Arc::new(AuthRouteCaller::of(self.auth.auth()))
    }

    /// One request from a loopback peer: the status, the headers and the body.
    pub async fn send(&self, request: Request<Body>) -> (u16, HeaderMap, Bytes) {
        send_to(&self.router, request).await
    }

    /// `POST /api/files` with `bytes`: the status and the JSON body.
    pub async fn upload(&self, token: &str, name: &str, content_type: &str, bytes: &[u8]) -> (u16, Value) {
        let request = Request::builder()
            .method("POST")
            .uri("/api/files")
            .header("authorization", format!("Bearer {token}"))
            .header("x-file-name", name)
            .header("content-type", content_type)
            .body(Body::from(bytes.to_vec()))
            .unwrap();
        let (status, _, body) = self.send(request).await;
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    /// Starts an upload of `token` whose body sends `HELD_CHUNKS` chunks and then waits, and returns when the upload
    /// waits for its next frame.
    ///
    /// # Panics
    /// When the upload does not wait for a frame: it was refused (use `upload` for a refusal).
    pub async fn hold(&self, token: &str) -> Held {
        let (sender, chunks) = mpsc::channel::<Result<Bytes, io::Error>>(8);
        let stream = futures_util::stream::unfold(chunks, |mut chunks| async move { chunks.recv().await.map(|item| (item, chunks)) });
        let request = Request::builder()
            .method("POST")
            .uri("/api/files")
            .header("authorization", format!("Bearer {token}"))
            .header("x-file-name", "held.txt")
            .header("content-type", "text/plain")
            .body(Body::from_stream(stream))
            .unwrap();
        let mut waits = self.waits.lock().await;
        // The waits of the uploads that ended before this one are of no interest: each ended upload told its last wait
        // before its answer.
        while waits.try_recv().is_ok() {}
        let router = self.router.clone();
        let answer = ferrobase_log::spawn(async move { send_to(&router, request).await });
        // More chunks than the channel of the service holds (4): the upload waits for the sixth frame only after the
        // service took the first chunk, so the temp file exists and the service holds the upload when the test goes on.
        for _ in 0..HELD_CHUNKS {
            sender.send(Ok(Bytes::from_static(b"chunk"))).await.unwrap();
        }
        // One wait of the idle length before the first frame and one after each frame: the last is the wait that the
        // clock of the test ends.
        let mut seen = 0;
        while seen <= HELD_CHUNKS {
            let wait = guard("the wait of the upload for a frame", waits.recv()).await.expect("the clock lives");
            if wait == IDLE_MS {
                seen += 1;
            }
        }
        Held { sender, answer }
    }

    /// Starts a `POST /api/files/sign` of `token` whose body sends a part and then waits, and returns when the route waits
    /// for the rest of the body.
    pub async fn hold_sign(&self, token: &str) -> Held {
        let (sender, chunks) = mpsc::channel::<Result<Bytes, io::Error>>(8);
        let stream = futures_util::stream::unfold(chunks, |mut chunks| async move { chunks.recv().await.map(|item| (item, chunks)) });
        let request = Request::builder()
            .method("POST")
            .uri("/api/files/sign")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from_stream(stream))
            .unwrap();
        let mut waits = self.waits.lock().await;
        while waits.try_recv().is_ok() {}
        let router = self.router.clone();
        let answer = ferrobase_log::spawn(async move { send_to(&router, request).await });
        sender.send(Ok(Bytes::from_static(b"{\"ids\":["))).await.unwrap();
        loop {
            let wait = guard("the wait of the route for the body", waits.recv()).await.expect("the clock lives");
            if wait == IDLE_MS {
                break;
            }
        }
        Held { sender, answer }
    }

    /// The count of rows of `_files`.
    pub fn file_rows(&self) -> i64 {
        self.auth
            .database()
            .read_for_tests(|connection| connection.query_row("SELECT count(*) FROM _files", [], |row| row.get(0)))
            .unwrap_or_else(|error| panic!("{error:?}"))
    }

    /// The names of the entries of `<data>/files/tmp`.
    pub fn tmp_entries(&self) -> Vec<String> {
        let tmp = self.auth.data_dir().join("files").join("tmp");
        std::fs::read_dir(tmp)
            .unwrap_or_else(|error| panic!("the temp directory does not read: {error}"))
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// A new id of a record: fixed names in order, so no random input.
    fn next_record(&self) -> RowId {
        RowId::from(test_id(&format!("note{}", self.notes.fetch_add(1, Ordering::Relaxed))))
    }

    fn write_as(&self, user: &str, ops: Vec<Op>) {
        self.auth
            .database()
            .write(&test_user(user.to_string(), "member"), ops)
            .unwrap_or_else(|error| panic!("the write failed: {error:?}"));
    }

    fn holder_row(&self, collection: &str, id: &RowId, user: &str, field: &str, file: &str) -> Op {
        let mut row = Row::new();
        row.insert("id".into(), Cell::Text(id.to_string()));
        row.insert("owner".into(), Cell::Text(user.to_string()));
        if collection == "notes" {
            for name in ["doc", "pic", "photo", "secret"] {
                row.insert(name.into(), Cell::Null);
            }
        } else {
            row.insert("doc".into(), Cell::Null);
        }
        row.insert(field.into(), Cell::Text(file.to_string()));
        Op::Insert { collection: CollectionName::parse(&format!("demo/{collection}")).unwrap(), row }
    }

    /// Writes a note of `user` whose `field` holds `file`, as `user`; gives the id of the note.
    pub fn attach(&self, user: &str, field: &str, file: &str) -> RowId {
        let id = self.next_record();
        self.write_as(user, vec![self.holder_row("notes", &id, user, field, file)]);
        id
    }

    /// [`Scene::attach`] into the field `doc` of a record of `private_notes` (its read rule is `owner == user`).
    pub fn attach_private(&self, user: &str, file: &str) -> RowId {
        let id = self.next_record();
        self.write_as(user, vec![self.holder_row("private_notes", &id, user, "doc", file)]);
        id
    }

    /// Sets `field` of the note `note` to `file`, as `user`: the file that it held before is replaced.
    pub fn replace(&self, user: &str, note: &RowId, field: &str, file: &str) {
        let mut set = Row::new();
        set.insert(field.into(), Cell::Text(file.to_string()));
        let op = Op::Update { collection: CollectionName::parse("demo/notes").unwrap(), id: note.clone(), set };
        self.write_as(user, vec![op]);
    }

    /// Sets `field` of the note `note` to null, as `user`: the file that it held is freed.
    pub fn clear(&self, user: &str, note: &RowId, field: &str) {
        let mut set = Row::new();
        set.insert(field.into(), Cell::Null);
        let op = Op::Update { collection: CollectionName::parse("demo/notes").unwrap(), id: note.clone(), set };
        self.write_as(user, vec![op]);
    }

    /// Gives the record `note` of `private_notes` to `owner`, as `user`: its read rule stops letting `user` in.
    pub fn give_private(&self, user: &str, note: &RowId, owner: &str) {
        let mut set = Row::new();
        set.insert("owner".into(), Cell::Text(owner.to_string()));
        let op = Op::Update { collection: CollectionName::parse("demo/private_notes").unwrap(), id: note.clone(), set };
        self.write_as(user, vec![op]);
    }

    /// Deletes the note `note`, as `user`.
    pub fn delete_note(&self, user: &str, note: &RowId) {
        self.write_as(user, vec![Op::Delete { collection: CollectionName::parse("demo/notes").unwrap(), id: note.clone() }]);
    }

    /// A member with a session: the user id and the access token.
    pub async fn member(&self) -> (String, String) {
        let user = self.auth.make_user("member").await;
        let signed = self.auth.sign_in(&user).await;
        (user.id, signed.access_token)
    }
}

/// One request to `router` from a loopback peer.
pub async fn send_to(router: &Router, request: Request<Body>) -> (u16, HeaderMap, Bytes) {
    send_from(router, "127.0.0.1:5000", request).await
}

/// One request to `router` from the peer `peer`.
pub async fn send_from(router: &Router, peer: &str, mut request: Request<Body>) -> (u16, HeaderMap, Bytes) {
    request.extensions_mut().insert(axum::extract::ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    let response = guard("a request", tower::ServiceExt::oneshot(router.clone(), request)).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = guard("a body", axum::body::to_bytes(body, usize::MAX)).await.unwrap();
    (parts.status.as_u16(), parts.headers, bytes)
}

/// The error code of an answer body.
pub fn code(body: &Value) -> &str {
    body.pointer("/error/code").and_then(Value::as_str).unwrap_or_else(|| panic!("no error code in {}", json!(body)))
}
