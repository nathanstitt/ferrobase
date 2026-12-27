//! The `yjs` module of `ferrobase:server` (spec 2d section 15; plan 2d-3 Task 15, J1 to J17; rulings 29, 53, 65, 66).
//!
//! The scene is the pool of the fixture app `tests/fixtures/yjs` with a hub, its socket and the route router. A test
//! calls a route, which calls `yjs.*`; a sync client watches the document. The updates are made here by hand with fixed
//! client ids, but that of J1, which the route makes with the `yjs` npm package of `client/node_modules` (run
//! `pnpm install` in `client/`). No sleep, no poll, no bound on elapsed time.
use std::{
    future::{Future, IntoFuture},
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use ferrobase::routes_http::{CallerRefusal, RouteCaller, RouteService, RouteSettings, ShareTokens, router};
use ferrobase_data::{
    CollectionName, DbError, Extractor, RowId, TestClock,
    yjs::{BatchSource, DocTarget, DocumentId, VersionKind},
};
use ferrobase_js::{JobSettings, PoolSettings, RouteIdentity, YjsErrorCode};
use ferrobase_sync::{
    limits::YjsLimits,
    rooms::AppendOptions,
    test_support::{Client, Frame, HANG_GUARD, test_id},
    yjs_wire::{ChunkHeader, FrameKind, YjsFrame, chunk_ack_payload, read_ack, read_state_reply, ulid_bytes},
};
use ferrobase_yjs::{
    PRODUCTION_READ_LIMITS, SLICE_BYTES, YDoc, apply_with_roots, extract_text, merge_updates, scan_update, server_client_id, split_update,
};
use serde_json::{Value, json};

use crate::server_code::{self, Built};

struct TestCaller;

impl RouteCaller for TestCaller {
    fn caller<'a>(&'a self, _token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>> {
        let user = ferrobase_data::test_user(test_id("alice"), "member");
        Box::pin(async move { Ok(RouteIdentity { user, scopes: None, mark: None, session: None, recheck: None }) })
    }
}

/// A token key of a fixed text, for the share tokens.
pub(crate) struct FixedKey;

impl ferrobase_js::TokenKey for FixedKey {
    fn token_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        use sha2::Digest as _;
        let mut hash = sha2::Sha256::new();
        for part in parts {
            hash.update(u64::try_from(part.len()).unwrap().to_be_bytes());
            hash.update(part);
        }
        Ok(hash.finalize().into())
    }

    fn code_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        self.token_mac(parts)
    }
}

// The hand-made updates.

