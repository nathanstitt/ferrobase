//! The jobs table and the enqueue (docs/specs/2026-12-06-js-runtime-3-design.md, sections 10.4, 11.1 and 11.2; plan 2,
//! Task 2): an enqueue in a transaction exists exactly when the transaction commits, a key makes one waiting job, an
//! enqueue counts as a change of its transaction (E10), and an enqueue outside a transaction is its own small write
//! with no sequence number. A scripted `HookSession` runs the hooks; no JS runs. A test of "no row" has its twin that
//! makes the row. A wait uses the writer queue (`with_writer` runs after the commands before it), never a poll.
use crate::scripted;
use crate::support;

use std::collections::BTreeSet;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicI64, Ordering},
};

use ferrobase_data::{
    Authority, Clock, CollectionName, Commit, Database, HookCall, HookReply, HookSession, HookTable, JobEnd, JobKind, MAX_JOB_PAYLOAD,
    NewJob, Op, Operation, Options, Origin, PackageName, Row, Schema, TxHandle, TxReply, TxRequest, TxServer, Value, test_id,
};
use scripted::{Script, Scripted};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

/// A clock for the writer that moves only when the test moves it.
#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    /// No test of this file runs the job runner, so nothing waits on this clock: a wait never ends.
    fn sleep_until(&self, _at_ms: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(std::future::pending())
    }
}

struct Fx {
    db: Arc<Database>,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options {
        on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)),
        clock: Arc::new(TestClock(Arc::new(AtomicI64::new(NOW)))),
        durability: ferrobase_data::Durability::Off,
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), commits, _dir: dir }
}

fn origin(request_id: &str) -> Origin {
    Origin::new(request_id.into(), None)
}

fn job(name: &str, key: Option<&str>, delay_ms: i64) -> NewJob {
    NewJob { package: "app".into(), name: name.into(), payload: "{}".into(), key: key.map(str::to_string), delay_ms }
}

/// The list of the queued jobs: the waiting rows only, in run order, and `more` only when a row is past the limit.
#[test]
fn queued_jobs_are_the_waiting_rows_in_run_order_up_to_the_limit() {
    let fx = open();
    for (name, delay_ms) in [("running", 0), ("third", 3_000), ("first", 1_000), ("second", 2_000)] {
        fx.db.enqueue_job(&origin(name), job(name, None, delay_ms), None).unwrap();
    }
    assert_eq!(fx.db.claim_job(JobKind::Job, "[]").unwrap().expect("a due job").name, "running");
    let listed = |limit| {
        let (jobs, more) = fx.db.queued_jobs(limit).unwrap();
        (jobs.into_iter().map(|job| job.name).collect::<Vec<_>>(), more)
    };
    assert_eq!(listed(2), (vec!["first".to_string(), "second".to_string()], true));
    assert_eq!(listed(3), (vec!["first".to_string(), "second".to_string(), "third".to_string()], false));
}

