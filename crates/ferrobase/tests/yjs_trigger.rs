//! `yjs.onAppend`, the after-append trigger (spec 2d section 15.3; plan 2d-3 Task 16, G1 to G7; rulings 18, 19, 70).
//!
//! The scene is the pool of the fixture app `tests/fixtures/yjs_trigger` with a hub and a job runner. The delay runs on
//! the test clock. A test waits for the end of a job run, or for the end of a pass of the writer over a trigger that was
//! due. No sleep, no poll, no bound on elapsed time.
use std::{future::Future, sync::Arc, time::Duration};

use ferrobase_data::{
    Clock as _, CollectionName, FrozenTimer, PackageName, RowId, Schema,
    yjs::{AppendBatch, BatchSource, DocTarget, DocumentId},
};
use ferrobase_js::{JobSettings, Pool, PoolSettings};
use ferrobase_sync::{
    limits::YjsLimits,
    rooms::AppendOptions,
    test_support::{CORE_SCHEMA, HANG_GUARD, test_id},
};
use futures_util::FutureExt as _;
use serde_json::{Value, json};

use crate::server_code::{self, Built};

const FIXTURE: &str = "yjs_trigger";
const DELAY: Duration = Duration::from_secs(1);

/// A change of the text of the server code of the fixture.
type Edit = fn(&str) -> String;

async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

fn pool_settings() -> PoolSettings {
    PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 2, route_calls: 4, after_calls: 4, ..PoolSettings::default() }
}

/// A copy of the fixture with `edit` applied to its server code.
fn app_with(edit: Edit) -> tempfile::TempDir {
    let app = server_code::fixture_copy(FIXTURE);
    let path = app.path().join("packages/notes/server/index.ts");
    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, edit(&source)).unwrap();
    app
}

async fn schemas(app: &std::path::Path) -> (String, String) {
    let notes = server_code::compiled_schema(app).await;
    let script = ferrobase_build::build_schema_bundle(app, "other").await.unwrap();
    let other = ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&script, ferrobase_js::LOAD_LIMIT));
    (notes, other.await.unwrap().unwrap())
}

struct Scene {
    built: Built,
}

fn document(name: &str) -> DocumentId {
    DocumentId::from(test_id(&format!("b{name}")))
}

fn target(name: &str) -> DocTarget {
    DocTarget { collection: CollectionName::parse("notes/docs").unwrap(), record: RowId::from(test_id(name)), field: "body".into() }
}

/// An update of one string item of `client` at clock 0 in the root `t`.
fn item(client: u8) -> Vec<u8> {
    vec![1, 1, client, 0, 4, 1, 1, b't', 1, b'a', 0]
}

/// A scene with the document `d1` whose row has the mode `mode`.
async fn scene_of(edit: Edit, mode: &str, jobs: fn(JobSettings) -> JobSettings) -> Scene {
    let app = app_with(edit);
    let bundle = server_code::built_bundle(app.path()).await;
    let (notes, other) = schemas(app.path()).await;
    let pool = pool_settings();
    let jobs = jobs(JobSettings::for_pool(&pool));
    let built = server_code::start_built_of(app, &[("notes", &notes), ("other", &other)], bundle, pool, jobs).await;
    ferrobase::yjs_service::attach(&built.pool, &built.server.hub, &built.server.database);
    let row = json!({"id": test_id("d1"), "body": document("d1").as_str(), "mode": mode});
    built.server.write_full(json!([{"op": "insert", "collection": "notes/docs", "row": row}])).unwrap();
    Scene { built }
}

async fn scene(mode: &str) -> Scene {
    scene_of(str::to_string, mode, |jobs| jobs).await
}

/// A scene with the writer started (an append of server code to `d1`) and a second document `d2` with no room.
async fn scene_with_d2() -> Scene {
    let scene = scene("").await;
    scene.append(7).await;
    let row = json!({"id": test_id("d2"), "body": document("d2").as_str(), "mode": ""});
    scene.built.server.write_full(json!([{"op": "insert", "collection": "notes/docs", "row": row}])).unwrap();
    scene
}

impl Scene {
    /// Server code appends one item of `client` to `d1`; no job makes it.
    async fn append(&self, client: u8) {
        let options = AppendOptions { expect_seq: None, version_label: None, check_server_id: false, source: BatchSource::Server };
        guard("an append", self.built.server.hub.rooms().server_append(&target("d1"), item(client), options)).await.unwrap();
        assert!(self.deadline().is_some(), "the append starts the delay");
    }

