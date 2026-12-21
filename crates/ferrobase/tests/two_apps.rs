//! Two apps in one process do not see each other (plan 9-0, Task 4, ruling 9; master spec: "One org never sees the data,
//! memory or state of another org"). Each test starts two `serve_until` in this process, A and B, each on its own copy of
//! the example and its own data directory, with port 0 and its own engine counts. The copy has the server code of
//! `tests/fixtures/two_apps` (a `kv` route and a job that writes a row). Each assertion is made in both directions, and
//! each "does not see" has a twin that sees the item in its own app, so a test that wrote nothing cannot pass.
//!
//! Log isolation is not covered: until plan 9-1, the logs of two apps in one process mix (ruling 8).
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. A test waits on a frame, a `pong` or
//! the end of a serve; `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{
    connect_as, copy_dir, example_copy,
    in_process::{port_of, serve_counted},
    private_dir, token_for,
};
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use serde_json::{Value, json};

/// The user of each socket. Each app has its own row of this user, with the same id.
const USER: &str = "alice";

/// One app of a test: a serve in this process.
struct App {
    name: &'static str,
    port: u16,
    /// The data directory that the test reads and gives to `connect_as`.
    data: PathBuf,
    counts: Arc<EngineCounts>,
    server: tokio::task::JoinHandle<anyhow::Result<()>>,
    stop: tokio::sync::oneshot::Sender<()>,
    /// The copy of the app and the data directory, kept to the end of the test.
    dirs: (tempfile::TempDir, tempfile::TempDir),
}

impl App {
    /// Stops the serve in order and asserts that it ended with no error.
    async fn stop(self) -> (PathBuf, (tempfile::TempDir, tempfile::TempDir)) {
        let _ = self.stop.send(());
        let ended = tokio::time::timeout(HANG_GUARD, self.server).await.expect("the serve stopped").unwrap();
        assert!(ended.is_ok(), "{} stops in order with no error: {ended:?}", self.name);
        (self.data, self.dirs)
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}/api/notes{path}", self.port)
    }
}

/// A copy of the example with the server code of the fixture `two_apps`.
fn two_apps_example() -> tempfile::TempDir {
    let app = example_copy();
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/two_apps"), app.path());
    let index = app.path().join("packages/notes/server/index.ts");
    let source = std::fs::read_to_string(&index).unwrap();
    std::fs::write(&index, source + "import './two-apps'\n").unwrap();
    app
}

/// Starts A and B, each on its own copy, data directory and engine counts, and waits for both ready lines.
async fn start_two() -> (App, App) {
    let start = |name| {
        let (app, data) = (two_apps_example(), private_dir());
        let counts = EngineCounts::new();
        let (server, url, stop) = serve_counted(app.path(), data.path(), &counts);
        (name, data.path().to_path_buf(), counts, server, url, stop, (app, data))
    };
    let mut apps = Vec::new();
    for (name, data, counts, server, url, stop, dirs) in [start("A"), start("B")] {
        let url = tokio::time::timeout(HANG_GUARD, url).await.unwrap_or_else(|_| panic!("{name} is ready")).unwrap();
        apps.push(App { name, port: port_of(&url), data, counts, server, stop, dirs });
    }
    let b = apps.pop().unwrap();
    let a = apps.pop().unwrap();
    (a, b)
}

/// The insert of a note `id` of the user.
fn note(id: &str) -> Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(id), "title": id, "private": false, "owner": test_id(USER)}}])
}

/// A JSON request to a public route of the fixture, off the runtime of the test (`ureq` blocks).
async fn call(url: String, body: Option<Value>) -> Value {
    ferrobase_log::spawn_blocking(move || {
        let answer = match body {
            Some(body) => ureq::post(&url).set("content-type", "application/json").send_string(&body.to_string()),
            None => ureq::get(&url).call(),
        };
        let text = answer.unwrap_or_else(|error| panic!("{url}: {error}")).into_string().unwrap();
        serde_json::from_str::<Value>(&text).unwrap_or_else(|_| panic!("{url}: not JSON: {text}"))
    })
    .await
    .unwrap()
}

/// A socket of the user to `app` with the subscription `s1` to `notes/notes`, and the sorted ids of its snapshot.
async fn watcher(app: &App) -> (Client, Vec<String>) {
    let (mut client, _) = connect_as(app.port, &app.data, USER, None).await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    let snapshot = client.answer_of("s1").await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    let mut ids: Vec<String> = snapshot["rows"].as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap().to_string()).collect();
    ids.sort();
    (client, ids)
}

/// The sorted test ids of `names`.
fn ids(names: &[&str]) -> Vec<String> {
    let mut ids: Vec<String> = names.iter().map(|name| test_id(name)).collect();
    ids.sort();
    ids
}