fn begin(fx: &Fx, request_id: &str) -> TxHandle {
    crate::scripted::full_transaction(&fx.db, origin(request_id), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap()
}

fn enqueued(reply: TxReply) -> String {
    match reply {
        TxReply::Enqueued(id) => id,
        other => panic!("expected Enqueued, got {other:?}"),
    }
}

/// One row of `_jobs`: id, name, state, attempts, run_at, origin.
type JobRow = (String, String, String, i64, i64, Option<String>);

/// The rows of `_jobs`, read on the writer thread, after each command before this one.
fn rows(fx: &Fx) -> Vec<JobRow> {
    fx.db
        .with_writer(|conn| {
            let mut statement =
                conn.prepare("SELECT id, name, state, attempts, run_at, origin FROM _jobs ORDER BY created_at, id").unwrap();
            statement
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
                .unwrap()
                .collect::<Result<Vec<JobRow>, _>>()
                .unwrap()
        })
        .unwrap()
}

#[test]
fn an_enqueue_in_a_transaction_exists_exactly_when_it_commits() {
    let fx = open();
    let tx = begin(&fx, "r1");
    enqueued(tx.request(TxRequest::Enqueue(job("j", None, 500))));
    drop(tx);
    assert!(rows(&fx).is_empty(), "a transaction that was dropped left a job");
    // The twin: the same with a commit.
    let tx = begin(&fx, "r2");
    let id = enqueued(tx.request(TxRequest::Enqueue(job("j", None, 500))));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(rows(&fx), vec![(id, "j".to_string(), "waiting".to_string(), 0, NOW + 500, Some("r2".to_string()))]);
}

#[test]
fn a_second_enqueue_with_one_key_returns_the_first_id_while_the_first_waits() {
    let fx = open();
    let first = fx.db.enqueue_job(&origin("a"), job("j", Some("k"), 0), None).unwrap();
    let second = fx.db.enqueue_job(&origin("b"), job("j", Some("k"), 0), None).unwrap();
    assert_eq!(second, first);
    assert_eq!(rows(&fx).len(), 1);
    // Another name with the same key is another job.
    let other = fx.db.enqueue_job(&origin("c"), job("other", Some("k"), 0), None).unwrap();
    assert_ne!(other, first);
    assert_eq!(rows(&fx).len(), 2);
}

#[test]
fn a_second_enqueue_with_one_key_makes_a_second_row_when_the_first_runs() {
    let fx = open();
    let first = fx.db.enqueue_job(&origin("a"), job("j", Some("k"), 0), None).unwrap();
    let running = first.clone();
    fx.db.with_writer(move |conn| conn.execute("UPDATE _jobs SET state = 'running' WHERE id = ?1", [running]).unwrap()).unwrap();
    let second = fx.db.enqueue_job(&origin("b"), job("j", Some("k"), 0), None).unwrap();
    assert_ne!(second, first);
    let state = |id: &str| rows(&fx).into_iter().find(|row| row.0 == id).map(|row| row.2);
    assert_eq!((state(&first), state(&second)), (Some("running".to_string()), Some("waiting".to_string())));
}

#[test]
fn two_jobs_with_no_key_are_two_rows() {
    let fx = open();
    let first = fx.db.enqueue_job(&origin("a"), job("j", None, 0), None).unwrap();
    let second = fx.db.enqueue_job(&origin("a"), job("j", None, 0), None).unwrap();
    assert_ne!(first, second);
    assert_eq!(rows(&fx).len(), 2);
}

#[test]
fn a_payload_of_256_kib_passes_and_one_byte_more_is_refused() {
    let fx = open();
    let payload = |bytes: usize| format!("\"{}\"", "x".repeat(bytes - 2));
    let fits = NewJob { payload: payload(MAX_JOB_PAYLOAD), ..job("j", None, 0) };
    assert!(fx.db.enqueue_job(&origin("a"), fits, None).is_ok());
    let over = NewJob { payload: payload(MAX_JOB_PAYLOAD + 1), ..job("j", None, 0) };
    let refused = fx.db.enqueue_job(&origin("a"), over.clone(), None).unwrap_err();
    assert_eq!(refused.code, "invalid_row");
    // The same refusal inside a transaction.
    let tx = begin(&fx, "t");
    match tx.request(TxRequest::Enqueue(over)) {
        TxReply::Failed(error) => assert_eq!(error.code, "invalid_row"),
        other => panic!("expected the refusal, got {other:?}"),
    }
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(rows(&fx).len(), 1);
}

/// Mutation: the commit decision asks only `has_net_change` → the transaction rolls back, and `_jobs` has 0 rows.
#[test]
fn a_transaction_that_only_enqueues_commits_its_job() {
    let fx = open();
    let before = fx.db.seq().unwrap();
    let mut wake = fx.db.job_wake();
    let start = *wake.borrow_and_update();
    let tx = begin(&fx, "only");
    enqueued(tx.request(TxRequest::Enqueue(job("j", None, 0))));
    assert_eq!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(before + 1));
    assert_eq!(rows(&fx).len(), 1);
    let commits = fx.commits.lock().unwrap().clone();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].seq, before + 1);
    assert!(commits[0].changes.is_empty(), "{:?}", commits[0].changes);
    assert!(wake.has_changed().unwrap(), "the commit of a job wakes the runner");
    assert_eq!(*wake.borrow_and_update(), start + 1);
}

