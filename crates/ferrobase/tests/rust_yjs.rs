//! The `yjs` documents of Rust packages (plan 2d-3, Task 17; rulings 20, 66, 70, 71): `PackageContext::yjs` and the
//! after-append trigger of the test package `fbtest` (`fbtest/docs.body`).
//!
//! The scene is the pool of the fixture app `tests/fixtures/yjs` with the schema of `fbtest` too, a hub with its socket, a
//! job runner, and a context of `fbtest` with its triggers, as the start of the Rust packages installs them. The delay
//! runs on the test clock. The last test runs the binary. No sleep, no poll, no bound on elapsed time.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead as _, BufReader},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use ferrobase::{
    routes_http::ShareTokens,
    yjs_service::{RustYjsTriggers, attach_with},
};
use ferrobase_data::{
    CollectionName, Database, PackageAccess, PackageName, RowId,
    package_scope::{PackageDb, PackageScope},
    yjs::{DocTarget, DocumentId, VersionKind},
};
use ferrobase_js::{JobSettings, PackageSecretError, PackageSecrets, PoolSettings, YjsCallError, YjsErrorCode};
use ferrobase_packages::{
    package_yjs::{NewVersionKind, RustYjsTrigger, ShareRole, YjsServices, check_yjs_triggers},
    rust_package::{PackageContext, PackageError, RustPackage as _},
};
use ferrobase_pkg_fbtest::{DECL, Fbtest, TRIGGER_DELAY, TRIGGER_RAN};
use ferrobase_sync::{
    test_support::{Client, HANG_GUARD, test_id},
    yjs_wire::{FrameKind, YjsFrame, read_state_reply, ulid_bytes},
};
use ferrobase_yjs::{SLICE_BYTES, YDoc, server_client_id, split_update};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::common::{self, PUBLIC_URL};
use crate::server_code::{self, Built};
use crate::yjs_api::{At, FixedKey, Watcher, first, item, large, text_of, watch};

/// The tables of `0006_runs.sql`, for a test server (which runs no package migration).
const RUNS_TABLE: &str = "CREATE TABLE _fbtest_runs (seq INTEGER NOT NULL, from_seq INTEGER NOT NULL) STRICT";

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

fn document_of(name: &str) -> String {
    test_id(&format!("b{name}"))
}

fn target_of(collection: &str, name: &str) -> DocTarget {
    DocTarget { collection: CollectionName::parse(collection).unwrap(), record: RowId::from(test_id(name)), field: "body".into() }
}

fn target(name: &str) -> DocTarget {
    target_of("fbtest/docs", name)
}

/// The context of `fbtest` with no services.
fn context_of(database: &Arc<Database>) -> PackageContext {
    let package = PackageName::parse("fbtest").unwrap();
    let scope = PackageScope {
        package: package.clone(),
        private_tables: DECL.private_tables.iter().map(|table| (*table).to_string()).collect::<BTreeSet<_>>(),
        access: Arc::new(PackageAccess::single(package.clone())),
    };
    PackageContext::new(
        package,
        PackageDb::new(database.clone(), scope),
        Arc::new(|| None),
        BTreeMap::new(),
        Arc::new(NoSecrets),
        BTreeMap::new(),
    )
}

struct Scene {
    built: Built,
    cx: Arc<PackageContext>,
    triggers: RustYjsTriggers,
}

#[derive(Clone, Copy)]
struct Start {
    call_limit: Duration,
    attempts: u32,
    /// False leaves the package declared and not started.
    installed: bool,
}

const USUAL: Start = Start { call_limit: Duration::from_secs(60), attempts: 5, installed: true };

