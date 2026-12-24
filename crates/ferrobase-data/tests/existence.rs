//! No existence oracle (spec section 9.1): a user's update or delete of a row that exists but that the user
//! cannot read gives the answer of a row that does not exist (`not_found`), on each write path. A client sees the
//! same code, the same message shape (the message names only the id that the client sent), the same stored
//! answer of its write key, the same hook calls with the same inputs, and the same database. A row that the user
//! CAN read, and whose update or delete rule refuses the write, stays `rule_denied`: the user knows that it exists.
use crate::scripted;
use crate::support;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_data::{
    Authority, CheckOperation, CollectionName, Commit, Database, DbError, HookCall, HookKind, HookLimits, HookReply, HookSession,
    HookTable, Op, Operation, Options, Origin, PackageName, Row, Schema, TxReply, TxRequest, User, Value, WriteError, WriteKey, test_id,
};
use scripted::{Script, Scripted, Seen, keeps, never_ends};

/// `notes`: a user reads their own notes and the shared ones; the owner and the editor of a note may update and
/// delete it. `logs`: open rules; a full-authority write of a log row runs the `before` hook that makes a nested
/// write as a user.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "editor": { "type": "text", "required": false },
                "shared": { "type": "bool", "required": true, "default": false },
                "title": { "type": "text", "required": true },
                "code": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["code"], "unique": true }],
            "rules": {
                "read": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "shared": { "_eq": true } }] },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "editor": { "_eq": { "_user": "id" } } }] },
                "delete": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "editor": { "_eq": { "_user": "id" } } }] }
            }
        },
        "logs": {
            "fields": { "text": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

/// The rows of the fixture. `alice` owns each note. bob cannot read `secret` (he is its editor, so its update
/// and delete rules alone would let him write it) nor `private`; he can read `public`, whose update and delete
/// rules refuse him; he can read `shared` and is its editor. `gone` is no row.
#[derive(Clone, Copy, Debug)]
enum Target {
    Gone,
    Secret,
    Private,
    Public,
    Shared,
}

impl Target {
    fn id(self) -> String {
        test_id(match self {
            Target::Gone => "gone",
            Target::Secret => "secret",
            Target::Private => "private",
            Target::Public => "public",
            Target::Shared => "shared",
        })
    }
}

fn seed_note(id: Target, editor: Option<&User>, shared: bool) -> Op {
    let mut row: Row = [
        ("id".to_string(), text(&id.id())),
        ("owner".to_string(), text(user("alice").id.as_str())),
        ("shared".to_string(), Value::Bool(shared)),
        ("title".to_string(), text("first")),
    ]
    .into_iter()
    .collect();
    if let Some(editor) = editor {
        row.insert("editor".into(), text(editor.id.as_str()));
    }
    Op::Insert { collection: name("notes"), row }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Update,
    Delete,
}

impl Kind {
    fn op(self, target: Target) -> Op {
        let id = target.id().as_str().into();
        match self {
            Kind::Update => {
                Op::Update { collection: name("notes"), id, set: [("title".to_string(), text("changed"))].into_iter().collect() }
            }
            Kind::Delete => Op::Delete { collection: name("notes"), id },
        }
    }

    fn operation(self) -> Operation {
        match self {
            Kind::Update => Operation::Update,
            Kind::Delete => Operation::Delete,
        }
    }

    fn check(self) -> CheckOperation {
        match self {
            Kind::Update => CheckOperation::Update,
            Kind::Delete => CheckOperation::Delete,
        }
    }
}

struct Fx {
    db: Database,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

/// A fresh database with the notes of [`Target`]; each case starts from the same state.
fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options {
        on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)),
        // Not a test of a limit: an hour, longer than any run of this test.
        hook_limits: HookLimits { db_transaction: Duration::from_secs(3600), ..HookLimits::default() },
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    // The canonical DDL makes the unique index of the schema.
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let bob = user("bob");
    db.write_as(
        &Authority::Full,
        vec![
            seed_note(Target::Secret, Some(&bob), false),
            seed_note(Target::Private, None, false),
            seed_note(Target::Public, None, true),
            seed_note(Target::Shared, Some(&bob), true),
        ],
    )
    .unwrap();
    Fx { db, commits, _dir: dir }
}

/// The error as a client sees it: the code, the message with the id that the client sent replaced by `<id>`, the
/// field and the reason.
#[derive(Debug, PartialEq)]
struct Seen4 {
    code: String,
    message: String,
    field: Option<String>,
    reason: Option<String>,
}

fn of_write_error(error: &WriteError, target: Target) -> Seen4 {
    Seen4 {
        code: error.code().to_string(),
        message: error.to_string().replace(&target.id(), "<id>"),
        field: error.field().map(str::to_string),
        reason: error.reason().map(str::to_string),
    }
}

fn of_db_error(error: &DbError, target: Target) -> Seen4 {
    Seen4 {
        code: error.code.to_string(),
        message: error.message.replace(&target.id(), "<id>"),
        field: error.field.clone(),
        reason: error.reason.clone(),
    }
}

/// What the database holds and what it sent: every row of each collection (with `_seq` and `_version`), the
/// sequence number, the commits, the stored write keys and the tombstones.
#[derive(Debug, PartialEq)]
struct State {
    notes: Vec<Row>,
    logs: Vec<Row>,
    seq: u64,
    commits: usize,
    writes: i64,
    tombstones: i64,
}

fn state(fx: &Fx) -> State {
    let all = |collection: &str| fx.db.find_records(&Authority::Full, &name(collection), None, &[], None).unwrap();
    let count = |table: &'static str| {
        let sql = match table {
            "_writes" => "SELECT count(*) FROM _writes",
            "_tombstones" => "SELECT count(*) FROM _tombstones",
            other => panic!("no count statement for {other}"),
        };
        fx.db.with_writer(move |conn| conn.query_row(sql, [], |r| r.get::<_, i64>(0))).unwrap().unwrap()
    };
    State {
        notes: all("notes"),
        logs: all("logs"),
        seq: fx.db.seq().unwrap(),
        commits: fx.commits.lock().unwrap().len(),
        writes: count("_writes"),
        tombstones: count("_tombstones"),
    }
}

