//! The package of a job (plan 4a-1, Task 10; spec 10.2): a job belongs to the package that enqueues it, and the key of a
//! waiting job is (package, name, key). A wait uses the writer queue (`with_writer` runs after the commands before it),
//! never a poll.
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

use ferrobase_data::{Clock, Database, JobKind, NewJob, Options, Origin, PackageName, Schema};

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

/// A clock that moves only when the test moves it; no test of this file runs the job runner, so a wait never ends.
#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    fn sleep_until(&self, _at_ms: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(std::future::pending())
    }
}

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        clock: Arc::new(TestClock(Arc::new(AtomicI64::new(NOW)))),
        durability: ferrobase_data::Durability::Off,
        ..Options::default()
    };
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let db = Database::open(&dir.path().join("data"), schema, options).unwrap();
    Fx { db: Arc::new(db), _dir: dir }
}

fn origin(request_id: &str) -> Origin {
    Origin::new(request_id.into(), None)
}

fn job(package: &str, name: &str, key: Option<&str>) -> NewJob {
    NewJob { package: package.into(), name: name.into(), payload: "{}".into(), key: key.map(str::to_string), delay_ms: 0 }
}

/// The (package, name, state) of each row of `_jobs`, in id order.
fn rows(fx: &Fx) -> Vec<(String, String, String)> {
    fx.db
        .with_writer(|conn| {
            let mut statement = conn.prepare("SELECT package, name, state FROM _jobs ORDER BY package, name, state, id").unwrap();
            statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
        })
        .unwrap()
}

#[test]
fn two_packages_keep_their_waiting_jobs_apart() {
    let fx = open();
    let notes = fx.db.enqueue_job(&origin("a"), job("notes", "digest", Some("k")), None).unwrap();
    let crm = fx.db.enqueue_job(&origin("b"), job("crm", "digest", Some("k")), None).unwrap();
    assert_ne!(notes, crm);
    assert_eq!(rows(&fx).len(), 2);
    let again = fx.db.enqueue_job(&origin("c"), job("notes", "digest", Some("k")), None).unwrap();
    assert_eq!(again, notes);
    assert_eq!(rows(&fx).len(), 2);
}

#[test]
fn a_claim_gives_the_package() {
    let fx = open();
    fx.db.enqueue_job(&origin("a"), job("crm", "digest", None), None).unwrap();
    let claimed = fx.db.claim_job(JobKind::Job, "[]").unwrap().expect("a due job");
    assert_eq!((claimed.package.as_str(), claimed.name.as_str()), ("crm", "digest"));
}

/// A waiting job of another package with the same name and key is no twin: a running `crm` job that retries waits again,
/// and a waiting `crm` job (spec 11.2) is its twin and replaces it.
#[test]
fn a_waiting_job_of_another_package_is_no_twin() {
    let retry = || ferrobase_data::JobEnd::Retry { run_at_ms: 1, error: "again".into() };
    let fx = open();
    let crm = fx.db.enqueue_job(&origin("a"), job("crm", "digest", Some("k")), None).unwrap();
    assert_eq!(fx.db.claim_job(JobKind::Job, "[]").unwrap().expect("due").id, crm);
    fx.db.enqueue_job(&origin("b"), job("notes", "digest", Some("k")), None).unwrap();
    assert_eq!(fx.db.end_job(&crm, retry()).unwrap(), None, "no twin of the same package");
    let states: Vec<(String, String)> = rows(&fx).into_iter().map(|(package, _, state)| (package, state)).collect();
    assert_eq!(states, [("crm".to_string(), "waiting".to_string()), ("notes".to_string(), "waiting".to_string())]);

    let fx = open();
    let crm = fx.db.enqueue_job(&origin("a"), job("crm", "digest", Some("k")), None).unwrap();
    fx.db.claim_job(JobKind::Job, "[]").unwrap().expect("due");
    let twin = fx.db.enqueue_job(&origin("b"), job("crm", "digest", Some("k")), None).unwrap();
    assert_eq!(fx.db.end_job(&crm, retry()).unwrap(), Some(twin));
}

#[test]
fn recover_reads_the_limit_by_package_and_name() {
    let fx = open();
    fx.db.enqueue_job(&origin("a"), job("crm", "digest", None), None).unwrap();
    fx.db.enqueue_job(&origin("b"), job("notes", "digest", None), None).unwrap();
    fx.db.with_writer(|conn| conn.execute("UPDATE _jobs SET state = 'running', attempts = 2", []).unwrap()).unwrap();
    let limit_of = |package: &str, name: &str| match (package, name) {
        ("crm", "digest") => 1,
        ("notes", "digest") => 5,
        _ => 0,
    };
    assert_eq!(fx.db.recover_jobs(JobKind::Job, &limit_of).unwrap().0, 2);
    assert_eq!(
        rows(&fx),
        vec![
            ("crm".to_string(), "digest".to_string(), "failed".to_string()),
            ("notes".to_string(), "digest".to_string(), "waiting".to_string()),
        ]
    );
}