/// A scene with the document `d1` of `fbtest/docs` (with the mode `mode`) and `d2` of `notes/docs`.
async fn scene_of(start: Start, mode: &str) -> Scene {
    let pool = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 2,
        route_calls: 4,
        after_calls: 4,
        call_limit: start.call_limit,
        ..PoolSettings::default()
    };
    let jobs = JobSettings { attempts: start.attempts, ..JobSettings::for_pool(&pool) };
    let app = server_code::fixture_copy_of(&server_code::fixture_dir("yjs"));
    let bundle = server_code::built_bundle(app.path()).await;
    let notes = server_code::compiled_schema(app.path()).await;
    let script = ferrobase_build::build_schema_bundle(app.path(), "other").await.unwrap();
    let other = ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&script, ferrobase_js::LOAD_LIMIT));
    let other = other.await.unwrap().unwrap();
    let schemas = [("notes", notes.as_str()), ("other", other.as_str()), ("fbtest", DECL.schema.unwrap())];
    let built = server_code::start_built_of(app, &schemas, bundle, pool, jobs).await;
    let database = built.server.database.clone();
    database.with_writer(|conn| conn.execute_batch(RUNS_TABLE)).unwrap().unwrap();
    let triggers = RustYjsTriggers::default();
    let service = attach_with(&built.pool, &built.server.hub, &database, triggers.clone());
    let key = Arc::new(FixedKey);
    built.server.hub.attach_share_verifier(Arc::new(ShareTokens::with_key(key.clone(), built.clock.clone())));
    let checked = check_yjs_triggers("fbtest", &Fbtest::default().yjs_triggers(), &database.schema()).unwrap();
    triggers.declare(checked, true);
    let cx = Arc::new(context_of(&database).with_yjs(YjsServices { service, key }));
    if start.installed {
        triggers.install("fbtest", &cx);
    }
    let rows = json!([
        {"op": "insert", "collection": "fbtest/docs", "row": {"id": test_id("d1"), "body": document_of("d1"), "mode": mode}},
        {"op": "insert", "collection": "fbtest/items", "row": {"id": test_id("s1"), "title": "a share row"}},
        {"op": "insert", "collection": "notes/docs", "row": {"id": test_id("d2"), "body": document_of("d2"), "owner": test_id("bob")}},
        {"op": "insert", "collection": "notes/shares", "row": {"id": test_id("s2"), "doc": test_id("d2")}},
    ]);
    let seq = built.server.write_full(rows).unwrap();
    built.server.hub.rooms().until("the recheck of the commit", |rooms| rooms.rechecked_through() >= seq).await;
    Scene { built, cx, triggers }
}

async fn scene() -> Scene {
    scene_of(USUAL, "").await
}

impl Scene {
    fn loaded(&self, name: &str) -> ferrobase_data::yjs::Loaded {
        self.built.server.database.yjs_load(&DocumentId::from(document_of(name))).unwrap()
    }

    /// (seq, notified_seq) of the document of `name`.
    fn marks(&self, name: &str) -> (u64, u64) {
        let loaded = self.loaded(name);
        (loaded.seq, loaded.notified_seq)
    }

    fn rows(&self, name: &str) -> Vec<Vec<u8>> {
        self.loaded(name).log.into_iter().map(|(_, data)| data).collect()
    }

    fn stored(&self, name: &str) -> YDoc {
        let loaded = self.loaded(name);
        let log: Vec<Vec<u8>> = loaded.log.into_iter().map(|(_, data)| data).collect();
        YDoc::load(1, loaded.checkpoint.as_deref(), &log).unwrap()
    }

    fn text(&self, name: &str) -> String {
        let extractor = ferrobase_data::Extractor::parse("text:t").unwrap();
        ferrobase_yjs::extract_text(&self.stored(name), &extractor).unwrap()
    }

    /// (seq, from_seq) of each run of the trigger that ended with no error.
    fn runs(&self) -> Vec<(u64, u64)> {
        self.built
            .server
            .database
            .read_for_tests(|conn| {
                conn.prepare("SELECT seq, from_seq FROM _fbtest_runs ORDER BY seq")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect()
            })
            .unwrap()
    }