/// A session whose `before` hook of a create of a note enqueues one job, and the count of its calls.
fn enqueue_on_create() -> (Box<dyn HookSession>, scripted::Seen) {
    let table = HookTable { before: [((notes(), Operation::Create), vec![0])].into(), ..HookTable::default() };
    let enqueue: Script = Arc::new(|call: &HookCall, tx: &mut dyn TxServer, session: &mut dyn HookSession, _| {
        match tx.serve(TxRequest::Enqueue(job("j", None, 0)), session) {
            TxReply::Enqueued(_) => Ok(match scripted::record_of(call) {
                Some(record) => HookReply::Record(record),
                None => HookReply::Done,
            }),
            other => panic!("expected Enqueued, got {other:?}"),
        }
    });
    Scripted::boxed(table, vec![enqueue])
}

/// A batch whose ops cancel out (an insert and its delete) and whose `before` hook only enqueues: the enqueue is the
/// change, so the batch commits with a new number, the job stays and the commit wakes the job runner (g88, Task 3:
/// with no commit listener, the wake is the only way the runner learns of the job). Mutation: `write_batch` does not
/// count the job of its hook → the batch rolls back, and no row.
#[test]
fn a_batch_whose_hook_only_enqueues_and_whose_ops_cancel_out_commits_its_job() {
    let fx = open();
    let before = fx.db.seq().unwrap();
    let mut wake = fx.db.job_wake();
    let start = *wake.borrow_and_update();
    let (session, seen) = enqueue_on_create();
    let row: Row = [("id".to_string(), Value::Text(test_id("n1"))), ("title".to_string(), Value::Text("t".into()))].into();
    let ops = vec![Op::Insert { collection: notes(), row }, Op::Delete { collection: notes(), id: test_id("n1").into() }];
    let written = fx.db.write_keyed_with(&Authority::Full, origin("batch"), None, ops, Some(session)).unwrap();
    assert_eq!(seen.count(), 1);
    assert_eq!(written.seq, before + 1);
    assert_eq!(rows(&fx).len(), 1);
    assert_eq!(*wake.borrow_and_update(), start + 1, "the commit of the batch wakes the job runner");
}

/// The twin of the batch test on the path of a server transaction (`tx.rs`): a write in the transaction whose `before`
/// hook enqueues a job, then the commit, wakes the job runner one time; the write alone does not (the job does not exist
/// before the commit). Mutation: the transaction's commit does not read the jobs that its hooks added → no wake.
#[test]
fn a_transaction_whose_hook_enqueues_wakes_the_job_runner_at_its_commit() {
    let fx = open();
    let mut wake = fx.db.job_wake();
    let start = *wake.borrow_and_update();
    let (session, seen) = enqueue_on_create();
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx"), session).unwrap();
    let row: Row = [("id".to_string(), Value::Text(test_id("n1"))), ("title".to_string(), Value::Text("t".into()))].into();
    let written =
        tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![Op::Insert { collection: notes(), row }], records: true });
    assert!(matches!(written, TxReply::Written(_)), "{written:?}");
    assert_eq!(seen.count(), 1);
    assert!(!wake.has_changed().unwrap(), "the write in the transaction woke the runner before its commit");
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(rows(&fx).len(), 1);
    assert_eq!(*wake.borrow_and_update(), start + 1, "the commit of the transaction wakes the job runner");
}