/// Reads frames until one names the row `id`, and returns the frames before it.
async fn until_row(client: &mut Client, id: &str) -> Vec<Value> {
    let id = test_id(id);
    let mut earlier = Vec::new();
    loop {
        let frame = tokio::time::timeout(HANG_GUARD, client.next()).await.unwrap_or_else(|_| panic!("no frame names {id}: {earlier:?}"));
        if frame.to_string().contains(&id) {
            return earlier;
        }
        earlier.push(frame);
    }
}

/// Reads frames until a `commit`, and returns the frames with it.
async fn until_commit(client: &mut Client) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = tokio::time::timeout(HANG_GUARD, client.next()).await.unwrap_or_else(|_| panic!("no commit: {frames:?}"));
        let commit = frame["t"] == "commit";
        frames.push(frame);
        if commit {
            return frames;
        }
    }
}

/// The ids of the payloads of the jobs `two-apps-row` in the job table of `data` (read after the stop).
fn jobs_in(data: &Path) -> Vec<String> {
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    conn.prepare("SELECT json_extract(payload, '$.id') FROM _jobs WHERE name = ?1 ORDER BY id")
        .unwrap()
        .query_map(["two-apps-row"], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// I1: a row that one app writes is in its own snapshot and not in the snapshot of the other app.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_row_of_one_app_is_not_in_the_other() {
    let (a, b) = start_two().await;
    let (mut writer, _) = connect_as(a.port, &a.data, USER, None).await;
    assert_eq!(writer.write("w1", note("n1")).await["ok"], true);
    assert_eq!(watcher(&a).await.1, ids(&["n1"]), "A has its row");
    assert_eq!(watcher(&b).await.1, ids(&[]), "the row of A is in B");

    let (mut writer, _) = connect_as(b.port, &b.data, USER, None).await;
    assert_eq!(writer.write("w1", note("n2")).await["ok"], true);
    assert_eq!(watcher(&b).await.1, ids(&["n2"]), "B has its row only");
    assert_eq!(watcher(&a).await.1, ids(&["n1"]), "the row of B is in A");
    a.stop().await;
    b.stop().await;
}

/// I2: a `kv` value that the server code of one app sets is read by its own route; the route of the other app reads
/// `null`, or its own value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kv_is_per_app() {
    let (a, b) = start_two().await;
    assert_eq!(call(a.url("/two-apps/kv"), Some(json!({"value": "of A"}))).await["ok"], true);
    assert_eq!(call(a.url("/two-apps/kv"), None).await["value"], "of A", "A reads its value");
    assert_eq!(call(b.url("/two-apps/kv"), None).await["value"], Value::Null, "B reads the value of A");

    assert_eq!(call(b.url("/two-apps/kv"), Some(json!({"value": "of B"}))).await["ok"], true);
    assert_eq!(call(b.url("/two-apps/kv"), None).await["value"], "of B", "B reads its value");
    assert_eq!(call(a.url("/two-apps/kv"), None).await["value"], "of A", "A reads the value of B");
    a.stop().await;
    b.stop().await;
}

/// One direction of I3: `from` enqueues a job that runs now (`job`) and one that waits (`later`); the row of `job` comes
/// to the socket of `from`. Then the socket of `other` writes `probe` and sees it, with no frame of the row of `job`
/// before it.
async fn a_job_of(from: &App, watch_from: &mut Client, other: &App, watch_other: &mut Client, job: &str, later: &str, probe: &str) {
    let owner = test_id(USER);
    let enqueued = call(from.url("/two-apps/job"), Some(json!({"id": test_id(job), "owner": owner}))).await;
    assert_eq!(enqueued["ok"], true, "{enqueued}");
    let enqueued = call(from.url("/two-apps/job"), Some(json!({"id": test_id(later), "owner": owner, "delay": 3_600_000}))).await;
    assert_eq!(enqueued["ok"], true, "{enqueued}");
    until_row(watch_from, job).await;

    assert_eq!(watch_other.write("probe", note(probe)).await["ok"], true, "{} takes the probe", other.name);
    let earlier = until_row(watch_other, probe).await;
    let job_id = test_id(job);
    assert!(
        !earlier.iter().any(|frame| frame.to_string().contains(&job_id)),
        "the job of {} wrote in {}: {earlier:?}",
        from.name,
        other.name
    );
}