/// Everything that a case can observe, with no time in it.
#[derive(Debug, PartialEq)]
struct Observed {
    error: Seen4,
    /// The answer of a second send of the same write key, where the path has a key.
    replay: Option<Seen4>,
    /// The hook calls, with their inputs.
    calls: Vec<HookCall>,
    state: State,
}

/// A hook table: a guard (index 0) and a `before` hook (index 1) on the update and the delete of `notes`, and with
/// `nested`, a `before` hook (index 2) on the create of `logs`.
fn table(nested: bool) -> HookTable {
    let mut table = HookTable::default();
    for operation in [Operation::Update, Operation::Delete] {
        table.guard.insert((name("notes"), operation), vec![0]);
        table.before.insert((name("notes"), operation), vec![1]);
    }
    if nested {
        table.before.insert((name("logs"), Operation::Create), vec![2]);
    }
    table
}

fn log_row() -> Op {
    Op::Insert {
        collection: name("logs"),
        row: [("id".to_string(), text(&test_id("log"))), ("text".to_string(), text("x"))].into_iter().collect(),
    }
}

fn origin() -> Origin {
    Origin::new("r".into(), None)
}

/// The paths of a user's write.
#[derive(Clone, Copy, Debug)]
enum Path {
    /// `Database::write`: the client write with no key.
    Write,
    /// `Database::write_keyed`, then the same key again.
    Keyed,
    /// `Database::write_as` with `Authority::User`.
    WriteAs,
    /// A `before` hook of a full-authority write sends the user's write on the open transaction.
    HookSession,
    /// An explicit transaction of server code sends the user's write, then commits.
    Transaction,
}

const PATHS: [Path; 5] = [Path::Write, Path::Keyed, Path::WriteAs, Path::HookSession, Path::Transaction];