#[test]
fn an_enqueue_outside_a_transaction_does_not_raise_seq() {
    let fx = open();
    let before = fx.db.seq().unwrap();
    let mut wake = fx.db.job_wake();
    let start = *wake.borrow_and_update();
    let id = fx.db.enqueue_job(&origin("outside"), job("j", None, 0), None).unwrap();
    assert_eq!(rows(&fx).into_iter().map(|row| row.0).collect::<Vec<_>>(), [id]);
    assert_eq!(fx.db.seq().unwrap(), before);
    assert!(fx.commits.lock().unwrap().is_empty(), "an enqueue outside a transaction published a commit");
    assert_eq!(*wake.borrow_and_update(), start + 1, "the enqueue wakes the runner");
}

#[test]
fn a_rolled_back_transaction_with_an_enqueue_leaves_no_row() {
    let fx = open();
    let before = fx.db.seq().unwrap();
    let tx = begin(&fx, "back");
    enqueued(tx.request(TxRequest::Enqueue(job("j", None, 0))));
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    assert!(rows(&fx).is_empty());
    assert_eq!(fx.db.seq().unwrap(), before);
    assert!(fx.commits.lock().unwrap().is_empty());
}

#[test]
fn a_commit_that_added_a_job_wakes_the_runner_and_a_rollback_does_not() {
    let fx = open();
    let mut wake = fx.db.job_wake();
    let start = *wake.borrow_and_update();
    let tx = begin(&fx, "one");
    enqueued(tx.request(TxRequest::Enqueue(job("j", None, 0))));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert!(wake.has_changed().unwrap());
    assert_eq!(*wake.borrow_and_update(), start + 1);
    let tx = begin(&fx, "two");
    enqueued(tx.request(TxRequest::Enqueue(job("j", None, 0))));
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    assert!(!wake.has_changed().unwrap(), "a rollback woke the runner");
    // The event that ends the wait: a later commit with a job. The value went up by exactly 1.
    let tx = begin(&fx, "three");
    enqueued(tx.request(TxRequest::Enqueue(job("j", None, 0))));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert!(wake.has_changed().unwrap());
    assert_eq!(*wake.borrow_and_update(), start + 2);
}

/// The runner finds a new row only after a wake, so a closure of `with_writer` that writes `_jobs` with raw SQL wakes it;
/// a closure that only reads `_jobs` does not. Mutation: no wake after the closure → a runner that waits sleeps past the
/// due row that the closure added.
#[test]
fn a_closure_that_writes_a_job_row_wakes_the_runner_and_a_read_does_not() {
    let fx = open();
    let mut wake = fx.db.job_wake();
    let start = *wake.borrow_and_update();
    assert!(rows(&fx).is_empty());
    assert!(!wake.has_changed().unwrap(), "a closure that only read `_jobs` woke the runner");
    fx.db
        .with_writer(|conn| {
            conn.execute(
                "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
                 VALUES (?1, 'job', 'app', 'raw', '{}', NULL, 'waiting', 0, 0, NULL, 0, 0)",
                [test_id("raw")],
            )
        })
        .unwrap()
        .unwrap();
    assert!(wake.has_changed().unwrap(), "a closure that added a due job did not wake the runner");
    assert_eq!(*wake.borrow_and_update(), start + 1);
}

/// The claim skips each full name `package NUL name`: with `app/x` full, the younger `app/y` runs.
#[test]
fn the_claim_skips_a_full_name() {
    let fx = open();
    let x = fx.db.enqueue_job(&origin("a"), job("x", None, 0), None).unwrap();
    // Due later than `x` by its id and its time: the claim takes `x` first when nothing is full.
    let y = fx.db.enqueue_job(&origin("b"), job("y", None, 0), None).unwrap();
    let older = x.clone();
    fx.db.with_writer(move |conn| conn.execute("UPDATE _jobs SET run_at = run_at - 1 WHERE id = ?1", [older]).unwrap()).unwrap();
    let full = r#"["app\u0000x"]"#;
    assert_eq!(fx.db.claim_job(JobKind::Job, full).unwrap().expect("a free due job").id, y);
    assert_eq!(fx.db.claim_job(JobKind::Job, full).unwrap(), None, "the other due job has a full name");
    assert_eq!(fx.db.claim_job(JobKind::Job, "[]").unwrap().expect("no name is full").id, x);
}