/// I3: a job runs in the pool of its own app: its row is in that app only, and the job table of the other app has no
/// row of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_runs_in_its_own_app() {
    let (a, b) = start_two().await;
    let (mut watch_a, empty_a) = watcher(&a).await;
    let (mut watch_b, empty_b) = watcher(&b).await;
    assert_eq!((empty_a, empty_b), (ids(&[]), ids(&[])));
    a_job_of(&a, &mut watch_a, &b, &mut watch_b, "j1", "j1-later", "p1").await;
    a_job_of(&b, &mut watch_b, &a, &mut watch_a, "j2", "j2-later", "p2").await;
    assert_eq!(watcher(&a).await.1, ids(&["j1", "p2"]), "A has its job row and its probe only");
    assert_eq!(watcher(&b).await.1, ids(&["j2", "p1"]), "B has its job row and its probe only");
    drop((watch_a, watch_b));
    let (data_a, _dirs_a) = a.stop().await;
    let (data_b, _dirs_b) = b.stop().await;
    assert_eq!(jobs_in(&data_a), ids(&["j1-later"]), "the job table of A has its waiting job only");
    assert_eq!(jobs_in(&data_b), ids(&["j2-later"]), "the job table of B has its waiting job only");
}

/// One direction of I4: `writer` writes `id` to `from`; the socket of `from` gets the commit with the row; the socket of
/// the other app gets the `pong` of a later `ping` with no frame before it.
async fn a_commit_of(writer: &mut Client, watch_from: &mut Client, watch_other: &mut Client, id: &str) {
    assert_eq!(writer.write("w", note(id)).await["ok"], true);
    let frames = until_commit(watch_from).await;
    let row = test_id(id);
    assert!(frames.iter().any(|frame| frame.to_string().contains(&row)), "the commit has the row: {frames:?}");
    watch_other.expect_nothing_before_pong().await;
}

/// I4: the sockets of A and B subscribe to the same collection name; a commit of one app reaches only its own sockets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_reaches_only_its_own_sockets() {
    let (a, b) = start_two().await;
    let (mut watch_a, _) = watcher(&a).await;
    let (mut watch_b, _) = watcher(&b).await;
    let (mut writer_a, _) = connect_as(a.port, &a.data, USER, None).await;
    let (mut writer_b, _) = connect_as(b.port, &b.data, USER, None).await;
    a_commit_of(&mut writer_a, &mut watch_a, &mut watch_b, "n1").await;
    a_commit_of(&mut writer_b, &mut watch_b, &mut watch_a, "n2").await;
    drop((watch_a, watch_b, writer_a, writer_b));
    a.stop().await;
    b.stop().await;
}

/// One direction of I6: the counts of `full` go past their bound, and `full` ends with `kept_runtimes_full`; `other`
/// counts nothing, keeps serving, answers a write after `full` ended, and stops in order.
async fn the_bound_of(full: App, other: App) {
    for _ in 0..=ferrobase_js::MAX_KEPT_RUNTIMES {
        full.counts.note_kept_for_tests();
    }
    assert_eq!(full.counts.kept(), ferrobase_js::MAX_KEPT_RUNTIMES + 1);
    let ended = tokio::time::timeout(HANG_GUARD, full.server).await.expect("the full app ended").unwrap();
    let error = ended.expect_err("the full app ends with a failure status");
    assert!(format!("{error:#}").contains("kept_runtimes_full"), "{} ends with kept_runtimes_full: {error:#}", full.name);
    assert_eq!(other.counts.kept(), 0, "the counts of {} reached {}", full.name, other.name);
    let (mut client, _) = connect_as(other.port, &other.data, USER, None).await;
    assert_eq!(client.write("w1", note("n1")).await["ok"], true, "{} answers a write after {} ended", other.name, full.name);
    drop(client);
    other.stop().await;
}

/// I6 (as K3, from the side of the other app, in both directions): the kept bound of one app stops that app only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_bound_stops_one_app() {
    let (a, b) = start_two().await;
    the_bound_of(a, b).await;
    let (a, b) = start_two().await;
    the_bound_of(b, a).await;
}

/// Enqueues two jobs in `app` that run now (`names`), waits for their rows on the socket `watch`, and gives the ids of
/// the jobs.
async fn two_jobs_of(app: &App, watch: &mut Client, names: [&str; 2]) -> Vec<String> {
    let mut jobs = Vec::new();
    for name in names {
        let enqueued = call(app.url("/two-apps/job"), Some(json!({"id": test_id(name), "owner": test_id(USER)}))).await;
        assert_eq!(enqueued["ok"], true, "{enqueued}");
        jobs.push(enqueued["job"].as_str().unwrap_or_else(|| panic!("no job id: {enqueued}")).to_string());
        until_row(watch, name).await;
    }
    jobs
}