fn run(path: Path, kind: Kind, target: Target) -> Result<Observed, String> {
    let fx = open();
    let bob = user("bob");
    let op = kind.op(target);
    let seen = Seen::default();
    let error = |result: Result<(), Seen4>| result.err().ok_or_else(|| format!("{path:?} {kind:?} {target:?}: the write passed"));
    let (error, replay) = match path {
        Path::Write => (error(fx.db.write(&bob, vec![op]).map(drop).map_err(|e| of_write_error(&e, target)))?, None),
        Path::Keyed => {
            let key = WriteKey::parse("0123456789abcdef").unwrap();
            let first = error(fx.db.write_keyed(&bob, &key, vec![op.clone()]).map(drop).map_err(|e| of_write_error(&e, target)))?;
            let again = error(fx.db.write_keyed(&bob, &key, vec![op]).map(drop).map_err(|e| of_write_error(&e, target)))?;
            (first, Some(again))
        }
        Path::WriteAs => (error(fx.db.write_as(&Authority::User(bob), vec![op]).map(drop).map_err(|e| of_write_error(&e, target)))?, None),
        Path::HookSession => {
            let reply: Arc<Mutex<Option<TxReply>>> = Arc::default();
            let sink = reply.clone();
            let nested: Script = Arc::new(move |call, tx, session, _| {
                let answer =
                    tx.serve(TxRequest::Write { records: true, authority: Authority::User(user("bob")), ops: vec![op.clone()] }, session);
                *sink.lock().unwrap() = Some(answer);
                Ok(scripted::record_of(call).map_or(HookReply::Done, HookReply::Record))
            });
            // The `before` hook of notes never ends: a refused write must not call it.
            let session = Scripted::with_seen(table(true), vec![keeps(), never_ends(), nested], &seen);
            fx.db.write_keyed_with(&Authority::Full, origin(), None, vec![log_row()], Some(session)).map_err(|e| e.to_string())?;
            let answer = reply.lock().unwrap().take().ok_or("the nested write ran")?;
            match answer {
                TxReply::Failed(e) => (of_db_error(&e, target), None),
                other => return Err(format!("{path:?} {kind:?} {target:?}: the write passed: {other:?}")),
            }
        }
        Path::Transaction => {
            let session: Box<dyn HookSession> = Scripted::with_seen(table(false), vec![keeps(), never_ends()], &seen);
            let tx = crate::scripted::full_transaction(&fx.db, origin(), session).map_err(|e| e.to_string())?;
            let answer = tx.request(TxRequest::Write { records: true, authority: Authority::User(bob), ops: vec![op] });
            let TxReply::Committed(_) = tx.request(TxRequest::Commit { key: None }) else { return Err("the transaction commits".into()) };
            match answer {
                TxReply::Failed(e) => (of_db_error(&e, target), None),
                other => return Err(format!("{path:?} {kind:?} {target:?}: the write passed: {other:?}")),
            }
        }
    };
    let calls = seen.calls().into_iter().map(|(call, _, _)| call).collect();
    Ok(Observed { error, replay, calls, state: state(&fx) })
}