    /// The states of the rows of `_jobs`.
    fn jobs(&self) -> Vec<String> {
        self.built
            .server
            .database
            .read_for_tests(|conn| conn.prepare("SELECT state FROM _jobs")?.query_map([], |row| row.get(0))?.collect())
            .unwrap()
    }

    async fn apply(&self, update: Vec<u8>) -> u64 {
        guard("an apply", self.cx.yjs().apply(&target("d1"), update, None, None)).await.unwrap()
    }

    /// The delay of the trigger of `d1` ends, and the job of it ends; `count` passes and runs ended then.
    async fn run_trigger(&self, count: u64) {
        let document = DocumentId::from(document_of("d1"));
        let rooms = self.built.server.hub.rooms();
        rooms.until("the trigger timer", |rooms| rooms.trigger_deadline(&document).is_some()).await;
        self.built.clock.advance(TRIGGER_DELAY);
        rooms.until("the trigger pass", |rooms| rooms.trigger_passes() >= usize::try_from(count).unwrap()).await;
        guard("the job runs", self.built.jobs.ended_for_tests(count)).await;
    }
}

fn code_of<T: std::fmt::Debug>(result: Result<T, YjsCallError>) -> &'static str {
    match result {
        Err(YjsCallError::Refused { code, .. }) => code,
        other => panic!("no refusal: {other:?}"),
    }
}

/// U1.
#[tokio::test]
async fn a_rust_package_reads_and_applies() {
    let scene = scene().await;
    let mut watcher: Watcher = watch(&scene.built, &document_of("d1")).await;
    assert_eq!(scene.apply(first(7, "from rust")).await, 1);
    watcher.expect(1, false).await;
    assert_eq!(watcher.text("t"), "from rust");
    let (state, seq) = scene.cx.yjs().state(&target("d1"), None).await.unwrap();
    assert_eq!((seq, text_of(&[state.to_vec()], "t")), (1, "from rust".to_string()));
    assert_eq!(code_of(scene.cx.yjs().state(&target("missing"), None).await), "unknown_document");
    let without = context_of(&scene.built.server.database);
    assert_eq!(code_of(without.yjs().state(&target("d1"), None).await), "unavailable_here");
}

/// U2.
#[tokio::test]
async fn a_rust_trigger_runs_once_after_the_delay() {
    let scene = scene().await;
    scene.apply(first(7, "a")).await;
    scene.built.clock.advance(TRIGGER_DELAY - Duration::from_millis(1));
    scene.apply(item(7, 1, At::After(7, 0), "b")).await;
    assert_eq!(scene.jobs(), Vec::<String>::new(), "no job before the delay ends");
    scene.run_trigger(1).await;
    assert_eq!(scene.runs(), vec![(2, 0)]);
    assert_eq!(scene.marks("d1"), (2, 2));
    assert_eq!(scene.jobs(), Vec::<String>::new());
}

/// Ruling 71: the append of the handler's own run does not trigger it again.
#[tokio::test]
async fn the_apply_of_a_rust_trigger_does_not_trigger_it_again() {
    let scene = scene_of(USUAL, "apply").await;
    scene.apply(first(7, "a")).await;
    scene.run_trigger(1).await;
    // Both items are at the start: the one of the lower client is first.
    assert_eq!(scene.text("d1"), "az", "the handler applied");
    assert_eq!(scene.runs(), vec![(1, 0)]);
    assert_eq!(scene.marks("d1"), (2, 2));
}

/// A run that fails marks nothing: the document stays to be notified.
#[tokio::test]
async fn a_failed_rust_trigger_marks_nothing() {
    let scene = scene_of(Start { attempts: 1, ..USUAL }, "fail").await;
    scene.apply(first(7, "a")).await;
    scene.run_trigger(1).await;
    assert_eq!(scene.jobs(), vec!["failed"]);
    assert_eq!(scene.marks("d1"), (1, 0));
}