    /// A row transaction appends one item of `client` to the document of `name`, and the rooms get its notice.
    fn transaction_append(&self, name: &str, client: u8) {
        let batch = AppendBatch {
            document: document(name),
            data: item(client),
            source: BatchSource::Server,
            expect_seq: None,
            version: None,
            database_id: None,
        };
        let appended = self.built.server.database.yjs_append(vec![batch]).unwrap();
        self.built.server.hub.rooms().store_notice(&appended);
    }

    fn now(&self) -> i64 {
        self.built.clock.now_ms()
    }

    fn deadline(&self) -> Option<i64> {
        self.built.server.hub.rooms().trigger_deadline(&document("d1"))
    }

    fn advance(&self, by: Duration) {
        self.built.clock.advance(by);
    }

    /// The delay of the running trigger passes, and the pass that enqueues ends.
    async fn due(&self, passes: usize) {
        self.built.server.hub.rooms().until("the trigger timer", |rooms| rooms.trigger_deadline(&document("d1")).is_some()).await;
        self.advance(DELAY);
        self.passes(passes).await;
    }

    async fn passes(&self, passes: usize) {
        self.built.server.hub.rooms().until("the trigger passes", |rooms| rooms.trigger_passes() >= passes).await;
    }

    async fn ended(&self, runs: u64) {
        guard("the job runs", self.built.jobs.ended_for_tests(runs)).await;
    }

    /// (seq, notified_seq) of the document.
    fn marks(&self) -> (u64, u64) {
        let loaded = self.built.server.database.yjs_load(&document("d1")).unwrap();
        (loaded.seq, loaded.notified_seq)
    }

    /// The events of the runs that ended with no error, by their `seq`.
    fn runs(&self) -> Vec<(u64, u64)> {
        let events: Vec<String> = self
            .built
            .server
            .database
            .read_for_tests(|conn| conn.prepare("SELECT event FROM notes_runs")?.query_map([], |row| row.get(0))?.collect::<Result<_, _>>())
            .unwrap();
        let mut runs: Vec<(u64, u64)> = events
            .iter()
            .map(|event| {
                let event: Value = serde_json::from_str(event).unwrap();
                assert_eq!(event["target"], json!({"collection": "notes/docs", "id": test_id("d1"), "field": "body"}));
                (event["seq"].as_u64().unwrap(), event["fromSeq"].as_u64().unwrap())
            })
            .collect();
        runs.sort_unstable();
        runs
    }

    /// The states of the rows of `_jobs`.
    fn jobs(&self) -> Vec<String> {
        self.built
            .server
            .database
            .read_for_tests(|conn| conn.prepare("SELECT state FROM _jobs")?.query_map([], |row| row.get(0))?.collect::<Result<_, _>>())
            .unwrap()
    }
}

/// A swap of the server code while the runner holds the place of a run: the runner read the number of the code before
/// the place, so the run records nothing for the new code.
#[tokio::test]
async fn a_run_whose_place_is_from_before_a_swap_records_nothing() {
    let scene = scene("").await;
    scene.built.jobs.hold_places_for_tests();
    scene.append(7).await;
    scene.due(1).await;
    guard("the place", scene.built.jobs.held_places_for_tests(1)).await;
    scene.built.server.hub.forget_trigger_runs();
    scene.built.jobs.release_places_for_tests();
    scene.ended(1).await;
    assert_eq!(scene.runs(), vec![(1, 0)]);
    assert_eq!(scene.built.server.hub.rooms().trigger_tried(&document("d1")), 0);
}

/// The wait of `/_test/jobs-idle` for the triggers: a timer that is not due holds it not, and a due one holds it until
/// its job is enqueued, also while the writer is in the pass.
#[tokio::test]
async fn the_idle_wait_of_the_triggers_ends_after_the_due_job_is_enqueued() {
    let scene = scene("").await;
    scene.append(7).await;
    let rooms = scene.built.server.hub.rooms();
    guard("idle with a timer that is not due", rooms.triggers_idle()).await;
    assert_eq!(rooms.trigger_passes(), 0);
    let gate = rooms.hold_next_trigger_enqueue();
    scene.advance(DELAY);
    let mut idle = std::pin::pin!(rooms.triggers_idle());
    assert!(idle.as_mut().now_or_never().is_none(), "a trigger is due");
    guard("the pass", gate.reached()).await;
    assert!(idle.as_mut().now_or_never().is_none(), "the pass has not enqueued the job");
    gate.release();
    guard("idle", idle).await;
    assert_eq!(rooms.trigger_passes(), 1);
}