/// An after row is no job of the test server: the list of the queued jobs and the due time without the full names do
/// not read it.
#[test]
fn an_after_row_is_not_a_queued_job() {
    let fx = open();
    insert_after(&fx, "after-1", "waiting", 0, 7, 0);
    assert_eq!(fx.db.queued_jobs(10).unwrap(), (Vec::new(), false));
    assert_eq!(fx.db.next_job_at_free("[]").unwrap(), None);
    let id = fx.db.enqueue_job(&origin("a"), job("j", None, 5_000), None).unwrap();
    let (jobs, more) = fx.db.queued_jobs(10).unwrap();
    assert_eq!((jobs.into_iter().map(|job| job.id).collect::<Vec<_>>(), more), (vec![id], false));
    assert_eq!(fx.db.next_job_at_free("[]").unwrap(), Some(NOW + 5_000));
}

/// Inserts an `after` row `id` with raw SQL (the commit writes these rows in a later task): key NULL, the state, the
/// attempts, `run_at` and `updated_at` as given.
fn insert_after(fx: &Fx, id: &str, state: &str, attempts: i64, run_at: i64, updated_at: i64) {
    let (id, state) = (id.to_string(), state.to_string());
    fx.db
        .with_writer(move |conn| {
            conn.execute(
                "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
                 VALUES (?1, 'after', 'app', 'notes:create:0', '{}', NULL, ?2, ?3, ?4, NULL, 0, ?5)",
                rusqlite::params![id, state, attempts, run_at, updated_at],
            )
        })
        .unwrap()
        .unwrap();
}

/// The (id, kind, state) of each row of `_jobs`, as a set.
fn kinds(fx: &Fx) -> BTreeSet<(String, String, String)> {
    fx.db
        .with_writer(|conn| {
            let mut statement = conn.prepare("SELECT id, kind, state FROM _jobs").unwrap();
            statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap()
        })
        .unwrap()
}

fn triple(id: &str, kind: &str, state: &str) -> (String, String, String) {
    (id.to_string(), kind.to_string(), state.to_string())
}

/// A claim of the job runner never takes an `after` row, and the claim of the after runner takes it. Mutation: a claim
/// with no kind in its `WHERE` → the job claim takes the after row.
#[test]
fn a_job_claim_never_takes_an_after_row() {
    let fx = open();
    insert_after(&fx, "after-1", "waiting", 0, 0, 0);
    assert_eq!(fx.db.claim_job(JobKind::Job, "[]").unwrap(), None, "the job claim took an after row");
    let claimed = fx.db.claim_job(JobKind::After, "[]").unwrap().expect("a due after row");
    assert_eq!((claimed.id.as_str(), claimed.kind, claimed.attempts), ("after-1", JobKind::After, 1));
    assert_eq!(kinds(&fx), [triple("after-1", "after", "running")].into());
}

/// The twin: the after claim never takes a job row, and the job claim takes it.
#[test]
fn an_after_claim_never_takes_a_job_row() {
    let fx = open();
    let id = fx.db.enqueue_job(&origin("a"), job("j", None, 0), None).unwrap();
    assert_eq!(fx.db.claim_job(JobKind::After, "[]").unwrap(), None, "the after claim took a job row");
    let claimed = fx.db.claim_job(JobKind::Job, "[]").unwrap().expect("a due job");
    assert_eq!((claimed.id, claimed.kind), (id.clone(), JobKind::Job));
    assert_eq!(kinds(&fx), [triple(&id, "job", "running")].into());
}