/// The handler runs under the call limit.
#[tokio::test]
async fn a_rust_trigger_past_the_call_limit_fails() {
    let scene = scene_of(Start { attempts: 1, call_limit: Duration::from_millis(1), ..USUAL }, "hang").await;
    scene.apply(first(7, "a")).await;
    scene.run_trigger(1).await;
    assert_eq!(scene.jobs(), vec!["failed"]);
    assert_eq!(scene.marks("d1"), (1, 0));
}

/// A job that is claimed before its package started waits for the start, and then runs.
#[tokio::test]
async fn a_job_waits_for_the_start_of_its_package() {
    let scene = scene_of(Start { installed: false, ..USUAL }, "").await;
    scene.apply(first(7, "a")).await;
    let run = scene.triggers.job("fbtest", "yjs:fbtest/docs.body").expect("the job is declared");
    let mut call = Box::pin(run(native_run()));
    assert!(futures_util::poll!(call.as_mut()).is_pending());
    scene.triggers.install("fbtest", &scene.cx);
    guard("the run", call).await.unwrap();
    assert_eq!(scene.runs(), vec![(1, 0)]);
}

fn native_run() -> ferrobase_js::NativeTriggerRun {
    let payload = json!({"target": {"collection": "fbtest/docs", "id": test_id("d1"), "field": "body"}, "seq": 1});
    ferrobase_js::NativeTriggerRun {
        target: target("d1"),
        seq: 1,
        from_seq: 0,
        run: Arc::new(ferrobase_js::TriggerRun::of_payload(&payload.to_string()).unwrap()),
        limit: Duration::from_secs(60),
    }
}

/// A package that is off (inactive or stopped) has no trigger, and a job of it fails at once.
#[tokio::test]
async fn a_package_that_is_off_has_no_trigger() {
    let scene = scene_of(Start { installed: false, ..USUAL }, "").await;
    scene.apply(first(7, "a")).await;
    scene.triggers.off("fbtest");
    let run = scene.triggers.job("fbtest", "yjs:fbtest/docs.body").expect("the job is declared");
    let failure = guard("the run", run(native_run())).await.unwrap_err();
    assert_eq!((failure.code, failure.permanent), ("package_inactive", true));
    assert_eq!(scene.runs(), Vec::new());
}

/// A process that starts no Rust package (a seed run) keeps a waiting job of a trigger for a later start: the failure is
/// not for good.
#[tokio::test]
async fn a_process_that_starts_no_package_does_not_fail_a_job_for_good() {
    let scene = scene_of(Start { installed: false, ..USUAL }, "").await;
    scene.apply(first(7, "a")).await;
    let triggers = RustYjsTriggers::default();
    let schema = scene.built.server.database.schema();
    triggers.declare(check_yjs_triggers("fbtest", &Fbtest::default().yjs_triggers(), &schema).unwrap(), false);
    let run = triggers.job("fbtest", "yjs:fbtest/docs.body").expect("the job is declared");
    let failure = guard("the run", run(native_run())).await.unwrap_err();
    assert_eq!((failure.code, failure.permanent), ("package_inactive", false));
    assert_eq!(scene.runs(), Vec::new());
}