/// G1: three appends inside the delay make one job, with `fromSeq` 0 and `seq` 3.
#[tokio::test]
async fn the_trigger_runs_after_the_delay_once() {
    let scene = scene("").await;
    scene.append(7).await;
    assert_eq!(scene.deadline(), Some(scene.now() + 1_000), "the append starts the delay");
    scene.advance(DELAY - Duration::from_millis(1));
    scene.append(8).await;
    assert_eq!(scene.deadline(), Some(scene.now() + 1_000), "the next append starts the delay again");
    scene.advance(DELAY - Duration::from_millis(1));
    scene.append(9).await;
    assert_eq!(scene.jobs(), Vec::<String>::new(), "no job before the delay ends");
    scene.due(1).await;
    scene.ended(1).await;
    assert_eq!(scene.runs(), vec![(3, 0)]);
    assert_eq!(scene.marks(), (3, 3));
    assert_eq!(scene.jobs(), Vec::<String>::new());
    assert_eq!(scene.deadline(), None);
}

/// With no `delayMs`, the delay is `yjs.appendDelayMs`.
#[tokio::test]
async fn the_default_delay_is_the_setting() {
    let scene = scene_of(|source| source.replace("{ delayMs: 1_000 }", "{}"), "", |jobs| jobs).await;
    scene.append(7).await;
    let delay = i64::try_from(YjsLimits::default().append_delay.as_millis()).unwrap();
    assert_eq!(scene.deadline(), Some(scene.now() + delay));
}

/// An append of a row transaction starts the delay too: for a document with a room and for one with none.
#[tokio::test]
async fn an_append_of_a_transaction_starts_the_delay() {
    let scene = scene("").await;
    // The append of server code loads the room of `d1` and starts the writer.
    scene.append(7).await;
    scene.due(1).await;
    scene.ended(1).await;
    scene.transaction_append("d1", 8);
    scene.due(2).await;
    scene.ended(2).await;
    assert_eq!(scene.runs(), vec![(1, 0), (2, 1)]);

    let row = json!({"id": test_id("d2"), "body": document("d2").as_str(), "mode": ""});
    scene.built.server.write_full(json!([{"op": "insert", "collection": "notes/docs", "row": row}])).unwrap();
    scene.transaction_append("d2", 7);
    let rooms = scene.built.server.hub.rooms();
    rooms.until("the trigger timer of d2", |rooms| rooms.trigger_deadline(&document("d2")).is_some()).await;
    scene.advance(DELAY);
    scene.ended(3).await;
    assert_eq!(scene.built.server.database.yjs_load(&document("d2")).unwrap().notified_seq, 1);
}

/// G2: an append during a run makes one more job after it ends.
#[tokio::test]
async fn appends_during_a_run_make_one_more_job() {
    let scene = scene("").await;
    scene.built.jobs.hold_claims_for_tests();
    scene.append(7).await;
    scene.due(1).await;
    guard("the claim", scene.built.jobs.held_claims_for_tests(1)).await;
    scene.append(8).await;
    scene.append(9).await;
    scene.due(2).await;
    assert_eq!(scene.jobs(), vec!["running".to_string()], "one job at a time for a document");
    scene.built.jobs.release_claims_for_tests();
    scene.ended(2).await;
    assert_eq!(scene.runs(), vec![(1, 0), (3, 1)]);
    assert_eq!(scene.marks(), (3, 3));
    assert_eq!(scene.jobs(), Vec::<String>::new());
}

/// An append of another source before the handler's own apply is still notified (ruling 19).
#[tokio::test]
async fn an_append_between_the_enqueue_and_the_own_apply_is_notified() {
    let scene = scene("apply").await;
    scene.built.jobs.hold_claims_for_tests();
    scene.append(7).await;
    scene.due(1).await;
    guard("the claim", scene.built.jobs.held_claims_for_tests(1)).await;
    scene.append(8).await;
    scene.built.jobs.release_claims_for_tests();
    scene.ended(1).await;
    assert_eq!(scene.marks(), (3, 1), "the append of the other source is not marked");
    scene.due(2).await;
    scene.ended(2).await;
    assert_eq!(scene.runs(), vec![(1, 0), (3, 1)]);
    assert_eq!(scene.marks(), (4, 4));
}