/// A waiting job with a key does not take the place of an after row of the same package and name: the after row has no
/// key. The key still dedupes the job.
#[test]
fn a_key_of_a_job_does_not_dedupe_an_after_row() {
    let fx = open();
    let first = fx.db.enqueue_job(&origin("a"), job("notes:create:0", Some("k"), 0), None).unwrap();
    insert_after(&fx, "after-1", "waiting", 0, 0, 0);
    assert_eq!(fx.db.enqueue_job(&origin("b"), job("notes:create:0", Some("k"), 0), None).unwrap(), first);
    assert_eq!(kinds(&fx), [triple(&first, "job", "waiting"), triple("after-1", "after", "waiting")].into());
}

/// The recovery of the after runner sets a cut `after` row back to `waiting`, and one at its limit to `failed`; it does
/// not touch a cut job row.
#[test]
fn recover_sets_a_cut_after_row_back_to_waiting_and_at_the_limit_to_failed() {
    let fx = open();
    insert_after(&fx, "after-cut", "running", 1, 0, 0);
    insert_after(&fx, "after-last", "running", 5, 0, 0);
    let job_id = fx.db.enqueue_job(&origin("a"), job("j", None, 0), None).unwrap();
    fx.db.claim_job(JobKind::Job, "[]").unwrap().expect("a due job");
    assert_eq!(fx.db.recover_jobs(JobKind::After, &|_, _| 5).unwrap(), (2, vec!["after-last".to_string()]));
    assert_eq!(
        kinds(&fx),
        [triple("after-cut", "after", "waiting"), triple("after-last", "after", "failed"), triple(&job_id, "job", "running")].into()
    );
}

/// The twin: the recovery of the job runner does not touch a cut `after` row (the after runner can still run it).
#[test]
fn recover_of_jobs_leaves_a_running_after_row() {
    let fx = open();
    insert_after(&fx, "after-cut", "running", 1, 0, 0);
    let job_id = fx.db.enqueue_job(&origin("a"), job("j", None, 0), None).unwrap();
    fx.db.claim_job(JobKind::Job, "[]").unwrap().expect("a due job");
    assert_eq!(fx.db.recover_jobs(JobKind::Job, &|_, _| 5).unwrap(), (1, Vec::new()));
    assert_eq!(kinds(&fx), [triple("after-cut", "after", "running"), triple(&job_id, "job", "waiting")].into());
}

/// The next due time of one kind ignores the rows of the other kind, so that a due row of the other kind never wakes a
/// runner in a loop.
#[test]
fn the_next_due_time_of_jobs_ignores_a_due_after_row() {
    let fx = open();
    insert_after(&fx, "after-1", "waiting", 0, 7, 0);
    assert_eq!(fx.db.next_job_at(JobKind::Job).unwrap(), None);
    assert_eq!(fx.db.next_job_at(JobKind::After).unwrap(), Some(7));
    fx.db.enqueue_job(&origin("a"), job("j", None, 5_000), None).unwrap();
    assert_eq!(fx.db.next_job_at(JobKind::Job).unwrap(), Some(NOW + 5_000));
    assert_eq!(fx.db.next_job_at(JobKind::After).unwrap(), Some(7));
}