/// Where a string item goes.
#[derive(Clone, Copy)]
pub(crate) enum At {
    /// The start of the root text.
    Root(&'static str),
    /// After the item with this id.
    After(u64, u64),
}

/// One group of an update: the client, its first clock, and its string items (ASCII).
pub(crate) type Group = (u64, u64, Vec<(At, String)>);

fn var_uint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = u8::try_from(value & 0x7f).unwrap();
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn var_string(text: &str, out: &mut Vec<u8>) {
    var_uint(u64::try_from(text.len()).unwrap(), out);
    out.extend_from_slice(text.as_bytes());
}

pub(crate) fn update(groups: &[Group], deletes: &[(u64, u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(u64::try_from(groups.len()).unwrap(), &mut out);
    for (client, clock, items) in groups {
        var_uint(u64::try_from(items.len()).unwrap(), &mut out);
        var_uint(*client, &mut out);
        var_uint(*clock, &mut out);
        for (at, text) in items {
            match at {
                At::Root(name) => {
                    out.push(4);
                    var_uint(1, &mut out);
                    var_string(name, &mut out);
                }
                At::After(client, clock) => {
                    out.push(0x84);
                    var_uint(*client, &mut out);
                    var_uint(*clock, &mut out);
                }
            }
            var_string(text, &mut out);
        }
    }
    var_uint(u64::try_from(deletes.len()).unwrap(), &mut out);
    for (client, clock, length) in deletes {
        var_uint(*client, &mut out);
        var_uint(1, &mut out);
        var_uint(*clock, &mut out);
        var_uint(*length, &mut out);
    }
    out
}

/// One string item of `client` at `clock`.
pub(crate) fn item(client: u64, clock: u64, at: At, text: &str) -> Vec<u8> {
    update(&[(client, clock, vec![(at, text.to_string())])], &[])
}

/// An item at the start of the root `t`.
pub(crate) fn first(client: u64, text: &str) -> Vec<u8> {
    item(client, 0, At::Root("t"), text)
}

/// About 1 MiB: 40 clients of 8 items of 3,200 letters each, in the root `t`. The wire has the higher client first, and
/// each item of a client above 100 that starts a run has its origin in the client 100 below, so an origin crosses the
/// slices in wire order.
pub(crate) fn large(crossing: bool) -> Vec<u8> {
    let text = "a".repeat(3_200);
    let groups: Vec<Group> = (0..40u64)
        .rev()
        .map(|k| {
            let client = 100 + k;
            let items = (0..8u64)
                .map(|n| {
                    let at = match n {
                        0 if crossing && k > 0 => At::After(client - 1, 0),
                        0 => At::Root("t"),
                        n => At::After(client, n * 3_200 - 1),
                    };
                    (at, text.clone())
                })
                .collect();
            (client, 0, items)
        })
        .collect();
    update(&groups, &[])
}

/// The text of the root `root` after `updates`, none of which may leave pending content.
pub(crate) fn text_of(updates: &[Vec<u8>], root: &str) -> String {
    let doc = YDoc::new(1);
    for update in updates {
        let scanned = doc.scan(update).unwrap();
        assert!(!apply_with_roots(&doc, &scanned).unwrap().pending, "pending content");
    }
    extract_text(&doc, &Extractor::parse(&format!("text:{root}")).unwrap()).unwrap()
}

/// The clients of the blocks of `update`.
pub(crate) fn clients_of(update: &[u8]) -> Vec<u64> {
    scan_update(update, &PRODUCTION_READ_LIMITS).unwrap().groups.iter().map(|group| group.0).collect()
}

// The scene.

struct Scene {
    built: Built,
    base: String,
    client: reqwest::Client,
}

async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

/// The name of the document of the row `name`.
fn document_of(name: &str) -> String {
    test_id(&format!("b{name}"))
}

fn target(name: &str) -> DocTarget {
    DocTarget { collection: CollectionName::parse("notes/docs").unwrap(), record: RowId::from(test_id(name)), field: "body".into() }
}

/// A scene with the documents `d1` (of alice) and `d2` (of bob) and the share row `s1`.
async fn scene() -> Scene {
    let pool = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 2,
        route_calls: 4,
        after_calls: 4,
        ..PoolSettings::default()
    };
    let jobs = JobSettings::for_pool(&pool);
    // The schema of the app: the collections of `notes` and of `other`.
    let app = server_code::fixture_copy_of(&server_code::fixture_dir("yjs"));
    let bundle = server_code::built_bundle(app.path()).await;
    let notes = server_code::compiled_schema(app.path()).await;
    let script = ferrobase_build::build_schema_bundle(app.path(), "other").await.unwrap();
    let other = ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&script, ferrobase_js::LOAD_LIMIT));
    let other = other.await.unwrap().unwrap();
    let built = server_code::start_built_of(app, &[("notes", &notes), ("other", &other)], bundle, pool, jobs).await;
    ferrobase::yjs_service::attach(&built.pool, &built.server.hub, &built.server.database);
    let key = Arc::new(FixedKey);
    built.pool.attach_token_key(key.clone());
    built.server.hub.attach_share_verifier(Arc::new(ShareTokens::with_key(key, built.clock.clone())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let current = built.pool.clone();
    let mut settings = RouteSettings::standard(Duration::from_secs(60));
    settings.body_limit = 8 * 1_048_576;
    let service = Arc::new(RouteService::new(
        Box::new(move || Some(current.clone())),
        Arc::new(TestCaller),
        settings,
        base.clone(),
        built.clock.clone(),
    ));
    let app = router(service).into_make_service_with_connect_info::<SocketAddr>();
    ferrobase_log::spawn(axum::serve(ferrobase_sync::server::listener(listener), app).into_future());
    let scene = Scene { built, base, client: ferrobase_client_tls::builder().unwrap().build().unwrap() };
    let rows: Vec<Value> = [("d1", "alice"), ("d2", "bob")]
        .iter()
        .map(|(name, owner)| json!({"op": "insert", "collection": "notes/docs", "row": {"id": test_id(name), "body": document_of(name), "owner": test_id(owner)}}))
        .chain([json!({"op": "insert", "collection": "notes/shares", "row": {"id": test_id("s1"), "doc": test_id("d1")}})])
        .collect();
    scene.write(Value::Array(rows)).await;
    scene
}

/// The request of a route of `package` with `query` and the body `body`.
fn request(
    client: &reqwest::Client,
    base: &str,
    package: &str,
    query: &[(&str, &str)],
    body: Vec<u8>,
) -> impl Future<Output = Value> + Send + use<> {
    // Each name and value of a test is letters, digits, `/`, `-`, `_` or a space.
    let query: Vec<String> = query.iter().map(|(name, value)| format!("{name}={}", value.replace(' ', "%20"))).collect();
    let url = format!("{base}/api/{package}/yjs?{}", query.join("&"));
    let sent = client.post(url).bearer_auth("t-alice").body(body).send();
    async move {
        let response = guard("a route", sent).await.unwrap();
        let status = response.status().as_u16();
        let text = guard("a body", response.text()).await.unwrap();
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    }
}

fn code_of(answer: &Value) -> &str {
    answer["error"]["code"].as_str().unwrap_or_else(|| panic!("no error in {answer}"))
}

fn ok_of(answer: Value) -> Value {
    assert!(answer.get("error").is_none(), "{answer}");
    answer["ok"].clone()
}

impl Scene {
    async fn write(&self, ops: Value) -> u64 {
        let seq = self.built.server.write_full(ops).unwrap();
        self.built.server.hub.rooms().until("the recheck of the commit", |rooms| rooms.rechecked_through() >= seq).await;
        seq
    }

    /// `op` on the document of the row `name`, as the route of `notes`.
    fn call(&self, op: &str, name: &str, more: &[(&str, &str)], body: Vec<u8>) -> impl Future<Output = Value> + Send + use<> {
        let id = test_id(name);
        let mut query = vec![("op", op), ("id", id.as_str())];
        query.extend_from_slice(more);
        request(&self.client, &self.base, "notes", &query, body)
    }

    async fn apply(&self, name: &str, more: &[(&str, &str)], body: Vec<u8>) -> Value {
        self.call("apply", name, more, body).await
    }

    /// Server code with full authority appends `update` to the document of `name`.
    async fn seed(&self, name: &str, update: Vec<u8>) {
        let options = AppendOptions { expect_seq: None, version_label: None, check_server_id: false, source: BatchSource::Server };
        self.built.server.hub.rooms().server_append(&target(name), update, options).await.unwrap();
    }

    fn loaded(&self, name: &str) -> ferrobase_data::yjs::Loaded {
        self.built.server.database.yjs_load(&DocumentId::from(document_of(name))).unwrap()
    }

    fn seq(&self, name: &str) -> u64 {
        self.loaded(name).seq
    }

    /// The committed state of the document of `name`.
    fn stored(&self, name: &str) -> YDoc {
        let loaded = self.loaded(name);
        let log: Vec<Vec<u8>> = loaded.log.into_iter().map(|(_, data)| data).collect();
        YDoc::load(1, loaded.checkpoint.as_deref(), &log).unwrap()
    }

    fn text(&self, name: &str, root: &str) -> String {
        extract_text(&self.stored(name), &Extractor::parse(&format!("text:{root}")).unwrap()).unwrap()
    }

    /// The update rows of the document of `name`, in order.
    fn rows(&self, name: &str) -> Vec<Vec<u8>> {
        self.loaded(name).log.into_iter().map(|(_, data)| data).collect()
    }

    fn versions(&self, name: &str) -> Vec<(VersionKind, Option<String>)> {
        let versions = self.built.server.database.yjs_versions(&DocumentId::from(document_of(name))).unwrap();
        versions.into_iter().map(|version| (version.kind, version.label)).collect()
    }

    /// The rows of `notes_notes` with the title `title`.
    fn titled(&self, title: &str) -> i64 {
        let title = title.to_string();
        self.built
            .server
            .database
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM notes_notes WHERE title = ?1", [title], |row| row.get(0)))
            .unwrap()
    }

    fn server_id(&self) -> u64 {
        server_client_id(self.built.server.database.database_id().unwrap())
    }

    /// A client of alice with the document of `name` open, and the state that it got.
    async fn open(&self, name: &str) -> Watcher {
        watch(&self.built, &document_of(name)).await
    }
}

/// A client of alice with the document `document` open, and the state that it got.
pub(crate) async fn watch(built: &Built, document: &str) -> Watcher {
    let client = Client::connect(built.server.port, &test_id("alice")).await;
    let mut watcher = Watcher {
        client,
        clock: built.clock.clone(),
        document: ulid_bytes(&DocumentId::from(document.to_string())).unwrap(),
        sent: 0,
        updates: Vec::new(),
    };
    watcher.send(FrameKind::StateRequest, 0, vec![0]).await;
    let reply = watcher.next().await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    watcher.updates.push(read_state_reply(&reply.payload).unwrap().diff.to_vec());
    watcher
}

/// A sync client of one document; `updates` is all that it got, in order.
pub(crate) struct Watcher {
    client: Client,
    clock: Arc<TestClock>,
    document: [u8; 16],
    sent: u64,
    updates: Vec<Vec<u8>>,
}

impl Watcher {
    async fn send(&mut self, kind: FrameKind, seq: u64, payload: Vec<u8>) {
        let frame = YjsFrame { kind, document: self.document, seq, payload: Bytes::from(payload) };
        self.client.send_yjs(&frame).await;
    }

    /// The next binary frame, with the chunks of a transfer put together; the JSON frames are skipped.
    pub(crate) async fn next(&mut self) -> YjsFrame {
        let mut parts = Vec::new();
        loop {
            let Frame::Binary(frame) = self.client.next_frame().await else { continue };
            if frame.kind != FrameKind::Chunk {
                return frame;
            }
            let (header, data) = ChunkHeader::read(&frame.payload).unwrap();
            parts.extend_from_slice(data);
            self.send(FrameKind::ChunkAck, frame.seq, chunk_ack_payload(header.transfer, header.index).to_vec()).await;
            if header.index + 1 == header.count {
                return YjsFrame { kind: header.inner, document: frame.document, seq: frame.seq, payload: Bytes::from(parts) };
            }
        }
    }

    /// Sends `update` and returns after the room handled it (a probe that the room answers behind it). The frames that
    /// came before the answer of the probe are kept. Then the batch window passes, so the batch of this update closes.
    async fn push(&mut self, update: Vec<u8>) {
        self.sent += 1;
        self.send(FrameKind::Update, self.sent, update).await;
        self.send(FrameKind::ChunkAck, 0, chunk_ack_payload(0, 0).to_vec()).await;
        loop {
            let frame = self.next().await;
            match frame.kind {
                FrameKind::Error if frame.seq == 0 => {
                    self.clock.advance(YjsLimits::default().batch_window);
                    return;
                }
                FrameKind::Update => self.updates.push(frame.payload.to_vec()),
                _ => panic!("{frame:?}"),
            }
        }
    }

    /// Reads until `count` more updates and, when `ack`, the ack of the last update that this client sent.
    pub(crate) async fn expect(&mut self, count: usize, mut ack: bool) {
        let want = self.updates.len() + count;
        while ack || self.updates.len() < want {
            let frame = self.next().await;
            match frame.kind {
                FrameKind::Update => self.updates.push(frame.payload.to_vec()),
                FrameKind::Ack if ack => {
                    assert_eq!(frame.seq, self.sent);
                    read_ack(&frame.payload).unwrap();
                    ack = false;
                }
                _ => panic!("{frame:?}"),
            }
        }
    }

    pub(crate) fn text(&self, root: &str) -> String {
        text_of(&self.updates, root)
    }
}

/// J1.
#[tokio::test]
async fn state_and_apply_from_a_route() {
    let scene = scene().await;
    scene.seed("d1", first(7, "hello")).await;
    let mut watcher = scene.open("d1").await;
    let state = ok_of(scene.call("state", "d1", &[], Vec::new()).await);
    let bytes: Vec<u8> = serde_json::from_value(state["state"].clone()).unwrap();
    assert_eq!((state["seq"].as_u64(), text_of(&[bytes], "t")), (Some(scene.seq("d1")), "hello".to_string()));
    // The route builds its update from the state with the `yjs` npm package in the bundle.
    let seq = scene.seq("d1");
    assert_eq!(ok_of(scene.call("compose", "d1", &[("append", " world")], Vec::new()).await), json!(seq + 1));
    watcher.expect(1, false).await;
    assert_eq!(watcher.text("t"), "hello world");
}

/// J2: the rights of the caller. The twin of each refusal: the same call with full authority.
#[tokio::test]
async fn a_route_for_a_user_without_the_update_rule_is_not_allowed() {
    let scene = scene().await;
    scene.seed("d2", first(7, "bob")).await;
    let version = ok_of(scene.call("createVersion", "d2", &[("tx", "admin")], Vec::new()).await)["id"].as_str().unwrap().to_string();
    let seq = scene.seq("d2");
    let refused: [(&str, &[(&str, &str)]); 5] = [
        ("apply", &[]),
        ("apply", &[("tx", "ctx")]),
        ("createVersion", &[]),
        ("restore", &[("version", &version)]),
        ("deleteVersion", &[("version", &version)]),
    ];
    for (op, more) in refused {
        let answer = scene.call(op, "d2", more, first(9, "x")).await;
        assert_eq!(code_of(&answer), "not_allowed", "{op} {more:?}");
    }
    assert_eq!((scene.seq("d2"), scene.versions("d2").len()), (seq, 1));
    // A read needs the read rule only.
    ok_of(scene.call("state", "d2", &[], Vec::new()).await);
    ok_of(scene.call("versions", "d2", &[], Vec::new()).await);
    ok_of(scene.apply("d2", &[("tx", "admin")], first(9, "x")).await);
    assert_eq!(scene.seq("d2"), seq + 1);
    ok_of(scene.apply("d1", &[], first(9, "x")).await);
    assert_eq!(ok_of(scene.call("deleteVersion", "d1", &[("version", &version)], Vec::new()).await), json!(false), "not of d1");
    assert_eq!(scene.versions("d2").len(), 1);
}

/// J3.
#[tokio::test]
async fn expect_seq_stale_revision() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let seq = scene.seq("d1");
    let answer = scene.apply("d1", &[("expectSeq", &(seq + 5).to_string())], first(9, "x")).await;
    assert_eq!((code_of(&answer), answer["error"]["seq"].as_u64()), ("stale_revision", Some(seq)), "{answer}");
    assert_eq!(scene.seq("d1"), seq);
    assert_eq!(ok_of(scene.apply("d1", &[("expectSeq", &seq.to_string())], first(9, "x")).await), json!(seq + 1));
}

/// J4.
#[tokio::test]
async fn apply_in_a_transaction_rolls_back_with_its_rows() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let seq = scene.seq("d1");
    let wrong = (seq + 5).to_string();
    let answer = scene.apply("d1", &[("tx", "ctx"), ("title", "j4"), ("expectSeq", &wrong)], first(9, "x")).await;
    assert_eq!((code_of(&answer), answer["error"]["seq"].as_u64()), ("stale_revision", Some(seq)), "{answer}");
    let answer = scene.apply("d1", &[("tx", "ctx"), ("title", "j4"), ("fail", "1")], first(9, "x")).await;
    assert!(answer.get("error").is_some(), "{answer}");
    assert_eq!((scene.titled("j4"), scene.seq("d1")), (0, seq));
}

