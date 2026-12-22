//! The dry run of a client write (`Database::write_dry_run`, plan remote-cli-1, Task 3): the batch runs its rules and
//! its `before` and `beforeCommit` hooks as a real write does, then rolls back. It leaves no row, no job and no commit,
//! it gives the refusal of a hook as the real write does, its records are read as the user reads them, and the writer
//! logs no error for its end. Each test has a real write of the same ops as its twin.
use crate::scripted;
use crate::support;

use std::{os::unix::fs::PermissionsExt, path::Path, sync::Arc};

use ferrobase_data::{
    Authority, CollectionName, Database, HookError, HookInput, HookReply, HookSession, HookTable, NewJob, Op, Operation, Options, Origin,
    PackageName, Row, RowId, Schema, TxReply, TxRequest, User, Value, WriteError, test_id,
};
use scripted::{Script, Scripted};

/// `notes`: each user reads each note, but only an admin reads `secret`. `drops`: each user can create a drop, and
/// only an admin reads one. `audits`: the rows that a `beforeCommit` hook writes.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "stamp": { "type": "text", "required": false },
                "secret": { "type": "text", "required": false, "read": { "_user": { "role": { "_eq": "admin" } } } }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "drops": {
            "fields": {
                "label": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": { "_user": { "role": { "_eq": "admin" } } }, "create": {}, "update": {}, "delete": {} }
        },
        "audits": {
            "fields": {
                "note": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The title that the refusing `beforeCommit` hook refuses, and its reason.
const REFUSED_TITLE: &str = "refuse";
const REFUSAL_REASON: &str = "title_refused";

/// The message of the debug event of the writer thread for a write decided under another generation: the positive
/// control of the log capture of D4.
const OLD_GENERATION_EVENT: &str = "a write decided under an older generation is refused as busy";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn id(short: &str) -> RowId {
    test_id(short).into()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

fn note(short: &str, title: &str) -> Op {
    Op::Insert { collection: name("notes"), row: row(&[("id", text(&test_id(short))), ("title", text(title))]) }
}

fn retitle(short: &str, title: &str) -> Op {
    Op::Update { collection: name("notes"), id: id(short), set: row(&[("title", text(title))]) }
}

fn drop_row(short: &str) -> Op {
    Op::Insert { collection: name("drops"), row: row(&[("id", text(&test_id(short))), ("label", text("a drop"))]) }
}

fn origin(request_id: &str) -> Origin {
    Origin { request_id: request_id.into(), caller: Some(alice()), depth: 0, chain: Vec::new(), mark: None }
}

/// A temporary directory with mode 0700.
fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// Opens the database with the notes `n0` ("zero") and `n9` ("nine"), as commit 1.
fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db.write_as(&Authority::Full, vec![note("n0", "zero"), note("n9", "nine")]).unwrap();
    db
}

/// The `before` hook of the creates of notes: it sets `stamp` and `secret`.
fn stamps() -> Script {
    Arc::new(|call, _, _, _| {
        let mut record = scripted::record_of(call).expect("the record of a create");
        record.insert("stamp".into(), text("stamped"));
        record.insert("secret".into(), text("hidden"));
        Ok(HookReply::Record(record))
    })
}

/// A `beforeCommit` hook of notes: it enqueues a job and writes an audit row with full authority.
fn enqueues_and_audits() -> Script {
    Arc::new(|_, tx, session, _| {
        let job = NewJob { package: "demo".into(), name: "follow".into(), payload: "{}".into(), key: None, delay_ms: 0 };
        let reply = tx.serve(TxRequest::Enqueue(job), session);
        assert!(matches!(reply, TxReply::Enqueued(_)), "the enqueue of the hook: {reply:?}");
        let audit = Op::Insert { collection: name("audits"), row: row(&[("id", text(&test_id("a1"))), ("note", text("written"))]) };
        let reply = tx.serve(TxRequest::Write { authority: Authority::Full, ops: vec![audit] }, session);
        assert!(matches!(reply, TxReply::Written(_)), "the audit write of the hook: {reply:?}");
        Ok(HookReply::Done)
    })
}

/// A `beforeCommit` hook of notes: it refuses a change whose title is [`REFUSED_TITLE`].
fn refuses_a_title() -> Script {
    Arc::new(|call, _, _, _| {
        let HookInput::BeforeCommit { changes } = &call.input else { panic!("expected a beforeCommit call: {:?}", call.input) };
        let refused =
            changes.iter().any(|change| change.record.as_ref().and_then(|record| record.get("title")) == Some(&text(REFUSED_TITLE)));
        if refused {
            return Err(HookError::Rejected {
                reason: REFUSAL_REASON.into(),
                message: "this title is refused".into(),
                field: Some("title".into()),
            });
        }
        Ok(HookReply::Done)
    })
}

/// A new session with the three hooks: one for each write, as the server code gives one for each batch.
fn session() -> Box<dyn HookSession> {
    let mut table = HookTable::default();
    table.before.insert((name("notes"), Operation::Create), vec![0]);
    table.before_commit = vec![(1, name("notes")), (2, name("notes"))];
    Scripted::boxed(table, vec![stamps(), enqueues_and_audits(), refuses_a_title()]).0
}

fn dry_run(db: &Database, request_id: &str, ops: Vec<Op>) -> Result<Vec<Option<Row>>, WriteError> {
    db.write_dry_run(&alice(), origin(request_id), ops, Some(session()), None, None)
}

/// The real write of the same ops by the same user with a session of the same hooks.
fn real_write(db: &Database, request_id: &str, ops: Vec<Op>) -> Result<u64, WriteError> {
    db.write_keyed_with(&Authority::User(alice()), origin(request_id), None, ops, Some(session())).map(|written| written.seq)
}

fn stored(db: &Database, collection: &str, short: &str) -> Option<Row> {
    db.get_record(&Authority::Full, &name(collection), &id(short)).unwrap()
}

fn jobs(db: &Database) -> i64 {
    db.with_writer(|conn| conn.query_row("SELECT count(*) FROM _jobs", [], |r| r.get::<_, i64>(0))).unwrap().unwrap()
}

fn field<'a>(record: &'a Row, name: &str) -> Option<&'a Value> {
    record.get(name)
}

/// D1: the answer has the record of each insert and update in op order, with the field that the `before` hook set;
/// after it the number is the same, neither the note nor the audit row of the hook exists, the update and the delete
/// did not happen, and `_jobs` has no new row. The real write of the same ops makes all of them.
#[test]
fn a_dry_run_leaves_nothing() {
    let dir = private_tempdir();
    let db = open(dir.path());
    let ops = || vec![note("n1", "one"), retitle("n0", "zero again"), Op::Delete { collection: name("notes"), id: id("n9") }];
    let seq = db.seq().unwrap();
    let jobs_before = jobs(&db);

    let answer = dry_run(&db, "d1-dry", ops()).expect("the dry run");

    assert_eq!(answer.len(), 2, "one item for each insert and update: {answer:?}");
    let created = answer[0].as_ref().expect("the record of the insert");
    assert_eq!(field(created, "title"), Some(&text("one")));
    assert_eq!(field(created, "stamp"), Some(&text("stamped")), "the field that the before hook set");
    let updated = answer[1].as_ref().expect("the record of the update");
    assert_eq!(field(updated, "title"), Some(&text("zero again")));
    assert_eq!(db.seq().unwrap(), seq, "no commit");
    assert_eq!(stored(&db, "notes", "n1"), None, "no note");
    assert_eq!(stored(&db, "audits", "a1"), None, "no row of the beforeCommit hook");
    assert_eq!(stored(&db, "notes", "n0").and_then(|record| record.get("title").cloned()), Some(text("zero")), "no update");
    assert!(stored(&db, "notes", "n9").is_some(), "no delete");
    assert_eq!(jobs(&db), jobs_before, "no job");

    // The twin: the real write of the same ops makes the commit, the rows and the job.
    let committed = real_write(&db, "d1-real", ops()).expect("the real write");
    assert_eq!(committed, seq + 1);
    assert!(stored(&db, "notes", "n1").is_some());
    assert!(stored(&db, "audits", "a1").is_some());
    assert_eq!(stored(&db, "notes", "n9"), None);
    assert_eq!(jobs(&db), jobs_before + 1);
}

/// D2: a refusing `beforeCommit` hook gives the dry run the same code and reason as the real write, and neither
/// leaves a row.
#[test]
fn a_refusing_before_commit_hook_gives_its_error() {
    let dir = private_tempdir();
    let db = open(dir.path());
    let seq = db.seq().unwrap();

    let dry = dry_run(&db, "d2-dry", vec![note("n2", REFUSED_TITLE)]).expect_err("the dry run is refused");
    let real = real_write(&db, "d2-real", vec![note("n2", REFUSED_TITLE)]).expect_err("the real write is refused");

    assert_eq!(dry.code(), "rejected", "{dry:?}");
    assert_eq!(dry.reason(), Some(REFUSAL_REASON), "{dry:?}");
    assert_eq!((dry.code(), dry.reason()), (real.code(), real.reason()));
    assert_eq!(db.seq().unwrap(), seq);
    assert_eq!(stored(&db, "notes", "n2"), None);

    // The twin: another title passes the same hook.
    let answer = dry_run(&db, "d2-pass", vec![note("n2", "fine")]).expect("the dry run of another title");
    assert_eq!(answer.len(), 1);
}

/// D3: the field that the user cannot read is not in the record, also when the hook wrote it; a row that the user
/// can create and not read is `None`. The real write stores both.
#[test]
fn a_hidden_field_is_not_in_the_answer() {
    let dir = private_tempdir();
    let db = open(dir.path());
    let ops = || vec![note("n3", "three"), drop_row("d1")];

    let answer = dry_run(&db, "d3-dry", ops()).expect("the dry run");

    assert_eq!(answer.len(), 2, "{answer:?}");
    let created = answer[0].as_ref().expect("the note");
    assert_eq!(field(created, "stamp"), Some(&text("stamped")), "the hook ran");
    assert_eq!(field(created, "secret"), None, "the hidden field: {created:?}");
    assert_eq!(answer[1], None, "the drop that the user cannot read");

    // The twin: the real write stores the hidden field and the drop.
    real_write(&db, "d3-real", ops()).expect("the real write");
    assert_eq!(stored(&db, "notes", "n3").and_then(|record| record.get("secret").cloned()), Some(text("hidden")));
    assert!(stored(&db, "drops", "d1").is_some());
}

/// D4 (fact B4): the end of a dry run makes no `error` event. The database opens inside the capture, so the writer
/// thread carries its dispatcher; the positive control is the debug event of the writer thread for a write decided
/// under another generation, so that a capture that sees nothing of the writer does not pass.
#[test]
fn the_writer_logs_no_error() {
    let capture = ferrobase_testlog::Capturing::start();
    let dir = private_tempdir();
    let db = open(dir.path());

    let stale = Some(db.write_generation() + 1);
    let busy = db.write_dry_run(&alice(), origin("d4-busy"), vec![note("n4", "four")], Some(session()), None, stale);
    assert!(matches!(busy, Err(WriteError::Busy)), "{busy:?}");
    assert!(!capture.named(OLD_GENERATION_EVENT).is_empty(), "the capture sees the events of the writer thread");

    let answer = dry_run(&db, "d4-dry", vec![note("n4", "four"), retitle("n0", "zero again")]).expect("the dry run");
    assert_eq!(answer.len(), 2);

    let errors: Vec<_> = capture.all().into_iter().filter(|event| event.level == tracing::Level::ERROR).collect();
    assert!(errors.is_empty(), "error events: {errors:#?}");
}