/// The table refuses a row of an unknown kind, a row with no kind, and an after row with a key (an after row never takes
/// part in the dedupe of a job key). Each is refused with a constraint error. The twin: a job row with a key passes.
#[test]
fn the_table_refuses_an_unknown_kind_no_kind_and_an_after_row_with_a_key() {
    let fx = open();
    let insert = |sql: &'static str| {
        fx.db.with_writer(move |conn| conn.execute(sql, [])).unwrap().map(|_| ()).map_err(|error| error.sqlite_error_code())
    };
    let constraint = Err(Some(rusqlite::ErrorCode::ConstraintViolation));
    assert_eq!(
        insert(
            "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, created_at, updated_at) \
             VALUES ('other', 'other', 'app', 'n', '{}', NULL, 'waiting', 0, 0, 0, 0)"
        ),
        constraint,
        "an unknown kind"
    );
    assert_eq!(
        insert(
            "INSERT INTO _jobs (id, package, name, payload, key, state, attempts, run_at, created_at, updated_at) \
             VALUES ('none', 'app', 'n', '{}', NULL, 'waiting', 0, 0, 0, 0)"
        ),
        constraint,
        "no kind"
    );
    assert_eq!(
        insert(
            "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, created_at, updated_at) \
             VALUES ('keyed-after', 'after', 'app', 'n', '{}', 'k', 'waiting', 0, 0, 0, 0)"
        ),
        constraint,
        "an after row with a key"
    );
    assert_eq!(
        insert(
            "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, created_at, updated_at) \
             VALUES ('keyed-job', 'job', 'app', 'n', '{}', 'k', 'waiting', 0, 0, 0, 0)"
        ),
        Ok(()),
        "a job row with a key"
    );
    assert_eq!(kinds(&fx), [triple("keyed-job", "job", "waiting")].into());
}

/// The trim deletes a `failed` after row older than the retention, and keeps a newer one.
#[test]
fn the_trim_deletes_failed_after_rows_after_the_retention() {
    let fx = open();
    insert_after(&fx, "after-old", "failed", 5, 0, 0);
    insert_after(&fx, "after-new", "failed", 5, 0, NOW);
    fx.db.trim_now().unwrap();
    assert_eq!(kinds(&fx), [triple("after-new", "after", "failed")].into());
}

const REDACTED: &str = "{\"redacted\":true}";
const PRIVATE: &str = "{\"email\":\"a@example.com\"}";