/// J5.
#[tokio::test]
async fn apply_in_a_transaction_commits_with_its_rows() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let mut watcher = scene.open("d1").await;
    watcher.client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    let Frame::Json(snapshot) = watcher.client.next_frame().await else { panic!("no snapshot") };
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    let dummy = |title: &str| json!([{"op": "insert", "collection": "notes/shares", "row": {"id": test_id(title), "doc": title}}]);
    let before = scene.write(dummy("before")).await;
    ok_of(scene.apply("d1", &[("tx", "ctx"), ("title", "j5")], item(9, 0, At::After(7, 0), "b")).await);
    let after = scene.write(dummy("after")).await;
    assert_eq!(after - before, 2, "the row and the document are one commit");
    let (mut change, mut update) = (false, false);
    while !(change && update) {
        match watcher.client.next_frame().await {
            Frame::Binary(frame) if frame.kind == FrameKind::Update => {
                watcher.updates.push(frame.payload.to_vec());
                update = true;
            }
            Frame::Json(message) => change |= message.to_string().contains("j5"),
            Frame::Binary(frame) => panic!("{frame:?}"),
        }
    }
    assert_eq!((watcher.text("t"), scene.titled("j5")), ("ab".to_string(), 1));
}

/// M4 of Task 6: an append to the document of a row that the same transaction inserts.
#[tokio::test]
async fn apply_to_the_document_of_a_row_of_the_same_transaction() {
    let scene = scene().await;
    let row = test_id("d3");
    ok_of(scene.apply("d3", &[("tx", "ctx"), ("insert", &row)], first(9, "new")).await);
    let body: String = scene
        .built
        .server
        .database
        .read_for_tests(move |conn| conn.query_row("SELECT body FROM notes_docs WHERE id = ?1", [row], |row| row.get(0)))
        .unwrap();
    let loaded = scene.built.server.database.yjs_load(&DocumentId::from(body)).unwrap();
    assert_eq!(loaded.log.len(), 1);
}