/// For each path and for update and delete: the write of a row that bob cannot read is observed exactly as the
/// write of a row that does not exist, also where the update and delete rules alone would let him write it.
#[test]
fn a_row_that_the_user_cannot_read_is_not_found_on_each_path() {
    let mut cases = 0;
    for path in PATHS {
        for kind in [Kind::Update, Kind::Delete] {
            let gone = run(path, kind, Target::Gone).unwrap();
            assert_eq!(gone.error.code, "not_found", "{path:?} {kind:?}");
            for hidden in [Target::Secret, Target::Private] {
                let observed = run(path, kind, hidden).unwrap();
                assert_eq!(observed, gone, "{path:?} {kind:?} {hidden:?}: observed as a row that does not exist");
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 20, "each case ran");
}

/// A guard inside a transaction gets no `old` for a row that the user cannot read, as for a row that does not
/// exist; for a row that the user can read it gets the stored row. No `before` hook runs in a refused write.
#[test]
fn a_guard_gets_no_old_row_that_the_user_cannot_read() {
    for kind in [Kind::Update, Kind::Delete] {
        for (target, has_old) in [(Target::Gone, false), (Target::Secret, false), (Target::Public, true)] {
            let observed = run(Path::Transaction, kind, target).unwrap();
            let guards: Vec<bool> = observed
                .calls
                .iter()
                .map(|call| match (&call.kind, &call.input) {
                    (HookKind::Guard, ferrobase_data::HookInput::Guard { old, .. }) => old.is_some(),
                    other => panic!("{kind:?} {target:?}: only the guard runs, got {other:?}"),
                })
                .collect();
            assert_eq!(guards, vec![has_old], "{kind:?} {target:?}");
            assert_eq!(observed.calls[0].operation, Some(kind.operation()));
        }
    }
}

/// The pair of the rule above: a row that bob CAN read and whose rule refuses him stays `rule_denied` on each path.
#[test]
fn a_row_that_the_user_can_read_and_may_not_write_is_rule_denied_on_each_path() {
    let mut cases = 0;
    for path in PATHS {
        for kind in [Kind::Update, Kind::Delete] {
            let observed = run(path, kind, Target::Public).unwrap();
            assert_eq!(observed.error.code, "rule_denied", "{path:?} {kind:?}");
            if let Some(replay) = &observed.replay {
                assert_eq!(replay.code, "rule_denied", "{path:?} {kind:?}: the stored answer");
            }
            cases += 1;
        }
    }
    assert_eq!(cases, 10, "each case ran");
}

/// A row that bob can read and may write: the write passes on each path (the read check refuses nothing more).
#[test]
fn a_row_that_the_user_can_read_and_may_write_is_written() {
    let bob = user("bob");
    for kind in [Kind::Update, Kind::Delete] {
        let fx = open();
        fx.db.write(&bob, vec![kind.op(Target::Shared)]).unwrap();
        let fx = open();
        fx.db.write_as(&Authority::User(bob.clone()), vec![kind.op(Target::Shared)]).unwrap();
        let fx = open();
        let (session, seen) = Scripted::boxed(table(false), vec![keeps(), keeps()]);
        let tx = crate::scripted::full_transaction(&fx.db, origin(), session).unwrap();
        let TxReply::Written(_) =
            tx.request(TxRequest::Write { records: true, authority: Authority::User(bob.clone()), ops: vec![kind.op(Target::Shared)] })
        else {
            panic!("{kind:?}: the write passes in a transaction")
        };
        let TxReply::Committed(_) = tx.request(TxRequest::Commit { key: None }) else { panic!("the transaction commits") };
        assert_eq!(seen.count(), 2, "{kind:?}: the guard and the before hook ran");
    }
}

/// `can` (`Database::check`, and `Check` on a transaction) agrees with the write: no for a row that bob cannot
/// read, also where the update and delete rules alone would say yes; no for a row that does not exist.
#[test]
fn check_says_no_for_a_row_that_the_user_cannot_read() {
    let fx = open();
    let bob = user("bob");
    let record = |target: Target| -> Row { [("id".to_string(), text(&target.id()))].into_iter().collect() };
    let tx = crate::scripted::full_transaction(&fx.db, origin(), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap();
    for kind in [Kind::Update, Kind::Delete] {
        for (target, expected) in
            [(Target::Gone, false), (Target::Secret, false), (Target::Private, false), (Target::Public, false), (Target::Shared, true)]
        {
            let answer = fx.db.check(&bob, kind.check(), &name("notes"), &record(target), None).unwrap();
            assert_eq!(answer, expected, "{kind:?} {target:?}");
            let in_tx = tx.request(TxRequest::Check {
                user: bob.clone(),
                operation: kind.check(),
                collection: name("notes"),
                record: record(target),
                set: None,
            });
            assert_eq!(in_tx, TxReply::Allowed(expected), "{kind:?} {target:?} in a transaction");
        }
    }
}

/// A batch whose first op is valid and whose second op names a row that bob cannot read fails as with a row that does
/// not exist: the same error value (the second op's `not_found`; an error carries no op position), and the first op
/// rolls back with it.
#[test]
fn a_batch_with_a_valid_op_then_an_op_on_a_row_that_the_user_cannot_read_fails_as_with_an_absent_row() {
    let bob = user("bob");
    let untouched = state(&open());
    for kind in [Kind::Update, Kind::Delete] {
        let outcome = |target: Target| {
            let fx = open();
            let error = fx.db.write(&bob, vec![Kind::Update.op(Target::Shared), kind.op(target)]).unwrap_err();
            assert_eq!(error, WriteError::NotFound { collection: name("notes"), id: target.id().as_str().into() }, "{kind:?} {target:?}");
            (of_write_error(&error, target), state(&fx))
        };
        let gone = outcome(Target::Gone);
        assert_eq!(gone.1, untouched, "{kind:?}: the first op rolled back");
        assert_eq!(outcome(Target::Secret), gone, "{kind:?}");
        assert_eq!(outcome(Target::Private), gone, "{kind:?}");
    }
}

/// A unique index cannot hide that a value is taken (the owner's list of remaining oracles), but its `conflict`
/// message names no row: not the user's own row (which does not "exist already"), and not the row that holds the
/// value, which the user cannot read.
#[test]
fn a_unique_conflict_names_no_row() {
    let fx = open();
    let set_code = |target: Target, code: &str| Op::Update {
        collection: name("notes"),
        id: target.id().as_str().into(),
        set: [("code".to_string(), text(code))].into_iter().collect(),
    };
    fx.db.write_as(&Authority::Full, vec![set_code(Target::Private, "taken")]).unwrap();
    let error = fx.db.write(&user("bob"), vec![set_code(Target::Shared, "taken")]).unwrap_err();
    assert_eq!(error.code(), "conflict");
    let message = error.to_string();
    assert!(!message.contains(&Target::Shared.id()) && !message.contains(&Target::Private.id()), "{message}");
    assert!(message.contains("code"), "the message names the field: {message}");
    assert!(!message.contains("taken"), "the message names no value: {message}");
    assert_eq!(error.field(), Some("code"), "an index on one field names it as the field at fault");
    // Server code gets the field in its `DbError` (the JS `FerrobaseError.field`).
    let tx = crate::scripted::full_transaction(&fx.db, origin(), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap();
    let reply = tx.request(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![set_code(Target::Shared, "taken")] });
    let TxReply::Failed(failed) = reply else { panic!("the write fails: {reply:?}") };
    assert_eq!((failed.code, failed.field.as_deref()), ("conflict", Some("code")));
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    // An insert with a taken id still names the id that the caller sent.
    let note = seed_note(Target::Public, None, true);
    let error = fx.db.write_as(&Authority::Full, vec![note]).unwrap_err();
    assert_eq!(error, WriteError::Conflict { collection: name("notes"), id: Target::Public.id().as_str().into() });
}