/// Inserts a row `id` of `kind` in `state` with the payload [`PRIVATE`] and, for an `after` row, one row of its values.
fn insert_private(fx: &Fx, id: &str, kind: &str, state: &str) {
    let (id, kind, state) = (id.to_string(), kind.to_string(), state.to_string());
    fx.db
        .with_writer(move |conn| {
            conn.execute(
                "INSERT INTO _jobs (id, kind, package, name, payload, state, attempts, run_at, error, created_at, updated_at) \
                 VALUES (?1, ?2, 'app', 'notes:delete:0', ?3, ?4, 1, 0, 'broken', 0, ?5)",
                rusqlite::params![id, kind, PRIVATE, state, NOW],
            )?;
            if kind == "after" {
                conn.execute(
                    "INSERT INTO _jobs_after_values (job, part, piece, text) VALUES (?1, 'record', 0, ?2)",
                    [id.as_str(), PRIVATE],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap()
        .unwrap();
}

/// The payload, the count of the value rows, and the error of the row `id`.
fn kept(db: &Database, id: &str) -> (String, i64, Option<String>) {
    let id = id.to_string();
    db.read_for_tests(move |conn| {
        conn.query_row(
            "SELECT payload, (SELECT count(*) FROM _jobs_after_values WHERE job = _jobs.id), error FROM _jobs WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
    })
    .unwrap()
}

fn row_of(payload: &str, values: i64, error: &str) -> (String, i64, Option<String>) {
    (payload.to_string(), values, Some(error.to_string()))
}

/// G144: an end `Failed` redacts an `after` row in its transaction. The twins: a retry keeps the context of an `after`
/// row, and a failed job keeps its payload.
#[test]
fn an_end_failed_redacts_an_after_row_only() {
    let fx = open();
    insert_private(&fx, "after-end", "after", "running");
    insert_private(&fx, "after-retry", "after", "running");
    insert_private(&fx, "job-end", "job", "running");
    fx.db.end_job("after-end", JobEnd::Failed { error: "boom".to_string() }).unwrap();
    fx.db.end_job("after-retry", JobEnd::Retry { run_at_ms: NOW, error: "again".to_string() }).unwrap();
    fx.db.end_job("job-end", JobEnd::Failed { error: "boom".to_string() }).unwrap();
    assert_eq!(kept(&fx.db, "after-end"), row_of(REDACTED, 0, "boom"));
    assert_eq!(kept(&fx.db, "after-retry"), row_of(PRIVATE, 1, "again"));
    assert_eq!(kept(&fx.db, "job-end"), row_of(PRIVATE, 0, "boom"));
}

/// A stale end, of a row that does not run, changes and redacts nothing. The keyed row has a waiting twin, which is the
/// other path of a retry. The twin of the test is `an_end_failed_redacts_an_after_row_only`, on rows that run.
#[test]
fn an_end_of_a_row_that_does_not_run_changes_nothing() {
    let fx = open();
    insert_private(&fx, "after-waiting", "after", "waiting");
    insert_private(&fx, "job-failed", "job", "failed");
    let keyed = fx.db.enqueue_job(&origin("a"), job("j", Some("k"), 0), None).unwrap();
    fx.db.claim_job(JobKind::Job, "[]").unwrap().expect("a due job");
    fx.db.enqueue_job(&origin("b"), job("j", Some("k"), 0), None).unwrap();
    fx.db.end_job(&keyed, JobEnd::Failed { error: "boom".to_string() }).unwrap();
    let before = kinds(&fx);
    for id in ["after-waiting", "job-failed", keyed.as_str()] {
        let ends = [
            JobEnd::Failed { error: "stale".to_string() },
            JobEnd::Retry { run_at_ms: NOW, error: "stale".to_string() },
            JobEnd::Again { run_at_ms: NOW, error: "stale".to_string() },
        ];
        for end in ends {
            assert_eq!(fx.db.end_job(id, end).unwrap(), None, "{id}");
        }
    }
    assert_eq!(kinds(&fx), before);
    assert_eq!(kept(&fx.db, "after-waiting"), row_of(PRIVATE, 1, "broken"));
    assert_eq!(kept(&fx.db, "job-failed"), row_of(PRIVATE, 0, "broken"));
    assert_eq!(kept(&fx.db, &keyed), row_of("{}", 0, "boom"));
}

/// G144: the recovery redacts a cut `after` row that it fails at its limit, and keeps one that waits again.
#[test]
fn the_recovery_redacts_an_after_row_at_its_limit() {
    let fx = open();
    insert_private(&fx, "after-last", "after", "running");
    fx.db.recover_jobs(JobKind::After, &|_, _| 1).unwrap();
    let (payload, values, _) = kept(&fx.db, "after-last");
    assert_eq!((payload.as_str(), values), (REDACTED, 0));
    insert_private(&fx, "after-cut", "after", "running");
    fx.db.recover_jobs(JobKind::After, &|_, _| 5).unwrap();
    assert_eq!(kept(&fx.db, "after-cut"), row_of(PRIVATE, 1, "broken"));
}

/// G144: a start redacts the `failed` `after` rows of an older run, and no other row.
#[test]
fn a_start_redacts_an_older_failed_after_row() {
    let fx = open();
    insert_private(&fx, "after-old", "after", "failed");
    insert_private(&fx, "after-waiting", "after", "waiting");
    insert_private(&fx, "job-old", "job", "failed");
    let Fx { db, _dir: dir, commits: _ } = fx;
    db.shutdown().unwrap();
    drop(db);
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    assert_eq!(kept(&db, "after-old"), row_of(REDACTED, 0, "broken"));
    assert_eq!(kept(&db, "after-waiting"), row_of(PRIVATE, 1, "broken"));
    assert_eq!(kept(&db, "job-old"), row_of(PRIVATE, 0, "broken"));
}