/// J6.
#[tokio::test]
async fn versions_and_restore_as_new_edits() {
    let scene = scene().await;
    scene.seed("d1", first(7, "hello")).await;
    scene.seed("d1", item(8, 0, At::Root("u"), "same")).await;
    let version = ok_of(scene.call("createVersion", "d1", &[("label", "v one")], Vec::new()).await);
    assert_eq!(version["seq"], json!(scene.seq("d1")));
    let listed = ok_of(scene.call("versions", "d1", &[], Vec::new()).await);
    assert_eq!((listed[0]["id"].clone(), listed[0]["label"].clone()), (version["id"].clone(), json!("v one")), "{listed}");
    let mut watcher = scene.open("d1").await;
    ok_of(scene.apply("d1", &[], item(9, 0, At::After(7, 4), " world")).await);
    watcher.expect(1, false).await;
    ok_of(scene.call("restore", "d1", &[("version", version["id"].as_str().unwrap())], Vec::new()).await);
    watcher.expect(1, false).await;
    assert_eq!((scene.text("d1", "t"), watcher.text("t")), ("hello".to_string(), "hello".to_string()));
    assert!(scene.versions("d1").iter().any(|(kind, _)| *kind == VersionKind::BeforeRestore), "{:?}", scene.versions("d1"));
    // An edit that a client made offline, on content of a root that the restore did not change.
    watcher.push(item(5, 0, At::After(8, 3), "!")).await;
    watcher.expect(0, true).await;
    assert_eq!(scene.text("d1", "u"), "same!");
    let version_id = version["id"].as_str().unwrap().to_string();
    assert_eq!(ok_of(scene.call("deleteVersion", "d1", &[("version", &version_id)], Vec::new()).await), json!(true));
    let gone = scene.call("restore", "d1", &[("version", &version_id)], Vec::new()).await;
    assert_eq!(code_of(&gone), "not_found", "{gone}");
}

/// J7.
#[tokio::test]
async fn state_at_a_seq_and_not_retained() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let seq = scene.seq("d1");
    scene.seed("d1", item(7, 1, At::After(7, 0), "b")).await;
    let old = ok_of(scene.call("state", "d1", &[("seq", &seq.to_string())], Vec::new()).await);
    let bytes: Vec<u8> = serde_json::from_value(old["state"].clone()).unwrap();
    assert_eq!((old["seq"].as_u64(), text_of(&[bytes], "t")), (Some(seq), "a".to_string()));
    let answer = scene.call("state", "d1", &[("seq", &(seq + 50).to_string())], Vec::new()).await;
    assert_eq!(code_of(&answer), "not_retained", "{answer}");
}

/// J8 (ruling 66): a package calls on a field of another package with no peer declaration; the call is logged.
#[tokio::test]
async fn a_call_on_another_packages_field_commits_and_is_logged() {
    let (captured, ()) = ferrobase_testlog::capture_async(async {
        let scene = scene().await;
        let id = test_id("d1");
        let answer = request(&scene.client, &scene.base, "other", &[("id", &id)], first(9, "from other")).await;
        ok_of(answer);
        assert_eq!(scene.text("d1", "t"), "from other");
    })
    .await;
    let lines = captured.events_named("a yjs call on a field of another package");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!((lines[0].field("package"), lines[0].field("owner")), (Some("other"), Some("notes")));
    assert_eq!(lines[0].level, tracing::Level::INFO);
    assert!(!format!("{lines:?}").contains("from other"), "no content: {lines:?}");
}