/// G3: a run that fails leaves the mark, and the job runs again.
#[tokio::test]
async fn a_failed_handler_runs_again_and_notified_stays() {
    let scene = scene("fail").await;
    scene.append(7).await;
    scene.due(1).await;
    scene.ended(1).await;
    assert_eq!(scene.marks(), (1, 0), "a run that fails does not mark");
    assert_eq!(scene.jobs(), vec!["waiting".to_string()]);
    scene.advance(Duration::from_secs(10));
    scene.ended(2).await;
    assert_eq!(scene.marks(), (1, 1));
    assert_eq!(scene.runs(), vec![(1, 0)]);
}

/// A job that failed for good leaves the document for the next start, and the appends during it make one more job.
#[tokio::test]
async fn appends_during_a_job_that_fails_for_good_make_one_more_job() {
    let scene = scene_of(str::to_string, "fail", |jobs| JobSettings { attempts: 1, ..jobs }).await;
    scene.built.jobs.hold_claims_for_tests();
    scene.append(7).await;
    scene.due(1).await;
    guard("the claim", scene.built.jobs.held_claims_for_tests(1)).await;
    scene.append(8).await;
    scene.due(2).await;
    scene.built.jobs.release_claims_for_tests();
    scene.ended(2).await;
    assert_eq!(scene.marks(), (2, 0));
    assert_eq!(scene.jobs(), vec!["failed".to_string(), "failed".to_string()], "one more job, and no loop");
}

/// A handler that appends and then fails makes no loop: the failed job's own appends are not enqueued again.
#[tokio::test]
async fn a_handler_that_appends_and_fails_for_good_is_not_enqueued_again() {
    let scene = scene_of(str::to_string, "applyFail", |jobs| JobSettings { attempts: 1, ..jobs }).await;
    scene.append(7).await;
    scene.due(1).await;
    scene.ended(1).await;
    // The own append started the delay again.
    scene.due(2).await;
    assert_eq!(scene.jobs(), vec!["failed".to_string()]);
    assert_eq!(scene.marks(), (2, 0));
    // An append of another source gets a job again.
    scene.append(8).await;
    scene.due(3).await;
    scene.ended(2).await;
    assert_eq!(scene.jobs(), vec!["failed".to_string(), "failed".to_string()]);
}

/// As above, with a retry: the appends of each attempt are the job's own.
#[tokio::test]
async fn the_appends_of_each_attempt_are_the_jobs_own() {
    let scene = scene_of(str::to_string, "applyFail", |jobs| JobSettings { attempts: 2, ..jobs }).await;
    scene.append(7).await;
    scene.due(1).await;
    scene.ended(1).await;
    scene.due(2).await;
    // The second attempt comes after the retry delay.
    scene.advance(Duration::from_secs(10));
    scene.ended(2).await;
    scene.due(3).await;
    assert_eq!(scene.jobs(), vec!["failed".to_string()]);
    assert_eq!(scene.marks(), (3, 0));
}

/// A job that ends while a pass reads the store does not get a second job with its old `fromSeq`.
#[tokio::test]
async fn a_job_that_ends_during_a_pass_is_not_enqueued_two_times() {
    let scene = scene("").await;
    scene.built.jobs.hold_claims_for_tests();
    scene.append(7).await;
    scene.due(1).await;
    guard("the claim", scene.built.jobs.held_claims_for_tests(1)).await;
    let rooms = scene.built.server.hub.rooms();
    let gate = rooms.hold_next_trigger_enqueue();
    scene.append(8).await;
    scene.advance(DELAY);
    // The pass waits at the gate after its read, or it saw the job and ended.
    guard("the pass", async {
        tokio::select! {
            () = gate.reached() => {}
            () = rooms.until("the second pass", |rooms| rooms.trigger_passes() >= 2) => {}
        }
    })
    .await;
    scene.built.jobs.release_claims_for_tests();
    scene.ended(1).await;
    gate.release();
    scene.passes(2).await;
    scene.ended(2).await;
    assert_eq!(scene.runs(), vec![(1, 0), (2, 1)]);
}