/// A seed run can claim a job that an earlier run left: the runner counts no attempt for it, so it never fails there.
#[tokio::test]
async fn a_process_that_starts_no_package_counts_no_attempt_of_a_job() {
    let scene = scene_of(Start { attempts: 1, ..USUAL }, "").await;
    scene.built.jobs.hold_places_for_tests();
    scene.apply(first(7, "a")).await;
    let document = DocumentId::from(document_of("d1"));
    let rooms = scene.built.server.hub.rooms();
    rooms.until("the trigger timer", |rooms| rooms.trigger_deadline(&document).is_some()).await;
    scene.built.clock.advance(TRIGGER_DELAY);
    // The job is enqueued while the triggers are on, and the runner holds before its claim.
    rooms.until("the trigger pass", |rooms| rooms.trigger_passes() >= 1).await;
    guard("the place", scene.built.jobs.held_places_for_tests(1)).await;
    let schema = scene.built.server.database.schema();
    scene.triggers.declare(check_yjs_triggers("fbtest", &Fbtest::default().yjs_triggers(), &schema).unwrap(), false);
    scene.built.jobs.release_places_for_tests();
    guard("the job run", scene.built.jobs.ended_for_tests(1)).await;
    let jobs: Vec<(String, i64)> = scene
        .built
        .server
        .database
        .read_for_tests(|conn| {
            conn.prepare("SELECT state, attempts FROM _jobs")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
        })
        .unwrap();
    assert_eq!(jobs, vec![("waiting".to_string(), 0)]);
}

/// A handler that passes a failure of `yjs` on with `?` keeps its code: the runner counts no attempt for `read_only`.
#[test]
fn a_yjs_failure_keeps_its_code_as_a_package_error() {
    for code in ["read_only", "unknown_document", "server_busy", "storage"] {
        let error = PackageError::from(YjsCallError::new(code, "what failed"));
        assert_eq!((error.code, error.message.as_str()), (code, "what failed"));
    }
    let partial = YjsCallError::PartialApply { cause: YjsErrorCode::ReadOnly, seq: 4, applied: 1, slices: 3 };
    let error = PackageError::from(partial);
    assert_eq!(error.code, "partial_apply");
    assert_eq!(error.message, "1 of 3 slices are committed, up to sequence 4; the next one failed with read_only");
}

/// U3 (ruling 66, inverted): a field of a package that is not a peer is allowed, and the call is logged once.
#[tokio::test]
async fn a_field_of_a_package_that_is_not_a_peer_is_logged() {
    let (captured, ()) = ferrobase_testlog::capture_async(async {
        let scene = scene().await;
        let yjs = scene.cx.yjs();
        yjs.apply(&target_of("notes/docs", "d2"), first(9, "from fbtest"), None, None).await.unwrap();
        assert_eq!(scene.text("d2"), "from fbtest");
        // A call on its own field writes no line.
        scene.apply(first(7, "own")).await;
    })
    .await;
    let lines = captured.events_named("a yjs call on a field of another package");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!((lines[0].field("package"), lines[0].field("owner")), (Some("fbtest"), Some("notes")));
    assert_eq!(lines[0].level, tracing::Level::INFO);
    assert!(!format!("{lines:?}").contains("from fbtest"), "no content: {lines:?}");
}

/// U4.
#[tokio::test]
async fn a_rust_apply_with_a_new_block_of_the_server_id_is_invalid_update() {
    let scene = scene().await;
    let server = server_client_id(scene.built.server.database.database_id().unwrap());
    let refused = scene.cx.yjs().apply(&target("d1"), first(server, "x"), None, None).await;
    assert_eq!(code_of(refused), "invalid_update");
    assert_eq!(scene.rows("d1").len(), 0);
    // The check refuses it: the block never reaches the engine.
    assert_eq!(scene.built.server.hub.rooms().poisons(), 0);
}