/// J9.
#[tokio::test]
async fn share_token_opens_the_document() {
    let (captured, ()) = ferrobase_testlog::capture_async(async {
        let scene = scene().await;
        scene.seed("d1", first(7, "shared")).await;
        let share = test_id("s1");
        let now = scene.built.clock.clone();
        let now = ferrobase_data::Clock::now_ms(&*now);
        let soon = (now + 3_600_000).to_string();
        for (role, read_only) in [("read", true), ("edit", false)] {
            let token = ok_of(scene.call("share", "d1", &[("role", role), ("share", &share), ("expiresAt", &soon)], Vec::new()).await);
            let (mut client, ready) = Client::hello_with_share(scene.built.server.port, token.as_str().unwrap()).await;
            assert_eq!(ready["t"], "ready", "{ready}");
            let document = ulid_bytes(&DocumentId::from(document_of("d1"))).unwrap();
            client.send_yjs(&YjsFrame { kind: FrameKind::StateRequest, document, seq: 0, payload: Bytes::from(vec![0]) }).await;
            let reply = client.next_binary().await;
            let state = read_state_reply(&reply.payload).unwrap();
            assert_eq!((state.read_only, text_of(&[state.diff.to_vec()], "t")), (read_only, "shared".to_string()));
        }
        let missing = test_id("s9");
        let bounds = [now + 999, now + 30 * 86_400_000 + 1].map(|at| at.to_string());
        let refused: [(&[(&str, &str)], &str); 3] = [
            (&[("share", &missing), ("expiresAt", &soon)], "not_found"),
            (&[("share", &share), ("expiresAt", &bounds[0])], "invalid_argument"),
            (&[("share", &share), ("expiresAt", &bounds[1])], "invalid_argument"),
        ];
        for (more, code) in refused {
            assert_eq!(code_of(&scene.call("share", "d1", more, Vec::new()).await), code, "{more:?}");
        }
        for at in [now + 1_000, now + 30 * 86_400_000] {
            ok_of(scene.call("share", "d1", &[("share", &share), ("expiresAt", &at.to_string())], Vec::new()).await);
        }
        // A share row of a collection of another package.
        let id = test_id("d1");
        let answer = request(
            &scene.client,
            &scene.base,
            "other",
            &[("op", "share"), ("id", &id), ("share", &share), ("expiresAt", &soon)],
            Vec::new(),
        )
        .await;
        assert_eq!(code_of(&answer), "not_allowed", "{answer}");
    })
    .await;
    let lines = captured.events_named("a share token was made");
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!((lines[0].field("package"), lines[0].field("owner")), (Some("notes"), Some("notes")));
}

/// J10.
#[tokio::test]
async fn a_restore_writes_with_the_server_id_of_the_database() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let version = ok_of(scene.call("createVersion", "d1", &[], Vec::new()).await)["id"].as_str().unwrap().to_string();
    scene.seed("d1", item(7, 1, At::After(7, 0), "b")).await;
    ok_of(scene.call("restore", "d1", &[("version", &version)], Vec::new()).await);
    let restored = scene.rows("d1").pop().unwrap();
    let clients = clients_of(&restored);
    assert!(!clients.is_empty() && clients.iter().all(|client| *client == scene.server_id()), "{clients:?}");
}

/// Makes blocks of the server id in the document of `name` (a restore writes them) and gives the client id and the text.
async fn with_server_blocks(scene: &Scene, name: &str) -> u64 {
    scene.seed(name, first(7, "base")).await;
    let version = ok_of(scene.call("createVersion", name, &[("tx", "admin")], Vec::new()).await)["id"].as_str().unwrap().to_string();
    scene.seed(name, update(&[], &[(7, 0, 4)])).await;
    ok_of(scene.call("restore", name, &[("version", &version)], Vec::new()).await);
    assert_eq!(scene.text(name, "t"), "base");
    scene.server_id()
}

/// J11.
#[tokio::test]
async fn apply_with_a_new_block_of_the_server_id_is_invalid_update() {
    let scene = scene().await;
    let server = scene.server_id();
    let rooms = scene.built.server.hub.rooms();
    let decodes = rooms.decodes();
    for (body, what) in [(first(server, "x"), "a new block"), (update(&[], &[(server, 0, 1)]), "a delete beyond the state")] {
        let answer = scene.apply("d1", &[], body).await;
        assert_eq!(code_of(&answer), "invalid_update", "{what}");
    }
    // Each is refused before the engine decodes it.
    assert_eq!((scene.rows("d1").len(), rooms.decodes()), (0, decodes));
    with_server_blocks(&scene, "d1").await;
    let state: Vec<u8> = serde_json::from_value(ok_of(scene.call("state", "d1", &[], Vec::new()).await)["state"].clone()).unwrap();
    let whole = merge_updates(&[&state, &first(9, "y")]).unwrap();
    ok_of(scene.apply("d1", &[], whole).await);
    ok_of(scene.apply("d1", &[], update(&[], &[(server, 0, 1)])).await);
}

/// J12: the checks inside a transaction.
#[tokio::test]
async fn apply_in_a_transaction_checks_the_server_id() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let server = scene.server_id();
    let seq = scene.seq("d1");
    let refused = [
        (first(server, "x"), "a new block"),
        (update(&[], &[(server, 0, 1)]), "a delete beyond the state"),
        (first(server + (1 << 53), "x"), "a client id past 2^53"),
        (item(9, 0, At::After(99, 0), "x"), "an origin that never comes"),
        (update(&[], &[(99, 0, 1)]), "a delete of content that never comes"),
    ];
    let rooms = scene.built.server.hub.rooms();
    let decodes = rooms.decodes();
    for (at, (body, what)) in refused.into_iter().enumerate() {
        let answer = scene.apply("d1", &[("tx", "ctx"), ("title", "j12")], body).await;
        assert_eq!(code_of(&answer), "invalid_update", "{what}");
        // The first three are refused before the engine decodes them: the server id and the 2^53 bound.
        if at < 3 {
            assert_eq!(rooms.decodes(), decodes, "{what}");
        }
    }
    assert_eq!((scene.titled("j12"), scene.seq("d1")), (0, seq));
    let mut watcher = scene.open("d1").await;
    watcher.push(item(5, 0, At::After(7, 0), "c")).await;
    watcher.expect(0, true).await;
    ok_of(scene.apply("d1", &[("tx", "ctx"), ("title", "j12")], item(9, 0, At::After(5, 0), "d")).await);
    let version = ok_of(scene.call("createVersion", "d1", &[], Vec::new()).await)["id"].as_str().unwrap().to_string();
    scene.seed("d1", update(&[], &[(7, 0, 1)])).await;
    ok_of(scene.call("restore", "d1", &[("tx", "ctx"), ("title", "j12"), ("version", &version)], Vec::new()).await);
    assert_eq!((scene.titled("j12"), scene.text("d1", "t")), (2, "acd".to_string()));
    let kinds = scene.versions("d1");
    assert!(kinds.iter().any(|(kind, _)| *kind == VersionKind::BeforeRestore), "{kinds:?}");

    // An origin that only an open batch holds is not held by the copy.
    let gate = scene.built.server.hub.rooms().hold_next_append();
    watcher.push(item(6, 0, At::Root("t"), "z")).await;
    gate.reached().await;
    let needs = || item(10, 0, At::After(6, 0), "w");
    let answer = scene.apply("d1", &[("tx", "ctx"), ("title", "open")], needs()).await;
    assert_eq!((code_of(&answer), scene.titled("open")), ("invalid_update", 0));
    gate.release();
    watcher.expect(0, true).await;
    ok_of(scene.apply("d1", &[("tx", "ctx"), ("title", "open")], needs()).await);
    assert_eq!(scene.titled("open"), 1);
}