/// Ruling 72 (N1): a job that fails for good while a pass reads gets no second job.
#[tokio::test]
async fn a_job_that_fails_during_the_read_of_a_pass_is_not_enqueued_again() {
    let scene = scene_of(str::to_string, "fail", |jobs| JobSettings { attempts: 1, ..jobs }).await;
    let rooms = scene.built.server.hub.rooms();
    scene.built.jobs.hold_claims_for_tests();
    scene.append(7).await;
    scene.due(1).await;
    guard("the claim", scene.built.jobs.held_claims_for_tests(1)).await;
    let gate = rooms.hold_next_trigger_read();
    scene.built.server.hub.enqueue_pending_triggers();
    gate.reached().await;
    scene.built.jobs.release_claims_for_tests();
    scene.ended(1).await;
    gate.release();
    // The enqueue, the held pass and the pass after the end of the job.
    scene.passes(3).await;
    assert_eq!(scene.jobs(), vec!["failed"]);
}

/// Ruling 72: a swap of the server code forgets the tried sequences, and a run that started before it records nothing.
#[tokio::test]
async fn a_run_from_before_a_swap_records_nothing() {
    let scene = scene("").await;
    let rooms = scene.built.server.hub.rooms();
    let before = rooms.trigger_epoch();
    rooms.set_trigger_tried(&document("d1"), 3, before);
    assert_eq!(rooms.trigger_tried(&document("d1")), 3);
    scene.built.server.hub.forget_trigger_runs();
    assert_eq!(rooms.trigger_tried(&document("d1")), 0);
    rooms.set_trigger_tried(&document("d1"), 3, before);
    assert_eq!(rooms.trigger_tried(&document("d1")), 0);
    rooms.set_trigger_tried(&document("d1"), 4, rooms.trigger_epoch());
    assert_eq!(rooms.trigger_tried(&document("d1")), 4);
}

/// A busy read of a row transaction's append starts the delay: the pass reads again.
#[tokio::test]
async fn a_busy_read_of_an_append_starts_the_delay() {
    let scene = scene_with_d2().await;
    let rooms = scene.built.server.hub.rooms();
    rooms.fail_next_trigger_read(true);
    scene.transaction_append("d2", 7);
    scene.passes(1).await;
    assert_eq!(rooms.trigger_deadline(&document("d2")), Some(scene.now() + 30_000));
}

/// Another failure of that read is logged, with the document and the code only.
#[tokio::test]
async fn a_failed_read_of_an_append_is_logged() {
    // The capture starts before the scene: a task keeps the subscriber of the code that spawns it, so a writer task
    // that starts before the capture sends its events to the global subscriber of another test, when one is installed.
    let (captured, scene) = ferrobase_testlog::capture_async(async {
        let scene = scene_with_d2().await;
        scene.built.server.hub.rooms().fail_next_trigger_read(false);
        scene.transaction_append("d2", 7);
        scene.passes(1).await;
        scene
    })
    .await;
    let rooms = scene.built.server.hub.rooms();
    let events = captured.events_named("the append of a trigger was not read");
    assert_eq!(events.len(), 1, "{:?}", captured.events);
    assert_eq!(events[0].level, tracing::Level::WARN);
    let fields: Vec<(&str, &str)> = events[0].fields.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    assert_eq!(fields, vec![("code", "storage"), ("document", document("d2").as_str())]);
    assert_eq!(rooms.trigger_deadline(&document("d2")), None);
}

/// G4: a stop before the job; the next start enqueues it.
#[tokio::test]
async fn a_restart_enqueues_pending_documents() {
    let scene = scene("").await;
    scene.append(7).await;
    assert!(scene.deadline().is_some(), "the delay runs at the stop");
    let built = scene.built.restart().await;
    ferrobase::yjs_service::attach(&built.pool, &built.server.hub, &built.server.database);
    let scene = Scene { built };
    assert_eq!(scene.jobs(), Vec::<String>::new());
    scene.built.server.hub.enqueue_pending_triggers();
    scene.passes(1).await;
    scene.ended(1).await;
    assert_eq!(scene.runs(), vec![(1, 0)]);
    assert_eq!(scene.marks(), (1, 1));
}

/// G5: the append of the handler's own job does not trigger it again.
async fn own_append_does_not_trigger(mode: &str, seq: u64) {
    let scene = scene(mode).await;
    scene.append(7).await;
    scene.due(1).await;
    scene.ended(1).await;
    assert_eq!(scene.marks(), (seq, seq));
    // The own append started the delay again; its end finds nothing to notify.
    scene.due(2).await;
    assert_eq!(scene.jobs(), Vec::<String>::new());
    assert_eq!(scene.runs(), vec![(1, 0)]);
}

#[tokio::test]
async fn the_handlers_own_apply_does_not_trigger_again() {
    own_append_does_not_trigger("apply", 2).await;
}

#[tokio::test]
async fn the_handlers_own_apply_in_a_transaction_does_not_trigger_again() {
    own_append_does_not_trigger("applyTx", 2).await;
}