/// U5 (ruling 29).
#[tokio::test]
async fn a_large_rust_apply_is_sent_as_slices() {
    let scene = scene().await;
    scene.apply(first(7, "a")).await;
    let body = large(false);
    let slices = split_update(&body, SLICE_BYTES, &scene.stored("d1").state_vector().unwrap()).unwrap();
    assert!(body.len() > 1_000_000 && slices.len() >= 4, "{} bytes in {}", body.len(), slices.len());
    let count = u32::try_from(slices.len()).unwrap();
    let database = scene.built.server.database.clone();

    // A failure of slice 2 keeps slice 1.
    let rooms = scene.built.server.hub.rooms();
    let first_gate = rooms.hold_next_append();
    let (yjs, update) = (scene.cx.yjs(), body.clone());
    let call = ferrobase_spawn::spawn(async move { yjs.apply(&target("d1"), update, None, None).await });
    guard("slice 1", first_gate.reached()).await;
    let second_gate = rooms.hold_next_append();
    first_gate.release();
    guard("slice 2", second_gate.reached()).await;
    database.mark_yjs_append_fault();
    second_gate.release();
    let failure = guard("the apply", call).await.unwrap().unwrap_err();
    assert_eq!(failure, YjsCallError::PartialApply { cause: YjsErrorCode::Storage, seq: 2, applied: 1, slices: count });
    assert_eq!(scene.rows("d1").len(), 2);

    let mut watcher = watch(&scene.built, &document_of("d1")).await;
    let seq = scene.apply(body.clone()).await;
    assert_eq!(seq, 2 + u64::from(count));
    assert!(scene.rows("d1").iter().all(|row| row.len() <= SLICE_BYTES));
    watcher.expect(slices.len(), false).await;
    assert_eq!(watcher.text("t"), scene.text("d1"));
    assert_eq!(scene.text("d1"), text_of(&[first(7, "a"), body], "t"));
}

/// The versions, the restore and the state at a sequence.
#[tokio::test]
async fn a_rust_package_keeps_and_restores_versions() {
    let scene = scene().await;
    let yjs = scene.cx.yjs();
    let target = target("d1");
    scene.apply(first(7, "a")).await;
    let (version, seq) = yjs.create_version(&target, Some("one".into()), NewVersionKind::Manual).await.unwrap();
    assert_eq!(seq, 1);
    let (auto, _) = yjs.create_version(&target, None, NewVersionKind::Auto).await.unwrap();
    scene.apply(item(7, 1, At::After(7, 0), "b")).await;
    let versions = yjs.versions(&target).await.unwrap();
    let mut listed: Vec<(VersionKind, Option<String>)> = versions.into_iter().map(|version| (version.kind, version.label)).collect();
    // The two have one sequence and one time, so their order is that of their ids.
    listed.sort_by(|one, other| one.1.cmp(&other.1));
    assert_eq!(listed, [(VersionKind::Auto, None), (VersionKind::Manual, Some("one".to_string()))]);
    let (old, _) = yjs.state(&target, Some(1)).await.unwrap();
    assert_eq!(text_of(&[old.to_vec()], "t"), "a");
    assert_eq!(code_of(yjs.restore(&target, &version, Some(1)).await), "stale_revision");
    assert_eq!(yjs.restore(&target, &version, Some(2)).await.unwrap(), 3);
    assert_eq!(scene.text("d1"), "a");
    assert!(yjs.delete_version(&target, &auto).await.unwrap());
    assert!(!yjs.delete_version(&target, &auto).await.unwrap());
}