/// The slices that the server makes of `update` for the document of `name`.
fn slices_for(scene: &Scene, name: &str, update: &[u8]) -> Vec<Vec<u8>> {
    split_update(update, SLICE_BYTES, &scene.stored(name).state_vector().unwrap()).unwrap()
}

/// Applies `body` to `d1` with the append of its second slice held; `between` runs while it is held.
async fn apply_with_slice_2_held<F: Future<Output = ()>>(
    scene: &Scene,
    more: &[(&str, &str)],
    body: Vec<u8>,
    between: impl FnOnce() -> F,
) -> Value {
    let rooms = scene.built.server.hub.rooms();
    let first_gate = rooms.hold_next_append();
    let route = ferrobase_spawn::spawn(scene.call("apply", "d1", more, body));
    guard("slice 1", first_gate.reached()).await;
    let second_gate = rooms.hold_next_append();
    first_gate.release();
    guard("slice 2", second_gate.reached()).await;
    between().await;
    second_gate.release();
    route.await.unwrap()
}

/// J13.
#[tokio::test]
async fn a_large_apply_is_sent_as_slices() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let body = large(false);
    let slices = slices_for(&scene, "d1", &body);
    assert!(body.len() > 1_000_000 && slices.len() >= 4, "{} bytes in {}", body.len(), slices.len());
    let seq = scene.seq("d1");
    let stale = scene.apply("d1", &[("expectSeq", &(seq + 9).to_string())], body.clone()).await;
    assert_eq!((code_of(&stale), scene.rows("d1").len()), ("stale_revision", 1), "{stale}");
    let mut watcher = scene.open("d1").await;
    let mut other = scene.open("d1").await;
    let answer = apply_with_slice_2_held(&scene, &[("expectSeq", &seq.to_string())], body.clone(), || async {
        other.push(first(5, "client")).await;
    })
    .await;
    assert_eq!(ok_of(answer), json!(seq + u64::try_from(slices.len()).unwrap() + 1));
    let rows = scene.rows("d1");
    assert_eq!(rows.len(), slices.len() + 2);
    assert!(rows.iter().all(|row| row.len() <= SLICE_BYTES));
    let client_at = rows.iter().position(|row| clients_of(row) == [5]).unwrap();
    assert!(client_at > 1 && client_at < rows.len() - 1, "the client batch is between the slices: {client_at}");
    watcher.expect(slices.len() + 1, false).await;
    assert_eq!(watcher.text("t"), scene.text("d1", "t"));
    assert_eq!(watcher.text("t").len(), 1_024_000 + 7);
    // An update of at most the slice size is one row: it takes one sequence. The rows are not counted: this update puts
    // the log over `yjs.compactLogBytes`, so a compaction can prune it after the commit and before a read.
    let before = scene.seq("d1");
    let small = scene.apply("d1", &[], item(11, 0, At::Root("u"), &"b".repeat(SLICE_BYTES - 100))).await;
    assert_eq!(ok_of(small), json!(before + 1));
    assert_eq!(scene.seq("d1"), before + 1);
}

/// J14.
#[tokio::test]
async fn a_failure_after_the_first_slice_is_partial_apply() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let body = large(false);
    let count = u64::try_from(slices_for(&scene, "d1", &body).len()).unwrap();
    let database = scene.built.server.database.clone();

    // Twin: a failure of slice 1 is the error of one apply.
    database.mark_yjs_append_fault();
    let answer = scene.apply("d1", &[("version", "before")], body.clone()).await;
    assert_eq!(code_of(&answer), "storage", "{answer}");
    assert_eq!((scene.rows("d1").len(), scene.versions("d1").len()), (1, 0));

    let seq = scene.seq("d1");
    let answer = apply_with_slice_2_held(&scene, &[("version", "before")], body.clone(), || async {
        database.mark_yjs_append_fault();
    })
    .await;
    assert_eq!(code_of(&answer), "partial_apply", "{answer}");
    let error = &answer["error"];
    assert_eq!(
        (error["cause"].as_str(), error["seq"].as_u64(), error["applied"].as_u64(), error["slices"].as_u64()),
        (Some("storage"), Some(seq + 1), Some(1), Some(count)),
        "{answer}"
    );
    assert_eq!(scene.rows("d1").len(), 2);
    assert_eq!(scene.versions("d1"), [(VersionKind::BeforeApply, Some("before".to_string()))]);
    ok_of(scene.apply("d1", &[], body.clone()).await);
    assert_eq!(scene.text("d1", "t"), text_of(&[first(7, "a"), body], "t"));
}

/// J14, a permanent cause: the user loses the update right between two slices.
#[tokio::test]
async fn a_right_lost_between_slices_is_partial_apply_not_allowed() {
    let scene = scene().await;
    let answer = apply_with_slice_2_held(&scene, &[], large(false), || async {
        let ops = json!([{"op": "update", "collection": "notes/docs", "id": test_id("d1"), "set": {"owner": test_id("bob")}}]);
        scene.built.server.write_full(ops).unwrap();
    })
    .await;
    assert_eq!(code_of(&answer), "partial_apply", "{answer}");
    assert_eq!((answer["error"]["cause"].as_str(), answer["error"]["applied"].as_u64()), (Some("not_allowed"), Some(1)), "{answer}");
    assert_eq!(scene.rows("d1").len(), 1);
}