#[tokio::test]
async fn two_own_applies_of_one_run_do_not_trigger_again() {
    own_append_does_not_trigger("applyTwice", 3).await;
}

/// The error of the load of the server code with `edit`.
async fn load_error(edit: Edit) -> String {
    let app = app_with(edit);
    let bundle = server_code::built_bundle(app.path()).await;
    let (notes, other) = schemas(app.path()).await;
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap();
    for (package, json) in [("notes", notes), ("other", other)] {
        schema.merge(Schema::from_compiled(&PackageName::parse(package).unwrap(), &json).unwrap()).unwrap();
    }
    let (settings, schema, timer) = (pool_settings(), Arc::new(schema), Arc::new(FrozenTimer::new()));
    let started = ferrobase_log::spawn_blocking(move || Pool::start_with_timer(bundle, schema, settings, timer)).await.unwrap();
    match started {
        Ok(_) => "the server code loaded".to_string(),
        Err(error) => error.to_string(),
    }
}

/// The twin of the refusals below: the fixture loads.
#[tokio::test]
async fn one_trigger_loads() {
    assert_eq!(load_error(str::to_string).await, "the server code loaded");
}

/// G6: a second trigger of a field is a load error.
#[tokio::test]
async fn a_second_trigger_is_a_load_error() {
    let error = load_error(|source| format!("{source}\nyjs.onAppend('notes/docs.body', async () => {{}})\n")).await;
    assert!(error.contains("yjs_trigger_taken"), "{error}");
}

/// Ruling 70: a package registers the trigger of its own `yjs` field only.
#[tokio::test]
async fn a_trigger_of_a_field_that_is_not_an_own_yjs_field_is_a_load_error() {
    let edits: [Edit; 4] = [
        |source| source.replace("'notes/docs.body',", "'other/docs.body',"),
        |source| source.replace("'notes/docs.body',", "'notes/docs.mode',"),
        |source| source.replace("'notes/docs.body',", "'notes/docs.none',"),
        |source| source.replace("'notes/docs.body',", "'notes/docs',"),
    ];
    for edit in edits {
        let error = load_error(edit).await;
        assert!(error.contains("not a `yjs` field of the package notes"), "{error}");
    }
}

/// `delayMs` is a whole number of at least 1,000, and the handler is a function.
#[tokio::test]
async fn a_bad_delay_or_handler_is_a_load_error() {
    let edits: [Edit; 3] = [
        |source| source.replace("delayMs: 1_000", "delayMs: 999"),
        |source| source.replace("delayMs: 1_000", "delayMs: 1500.5"),
        |source| source.replace("delayMs: 1_000", "delayMs: '2000'"),
    ];
    for edit in edits {
        let error = load_error(edit).await;
        assert!(error.contains("delayMs"), "{error}");
    }
    let error = load_error(|source| format!("{source}\nyjs.onAppend('notes/docs.body', 1)\n")).await;
    assert!(error.contains("is not a function"), "{error}");
}

/// The job of a trigger is not a job of `jobs.define`: a schedule cannot run it.
#[tokio::test]
async fn a_schedule_of_a_trigger_job_is_a_load_error() {
    let error = load_error(|source| {
        format!("import {{ cron }} from 'ferrobase:server'\n{source}\ncron.schedule('again', '* * * * *', 'yjs:notes/docs.body')\n")
    })
    .await;
    assert!(error.contains("which no jobs.define defines"), "{error}");
}

/// Server code cannot enqueue the job of a trigger.
#[tokio::test]
async fn server_code_cannot_enqueue_the_trigger_job() {
    let scene = scene("enqueue").await;
    scene.append(7).await;
    scene.due(1).await;
    scene.ended(1).await;
    assert_eq!(scene.runs(), vec![(1, 0)]);
}

/// G7: a park runs a trigger that waits for its delay.
#[tokio::test]
async fn park_runs_a_pending_trigger_first() {
    let scene = scene_of(|source| source.replace("delayMs: 1_000", "delayMs: 3_600_000"), "", |jobs| jobs).await;
    scene.append(7).await;
    assert_eq!(scene.deadline(), Some(scene.now() + 3_600_000));
    scene.advance(YjsLimits::default().park_after);
    scene.passes(1).await;
    scene.ended(1).await;
    assert_eq!(scene.runs(), vec![(1, 0)]);
    assert_eq!(scene.deadline(), None);
}