/// A share token is of a share row of the package.
#[tokio::test]
async fn a_rust_package_shares_a_document() {
    let scene = scene().await;
    scene.apply(first(7, "shared")).await;
    let soon = ferrobase_data::Clock::now_ms(&*scene.built.clock) + 3_600_000;
    let row = |collection: &str, name: &str| (CollectionName::parse(collection).unwrap(), RowId::from(test_id(name)));
    let yjs = scene.cx.yjs();
    let token = yjs.share_token(&target("d1"), ShareRole::Read, row("fbtest/items", "s1"), soon).await.unwrap();
    let (mut client, ready) = Client::hello_with_share(scene.built.server.port, &token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let document = ulid_bytes(&DocumentId::from(document_of("d1"))).unwrap();
    client.send_yjs(&YjsFrame { kind: FrameKind::StateRequest, document, seq: 0, payload: Bytes::from(vec![0]) }).await;
    let reply = client.next_binary().await;
    let state = read_state_reply(&reply.payload).unwrap();
    assert_eq!((state.read_only, text_of(&[state.diff.to_vec()], "t")), (true, "shared".to_string()));
    let refused = yjs.share_token(&target("d1"), ShareRole::Read, row("notes/shares", "s2"), soon).await;
    assert_eq!(code_of(refused), "not_allowed");
}

/// Ruling 70: a trigger takes a `yjs` field of its package, one for each field, with a delay of at least 1 s.
#[tokio::test]
async fn a_wrong_rust_trigger_is_refused() {
    let scene = scene().await;
    let schema = scene.built.server.database.schema();
    let trigger =
        |field: &'static str, delay: Option<Duration>| RustYjsTrigger { field, delay, handler: Arc::new(|_| Box::pin(async { Ok(()) })) };
    let code = |triggers: &[RustYjsTrigger]| check_yjs_triggers("fbtest", triggers, &schema).err().map(|error| error.code);
    let good = trigger("fbtest/docs.body", Some(Duration::from_secs(1)));
    assert_eq!(check_yjs_triggers("fbtest", std::slice::from_ref(&good), &schema).unwrap().len(), 1);
    for field in ["fbtest/docs.mode", "fbtest/docs", "fbtest/missing.body", "notes/docs.body"] {
        assert_eq!(code(&[trigger(field, None)]), Some("yjs_trigger_field"), "{field}");
    }
    assert_eq!(code(&[trigger("fbtest/docs.body", Some(Duration::from_millis(999)))]), Some("yjs_trigger_delay"));
    assert_eq!(code(&[good.clone(), good]), Some("yjs_trigger_taken"));
}

/// The server of the binary with `fbtest` active, and the lines of its log.
fn serve(app: &std::path::Path, data: &std::path::Path) -> (common::Server, std::sync::mpsc::Receiver<String>) {
    let app = app.to_str().unwrap();
    let data = data.to_str().unwrap();
    let mut command = common::ferrobase_test(&["serve", "--app", app, "--data", data, "--port", "0", "--public-url", PUBLIC_URL]);
    command.env("FERROBASE_PKG_FBTEST_TOKEN", "t1").env("RUST_LOG", "info");
    let mut server = common::start_command(command.stderr(Stdio::piped()));
    let stderr = BufReader::new(server.child.stderr.take().unwrap());
    let (sent, lines) = std::sync::mpsc::channel();
    drop(ferrobase_log::spawn_thread(move || {
        for line in stderr.lines().map_while(Result::ok) {
            // The test can end first.
            let _ = sent.send(line);
        }
    }));
    (server, lines)
}

fn post(server: &common::Server, path: &str, body: &Value) {
    let request = ureq::post(&format!("{}{path}", server.url)).set("content-type", "application/json");
    match request.send_string(&body.to_string()) {
        Ok(_) => {}
        Err(ureq::Error::Status(code, response)) => panic!("{path}: {code} {}", response.into_string().unwrap()),
        Err(error) => panic!("{path}: {error}"),
    }
}

/// The start of the binary: a context has the documents, and a start runs the pending trigger of a Rust package.
#[test]
fn a_start_runs_the_pending_trigger_of_a_rust_package() {
    let app = common::example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).unwrap();
    let data = ferrobase_testlog::private_tempdir();

    let (server, _lines) = serve(app.path(), data.path());
    let row = json!({"id": test_id("d1"), "body": document_of("d1"), "mode": ""});
    post(&server, "/api/fbtest/data/write", &json!({"op": {"type": "insert", "collection": "fbtest/docs", "row": row}}));
    post(&server, "/api/fbtest/yjs/apply", &json!({"id": test_id("d1")}));
    drop(server);

    let (server, lines) = serve(app.path(), data.path());
    loop {
        match lines.recv_timeout(HANG_GUARD) {
            Ok(line) if line.contains(TRIGGER_RAN) => break,
            Ok(_) => {}
            Err(error) => panic!("the trigger did not run in {HANG_GUARD:?}: {error}"),
        }
    }
    drop(server);
}