/// J14: which causes a caller may try again.
#[test]
fn which_causes_are_transient() {
    use YjsErrorCode as Code;
    for code in [Code::Storage, Code::ServerBusy, Code::HookTimeout, Code::ServerError, Code::ReadOnly] {
        assert!(code.is_transient(), "{}", code.as_str());
    }
    let other = Code::Other("some_new_code".to_string());
    for code in [Code::NotAllowed, Code::InvalidUpdate, Code::DocumentTooLarge, Code::UnknownDocument, other] {
        assert!(!code.is_transient(), "{}", code.as_str());
    }
}

/// J15.
#[tokio::test]
async fn a_large_apply_in_a_transaction_is_update_too_large() {
    let scene = scene().await;
    let answer = scene.apply("d1", &[("tx", "ctx"), ("title", "j15")], first(9, &"a".repeat(SLICE_BYTES))).await;
    assert_eq!((code_of(&answer), scene.titled("j15")), ("update_too_large", 0), "{}", answer["error"]["message"]);
    assert!(scene.rows("d1").is_empty());
    ok_of(scene.apply("d1", &[("tx", "ctx"), ("title", "j15")], first(9, &"a".repeat(SLICE_BYTES - 100))).await);
    assert_eq!((scene.titled("j15"), scene.rows("d1").len()), (1, 1));
}

/// Review M1: the size of an update in a transaction is checked before the update is read.
#[tokio::test]
async fn a_large_update_in_a_transaction_is_not_read() {
    let scene = scene().await;
    let answer = scene.apply("d1", &[("tx", "ctx")], vec![0xff; SLICE_BYTES + 1]).await;
    assert_eq!(code_of(&answer), "update_too_large");
    assert_eq!(code_of(&scene.apply("d1", &[("tx", "ctx")], vec![0xff; 100]).await), "invalid_update");
}

/// Review I1: a caller makes a share token only with the right that the token gives.
#[tokio::test]
async fn share_token_needs_the_right_of_its_role() {
    let scene = scene().await;
    let row = json!({"id": test_id("d3"), "body": document_of("d3"), "owner": "nobody"});
    scene.write(json!([{"op": "insert", "collection": "notes/docs", "row": row}])).await;
    let share = test_id("s1");
    let soon = (ferrobase_data::Clock::now_ms(&*scene.built.clock) + 3_600_000).to_string();
    // alice reads `d2` and cannot update it; alice cannot read `d3`.
    for (role, name) in [("edit", "d2"), ("edit", "d3"), ("read", "d3")] {
        let mut more = vec![("role", role), ("share", share.as_str()), ("expiresAt", soon.as_str())];
        for way in [None, Some("ctx")] {
            more.extend(way.map(|tx| ("tx", tx)));
            let answer = scene.call("share", name, &more, Vec::new()).await;
            assert_eq!(code_of(&answer), "not_allowed", "{role} {name} {way:?}");
        }
        more.truncate(3);
        more.push(("tx", "admin"));
        ok_of(scene.call("share", name, &more, Vec::new()).await);
    }
    ok_of(scene.call("share", "d2", &[("role", "read"), ("share", &share), ("expiresAt", &soon)], Vec::new()).await);
}

/// Review M7: the share row is of the package that makes the token; the document can be of another package.
#[tokio::test]
async fn a_package_shares_a_document_of_another_package() {
    let scene = scene().await;
    scene.seed("d1", first(7, "shared")).await;
    let grant = test_id("g1");
    scene.write(json!([{"op": "insert", "collection": "other/grants", "row": {"id": grant, "doc": test_id("d1")}}])).await;
    let soon = (ferrobase_data::Clock::now_ms(&*scene.built.clock) + 3_600_000).to_string();
    let id = test_id("d1");
    let query = [("op", "share"), ("id", &id), ("shareCollection", "other/grants"), ("share", &grant), ("expiresAt", &soon)];
    let token = ok_of(request(&scene.client, &scene.base, "other", &query, Vec::new()).await);
    let (mut client, ready) = Client::hello_with_share(scene.built.server.port, token.as_str().unwrap()).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let document = ulid_bytes(&DocumentId::from(document_of("d1"))).unwrap();
    client.send_yjs(&YjsFrame { kind: FrameKind::StateRequest, document, seq: 0, payload: Bytes::from(vec![0]) }).await;
    let reply = client.next_binary().await;
    let state = read_state_reply(&reply.payload).unwrap();
    assert_eq!((state.read_only, text_of(&[state.diff.to_vec()], "t")), (true, "shared".to_string()));
}

/// The owner of the row `name` changes to bob while a version write waits at the writer.
async fn answer_after_the_owner_changed(scene: &Scene, name: &str, op: &str, more: &[(&str, &str)]) -> Value {
    let database = &scene.built.server.database;
    let path: String = database.read_for_tests(|conn| conn.query_row("PRAGMA database_list", [], |row| row.get(2))).unwrap();
    let (held, release) = database.hold_next_write_for_tests("yjs");
    let call = ferrobase_log::spawn(scene.call(op, name, more, Vec::new()));
    guard("the held write", held).await.unwrap();
    // The writer holds the command and has no transaction open: another connection writes the row.
    let outside = ferrobase_data::connection::open(path).unwrap();
    assert_eq!(outside.execute("UPDATE notes_docs SET owner = ?1 WHERE id = ?2", [test_id("bob"), test_id(name)]).unwrap(), 1);
    drop(release);
    guard("the call", call).await.unwrap()
}

/// Review M5: the right of `createVersion` is checked in the transaction of the version write.
#[tokio::test]
async fn create_version_checks_the_right_in_its_write() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let answer = answer_after_the_owner_changed(&scene, "d1", "createVersion", &[]).await;
    assert_eq!(code_of(&answer), "not_allowed", "{answer}");
    assert!(scene.versions("d1").is_empty());
}

/// Review M5: the right of `deleteVersion` is checked in the transaction of the delete.
#[tokio::test]
async fn delete_version_checks_the_right_in_its_write() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let version = ok_of(scene.call("createVersion", "d1", &[], Vec::new()).await)["id"].as_str().unwrap().to_string();
    let answer = answer_after_the_owner_changed(&scene, "d1", "deleteVersion", &[("version", &version)]).await;
    assert_eq!(code_of(&answer), "not_allowed", "{answer}");
    assert_eq!(scene.versions("d1").len(), 1);
}