/// The field `pool` of the span `ferrobase.job` of the job `job`, split into its start id and its index.
fn pool_of_job(spans: &[&ferrobase_testlog::Span], job: &str) -> (String, String) {
    let span = spans
        .iter()
        .find(|span| span.fields.get("job.id").map(String::as_str) == Some(job))
        .unwrap_or_else(|| panic!("no span of the job {job}: {spans:?}"));
    let pool = span.fields.get("pool").unwrap_or_else(|| panic!("the span of the job {job} has no pool: {span:?}"));
    let (start, index) = pool.split_once('-').unwrap_or_else(|| panic!("the pool {pool} has no two parts"));
    assert_eq!(start.len(), 16, "the start id of {pool} is 16 hex digits");
    (start.to_string(), index.to_string())
}

/// I5 (B3): the pools of A and B have different ids, and the span of each job carries the id of the pool of its own app.
/// The events of both serves go to one capture (each thread of the runtime sends there); the jobs of one app give one pool
/// id, the jobs of the two apps give two, with two start ids and the same index (each pool serves generation 0).
#[test]
fn the_pools_differ() {
    let events = ferrobase_testlog::Capturing::start();
    let dispatch = events.dispatch().clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .on_thread_start(move || {
            // The guard lives as long as the thread: each thread of the runtime keeps this dispatcher.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
        .unwrap();
    let (jobs_a, jobs_b) = runtime.block_on(async {
        let (a, b) = start_two().await;
        let (mut watch_a, _) = watcher(&a).await;
        let (mut watch_b, _) = watcher(&b).await;
        let jobs_a = two_jobs_of(&a, &mut watch_a, ["ja1", "ja2"]).await;
        let jobs_b = two_jobs_of(&b, &mut watch_b, ["jb1", "jb2"]).await;
        drop((watch_a, watch_b));
        a.stop().await;
        b.stop().await;
        (jobs_a, jobs_b)
    });
    let captured = events.captured();
    let spans = captured.spans_named("ferrobase.job");
    let pools_a: Vec<_> = jobs_a.iter().map(|job| pool_of_job(&spans, job)).collect();
    let pools_b: Vec<_> = jobs_b.iter().map(|job| pool_of_job(&spans, job)).collect();
    assert_eq!(pools_a[0], pools_a[1], "the jobs of A ran on one pool");
    assert_eq!(pools_b[0], pools_b[1], "the jobs of B ran on one pool");
    assert_ne!(pools_a[0].0, pools_b[0].0, "the pools of A and B have one start id");
    assert_eq!((pools_a[0].1.as_str(), pools_b[0].1.as_str()), ("0", "0"), "each pool serves generation 0 of its start");
}

/// The status and the JSON body of a `GET` of `url` with the bearer `token`, off the runtime of the test.
async fn bearer_get(url: String, token: String) -> (u16, Value) {
    ferrobase_log::spawn_blocking(move || {
        let response = match ureq::get(&url).set("authorization", &format!("Bearer {token}")).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(_, response)) => response,
            Err(error) => panic!("{url}: {error}"),
        };
        let status = response.status();
        let text = response.into_string().unwrap();
        (status, serde_json::from_str::<Value>(&text).unwrap_or_else(|_| panic!("{url}: not JSON: {text}")))
    })
    .await
    .unwrap()
}

/// One direction of I7: a token that `from` signed for the user is accepted by `from` (at `hello` and at a private
/// route) and refused by `other`, where the same user id has its own row: `invalid_token` and close code 4002 at
/// `hello`, 401 `invalid_token` at the route.
async fn a_token_of(from: &App, other: &App) {
    let token = token_for(&from.data, USER);
    let (own, ready) = Client::hello_with_token(from.port, &token).await;
    assert_eq!(ready["t"], "ready", "{} accepts its own token: {ready}", from.name);
    drop(own);
    let (status, body) = bearer_get(from.url("/notes/count"), token.clone()).await;
    assert_eq!((status, &body["notes"]), (200, &json!(0)), "{} serves its own token at a route: {body}", from.name);

    let (mut refused, answer) = Client::hello_with_token(other.port, &token).await;
    assert_eq!(answer["code"], "invalid_token", "{} accepts the token of {}: {answer}", other.name, from.name);
    assert_eq!(refused.close_code().await, Some(4002));
    let (status, body) = bearer_get(other.url("/notes/count"), token).await;
    assert_eq!(status, 401, "{} serves a route to the token of {}: {body}", other.name, from.name);
    assert_eq!(body["error"]["code"], "invalid_token", "{body}");
}

/// I7: the auth boundary. A token of one app is refused by the other app, in both directions, and accepted by its own
/// app. Each app has its own row of the user, with the same id, so only the key of the app tells the two apart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_of_one_app_is_refused_by_the_other() {
    let (a, b) = start_two().await;
    // Each app has its own row of the user before the check: the refusal is of the token, not of a missing user.
    token_for(&a.data, USER);
    token_for(&b.data, USER);
    a_token_of(&a, &b).await;
    a_token_of(&b, &a).await;
    a.stop().await;
    b.stop().await;
}