/// Review M6: a restore in a transaction reads a version that the transaction made.
#[tokio::test]
async fn a_restore_reads_a_version_of_its_transaction() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let answer = scene.call("createRestore", "d1", &[("tx", "ctx")], item(7, 1, At::After(7, 0), "b")).await;
    ok_of(answer);
    assert_eq!(scene.text("d1", "t"), "a");
}

/// Review M6: the version before an apply or a restore names the user who asked for it.
#[tokio::test]
async fn a_version_before_a_change_names_its_user() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    ok_of(scene.apply("d1", &[("version", "before")], item(7, 1, At::After(7, 0), "b")).await);
    ok_of(scene.apply("d1", &[("version", "before"), ("tx", "ctx")], item(7, 2, At::After(7, 1), "c")).await);
    let id = scene.built.server.database.yjs_versions(&DocumentId::from(document_of("d1"))).unwrap()[0].id.clone();
    ok_of(scene.call("restore", "d1", &[("version", &id)], Vec::new()).await);
    ok_of(scene.call("restore", "d1", &[("version", &id), ("tx", "ctx")], Vec::new()).await);
    let versions = scene.built.server.database.yjs_versions(&DocumentId::from(document_of("d1"))).unwrap();
    let by: Vec<_> = versions.iter().map(|version| version.created_by.as_ref().map(|user| user.as_str().to_string())).collect();
    assert_eq!(by, vec![Some(test_id("alice")); 4], "{versions:?}");
}

/// J16.
#[tokio::test]
async fn a_large_apply_leaves_no_pending_content() {
    let scene = scene().await;
    let body = large(true);
    let count = slices_for(&scene, "d1", &body).len();
    let mut watcher = scene.open("d1").await;
    let mut other = scene.open("d1").await;
    let answer = apply_with_slice_2_held(&scene, &[], body.clone(), || async {
        other.push(item(5, 0, At::Root("u"), "client")).await;
    })
    .await;
    ok_of(answer);
    // `expect` and `text` fail on a slice that leaves pending content.
    watcher.expect(count + 1, false).await;
    assert_eq!(watcher.text("t"), text_of(&[body], "t"));
    let rows = scene.rows("d1");
    let never = update(&[(9, 0, vec![(At::After(99, 0), "a".repeat(SLICE_BYTES))])], &[]);
    let answer = scene.apply("d1", &[], never).await;
    assert_eq!((code_of(&answer), scene.rows("d1").len()), ("invalid_update", rows.len()), "{answer}");
    watcher.push(item(12, 0, At::Root("u"), "honest")).await;
    watcher.expect(0, true).await;
    assert_eq!(scene.rows("d1").len(), rows.len() + 1);
}

/// J17 and the W19 case of Task 10: `state` and `restore` read the committed state.
#[tokio::test]
async fn state_and_restore_read_the_committed_state() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let version = ok_of(scene.call("createVersion", "d1", &[], Vec::new()).await)["id"].as_str().unwrap().to_string();
    scene.seed("d1", item(7, 1, At::After(7, 0), "b")).await;
    let seq = scene.seq("d1");
    let rooms = scene.built.server.hub.rooms();
    let mut watcher = scene.open("d1").await;
    let mut other = scene.open("d1").await;

    let gate = rooms.hold_next_append();
    // An edit of the same root as the version, after "b".
    other.push(item(5, 0, At::After(7, 1), "h")).await;
    gate.reached().await;
    let state = ok_of(scene.call("state", "d1", &[], Vec::new()).await);
    let bytes: Vec<u8> = serde_json::from_value(state["state"].clone()).unwrap();
    assert_eq!((state["seq"].as_u64(), text_of(&[bytes], "t")), (Some(seq), "ab".to_string()));
    let pushed = rooms.server_batches_pushed();
    let restore = ferrobase_spawn::spawn(scene.call("restore", "d1", &[("version", &version)], Vec::new()));
    rooms.until("the restore batch", |rooms| rooms.server_batches_pushed() > pushed).await;
    let second = scene.call("restore", "d1", &[("version", &version)], Vec::new()).await;
    assert_eq!(code_of(&second), "server_busy", "{second}");
    gate.release();
    ok_of(restore.await.unwrap());
    other.expect(1, true).await;
    watcher.expect(2, false).await;
    let fresh = scene.open("d1").await;
    // The restore takes out "b", which the version does not have, and keeps the edit that it did not see.
    // The order of the two letters follows the client ids, and the server id is of this database.
    for found in [&watcher, &fresh] {
        let mut letters: Vec<char> = found.text("t").chars().collect();
        letters.sort_unstable();
        assert_eq!(letters, ['a', 'h'], "{}", found.text("t"));
    }
    assert_eq!(watcher.text("t"), fresh.text("t"));
    assert_eq!(other.text("t"), "a");
    ok_of(scene.call("restore", "d1", &[("version", &version)], Vec::new()).await);
}

/// W19: a restore inside a transaction reaches the clients with the document open.
#[tokio::test]
async fn a_restore_in_a_transaction_reaches_the_clients() {
    let scene = scene().await;
    scene.seed("d1", first(7, "a")).await;
    let version = ok_of(scene.call("createVersion", "d1", &[], Vec::new()).await)["id"].as_str().unwrap().to_string();
    scene.seed("d1", item(7, 1, At::After(7, 0), "b")).await;
    let mut watcher = scene.open("d1").await;
    ok_of(scene.call("restore", "d1", &[("tx", "ctx"), ("version", &version)], Vec::new()).await);
    watcher.expect(1, false).await;
    assert_eq!(watcher.text("t"), "a");
}

/// Task 14: an append inside a row transaction reaches the text pass, with a room and with none.
#[tokio::test]
async fn an_append_in_a_transaction_reaches_the_text_pass() {
    let scene = scene().await;
    let rooms = scene.built.server.hub.rooms();
    for open in [false, true] {
        let _watcher = if open { Some(scene.open("d1").await) } else { None };
        let passes = rooms.text_passes();
        let client = if open { 10 } else { 9 };
        ok_of(scene.apply("d1", &[("tx", "ctx")], first(client, "x")).await);
        scene.built.clock.advance(Duration::from_secs(3_600));
        rooms.until("the text pass", |rooms| rooms.text_passes() > passes).await;
    }
}
