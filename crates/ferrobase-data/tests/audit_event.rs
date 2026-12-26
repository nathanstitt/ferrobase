//! The events of packages in the audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 12): an event
//! (`AuditEvent`) is a row with `op = 'event'` that the commit of its write writes, with the number, the time and the
//! actor of that commit. `Database::write_events` writes events as a commit of their own; `TxRequest::AuditEvent` puts an
//! event into the commit of an explicit transaction. The checks refuse a bad kind, a bad detail, a bad record, a
//! collection of another package and more than 64 events in one commit (`audit_event`).
//!
//! The package `demo` has `m` (registered with `readers: managers`) and `r` (registered with `readers: rule`; each user
//! reads its records); the package `other` has `x`. Alice is a member, ann has the manager role `admin`, dave is a
//! superuser, carol is disabled and erin is deleted.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::audit_fixture;
use crate::scripted;
use crate::support;

use std::{sync::Arc, time::Duration};

use ferrobase_data::{
    ActorKind, AuditEntry, AuditEvent, AuditQuery, AuditReader, AuditReaders, AuditSet, Authority, CollectionName, Database, HookTable, Op,
    Options, Origin, PackageName, Row, RowId, Schema, TestClock, TxReply, TxRequest, User, UserId, Value, WriteError,
    audit::{TrimCut, Watermark, trim_step},
    test_id,
    uninstall::uninstall_on,
};

const DEMO: &str = r#"{"formatVersion":7,"collections":{
    "m":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "r":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

const OTHER: &str = r#"{"formatVersion":7,"collections":{
    "x":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

/// The time of the test clock at the open, in ms.
const NOW: i64 = 1_800_000_000_000;

fn name(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn package(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

/// The core: `audit` of the compiled core schema with its real read rule (`_auditTarget`), and a `users` with the
/// columns that the read rule and the actor check read.
fn core() -> String {
    let mut core: serde_json::Value = serde_json::from_str(&audit_fixture::core_audit()).unwrap();
    core["collections"]["audit"]["rules"]["read"] = serde_json::json!({"_auditTarget": {}});
    core["collections"]["users"] = serde_json::json!({
        "fields": {
            "superuser": {"type": "bool", "required": true, "default": false},
            "disabled": {"type": "bool", "required": true, "default": false},
            "deleted": {"type": "bool", "required": true, "default": false}
        },
        "indexes": [],
        "rules": {"read": {}, "create": null, "update": null, "delete": null}
    });
    core.to_string()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core()).unwrap();
    schema.merge(Schema::from_compiled(&package("demo"), DEMO).unwrap()).unwrap();
    schema.merge(Schema::from_compiled(&package("other"), OTHER).unwrap()).unwrap();
    let entry = |readers| AuditEntry { fields: vec!["title".into()], redact: Vec::new(), parent: None, readers };
    let set = AuditSet::new([(name("demo/m"), entry(AuditReaders::Managers)), (name("demo/r"), entry(AuditReaders::Rule))])
        .with_managers(vec!["admin".into()]);
    schema.set_audit(set);
    schema.validate().unwrap();
    schema
}

struct Fx {
    db: Database,
    clock: TestClock,
    _dir: tempfile::TempDir,
}

fn insert(collection: &str, short: &str, pairs: &[(&str, Value)]) -> Op {
    let mut row: Row = pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect();
    row.insert("id".into(), Value::Text(test_id(short)));
    Op::Insert { collection: name(collection), row }
}

/// The database of the module doc, with the record `r1` of `demo/r` (and its create row).
fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(NOW);
    let options = Options { clock: Arc::new(clock.clone()), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    // `_secrets` as the auth crate makes it on a real server: `uninstall_on` deletes the package's secrets.
    let ddl = format!(
        "{}\nCREATE TABLE \"_secrets\" (\"key\" TEXT PRIMARY KEY NOT NULL, \"value\" BLOB NOT NULL) STRICT;",
        support::ddl(&schema())
    );
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let users = vec![
        insert("users", "alice", &[]),
        insert("users", "ann", &[]),
        insert("users", "dave", &[("superuser", Value::Bool(true))]),
        insert("users", "carol", &[("disabled", Value::Bool(true))]),
        insert("users", "erin", &[("deleted", Value::Bool(true))]),
    ];
    db.write_as(&Authority::Full, users).unwrap();
    db.write_as(&Authority::Full, vec![insert("demo/r", "r1", &[("title", Value::Text("one".into()))])]).unwrap();
    Fx { db, clock, _dir: dir }
}

fn member(short: &str) -> User {
    ferrobase_data::test_user(test_id(short), "member")
}

fn manager() -> User {
    ferrobase_data::test_user(test_id("ann"), "admin")
}

/// An event of `demo` with the kind `kind`, about `collection` and `record` (a short name of a test id), with the detail
/// `{"n": n}`.
fn event(kind: &str, collection: Option<&str>, record: Option<&str>, n: i64) -> AuditEvent {
    let record = record.map(test_id);
    AuditEvent::new(&package("demo"), kind, collection, record.as_deref(), serde_json::json!({ "n": n })).unwrap()
}

/// The origin of a write of server code for `caller`.
fn origin(caller: Option<User>) -> Origin {
    Origin::new("audit-event".into(), caller)
}

/// One stored event row, each column of it.
#[derive(Debug, PartialEq)]
struct Stored {
    collection: Option<String>,
    record: Option<String>,
    parent: Option<String>,
    actor_kind: String,
    actor: Option<String>,
    changes: Option<String>,
    kind: String,
    detail: String,
    package: String,
    seq: i64,
    at: i64,
}

impl Fx {
    /// Each event row, in commit order and then by kind.
    fn events(&self) -> Vec<Stored> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare(
                    "SELECT collection, record, parent, actor_kind, actor, changes, kind, detail, package, _seq, at FROM audit \
                     WHERE op = 'event' ORDER BY _seq, kind, id",
                )?;
                statement
                    .query_map([], |row| {
                        Ok(Stored {
                            collection: row.get(0)?,
                            record: row.get(1)?,
                            parent: row.get(2)?,
                            actor_kind: row.get(3)?,
                            actor: row.get(4)?,
                            changes: row.get(5)?,
                            kind: row.get(6)?,
                            detail: row.get(7)?,
                            package: row.get(8)?,
                            seq: row.get(9)?,
                            at: row.get(10)?,
                        })
                    })?
                    .collect()
            })
            .unwrap()
    }

    /// The (kind, actor_kind, actor) of each event row, in commit order.
    fn actors(&self) -> Vec<(String, String, Option<String>)> {
        self.events().into_iter().map(|row| (row.kind, row.actor_kind, row.actor)).collect()
    }

    /// The (op, kind or collection) of each audit row that `user` reads through the read rule, sorted.
    fn read_as(&self, user: &User) -> Vec<(String, String)> {
        let rows = self.db.find_records(&Authority::User(user.clone()), &name("audit"), None, &[], None).unwrap();
        let mut seen: Vec<(String, String)> = rows.iter().map(shape).collect();
        seen.sort();
        seen
    }
}

/// The (op, kind) of an event row, or the (op, collection) of a record row.
fn shape(row: &Row) -> (String, String) {
    let text = |key: &str| match row.get(key) {
        Some(Value::Text(text)) => text.clone(),
        _ => String::new(),
    };
    let what = if text("op") == "event" { text("kind") } else { text("collection") };
    (text("op"), what)
}

fn code(result: Result<impl std::fmt::Debug, WriteError>) -> &'static str {
    match result {
        Ok(value) => panic!("the write was not refused: {value:?}"),
        Err(error) => error.code(),
    }
}

/// E1: an event alone is one commit, with the number and the time of the commit, `op = 'event'`, `parent` and `changes`
/// null, and the actor of its origin: a caller gives `user` and the caller, a named actor (`Origin::actor`) gives `user`
/// and that user, a job gives `job`, and server code that acts for no user gives `system`.
#[test]
fn an_event_alone_is_a_commit_with_the_actor_of_its_origin() {
    let fx = open();
    let seq = fx.db.write_events(origin(Some(member("alice"))), vec![event("note.seen", Some("m"), Some("r1"), 1)], None).unwrap();
    let named = Origin { actor: Some(UserId::from(test_id("ann").as_str())), ..origin(None) };
    fx.db.write_events(named, vec![event("by.name", None, None, 2)], None).unwrap();
    fx.db.write_events(Origin { kind: ActorKind::Job, ..origin(None) }, vec![event("by.job", None, None, 3)], None).unwrap();
    fx.db.write_events(origin(None), vec![event("by.system", None, None, 4)], None).unwrap();

    let events = fx.events();
    let first = Stored {
        collection: Some("demo/m".into()),
        record: Some(test_id("r1")),
        parent: None,
        actor_kind: "user".into(),
        actor: Some(test_id("alice")),
        changes: None,
        kind: "note.seen".into(),
        detail: r#"{"n":1}"#.into(),
        package: "demo".into(),
        seq: i64::try_from(seq).unwrap(),
        at: NOW,
    };
    assert_eq!(events[0], first);
    let actors = fx.actors();
    assert_eq!(
        actors[1..],
        [
            ("by.name".to_string(), "user".to_string(), Some(test_id("ann"))),
            ("by.job".to_string(), "job".to_string(), None),
            ("by.system".to_string(), "system".to_string(), None),
        ]
    );
    let numbers: Vec<i64> = events.iter().map(|row| row.seq).collect();
    assert!(numbers.windows(2).all(|pair| pair[0] < pair[1]), "each write is its own commit: {numbers:?}");
}

/// E2: a named actor that is no enabled, not-deleted user is refused with `unknown_actor`, and nothing is written.
#[test]
fn a_named_actor_that_is_no_enabled_user_is_refused() {
    let fx = open();
    for who in ["nobody", "carol", "erin"] {
        let named = Origin { actor: Some(UserId::from(test_id(who).as_str())), ..origin(None) };
        assert_eq!(code(fx.db.write_events(named, vec![event("by.name", None, None, 1)], None)), "unknown_actor", "{who}");
    }
    assert_eq!(fx.events(), Vec::new());
}

/// E3: the checks of an event: the kind, the detail (an object of at most 1024 bytes of JSON), the record (1 to 255
/// bytes, with its collection) and the collection (a short name or the address of a collection of the package; never
/// one of another package or of the core). Each refusal is `audit_event`.
#[test]
fn a_bad_event_is_refused() {
    let demo = package("demo");
    let new = |kind: &str, collection: Option<&str>, record: Option<&str>, detail: serde_json::Value| {
        AuditEvent::new(&demo, kind, collection, record, detail).map(|_| ())
    };
    let empty = || serde_json::json!({});
    let long_kind = format!("a{}", "b".repeat(64));
    for kind in ["", "A", "1a", "a b", "a/b", "é", long_kind.as_str()] {
        assert_eq!(code(new(kind, None, None, empty())), "audit_event", "{kind:?}");
    }
    assert!(new(&format!("a{}", "b".repeat(63)), None, None, empty()).is_ok(), "64 bytes");
    assert!(new("a.b-c_9", None, None, empty()).is_ok());
    for detail in [serde_json::json!([1]), serde_json::json!(1), serde_json::json!("text"), serde_json::Value::Null] {
        assert_eq!(code(new("a", None, None, detail.clone())), "audit_event", "{detail}");
    }
    // `{"t":"<n>"}` is n + 8 bytes of JSON.
    assert!(new("a", None, None, serde_json::json!({ "t": "x".repeat(1016) })).is_ok(), "1024 bytes");
    assert_eq!(code(new("a", None, None, serde_json::json!({ "t": "x".repeat(1017) }))), "audit_event", "1025 bytes");
    assert_eq!(code(new("a", None, Some("r1"), empty())), "audit_event", "a record needs its collection");
    assert_eq!(code(new("a", Some("m"), Some(""), empty())), "audit_event", "an empty record");
    assert_eq!(code(new("a", Some("m"), Some(&"r".repeat(256)), empty())), "audit_event", "a record of 256 bytes");
    assert!(new("a", Some("m"), Some(&"r".repeat(255)), empty()).is_ok(), "255 bytes");
    assert_eq!(code(new("a", Some("other/x"), None, empty())), "audit_event", "a collection of another package");
    assert_eq!(code(new("a", Some("Bad"), None, empty())), "audit_event", "not a name");
    let own = AuditEvent::new(&demo, "a", Some("demo/m"), None, empty()).unwrap();
    assert_eq!(own.collection(), Some(&name("demo/m")), "the full address of an own collection");
    let core = AuditEvent::new(&PackageName::builtin(), "a", Some("users"), None, empty());
    assert_eq!(code(core.map(|_| ())), "audit_event", "an event of the core names no collection");

    let fx = open();
    let unknown = AuditEvent::new(&demo, "a", Some("nope"), None, empty()).unwrap();
    assert_eq!(code(fx.db.write_events(origin(None), vec![unknown], None)), "audit_event", "the writer checks its schema");
    assert_eq!(fx.events(), Vec::new());
}

/// E4: a commit holds at most 64 events: 65 are refused and nothing is written; 64 write 64 rows with one number.
#[test]
fn a_commit_holds_at_most_64_events() {
    let fx = open();
    let many = |count: i64| (0..count).map(|n| event("bulk", None, None, n)).collect::<Vec<_>>();
    assert_eq!(code(fx.db.write_events(origin(None), many(65), None)), "audit_event");
    assert_eq!(fx.events(), Vec::new());
    let seq = fx.db.write_events(origin(None), many(64), None).unwrap();
    let events = fx.events();
    assert_eq!(events.len(), 64);
    assert!(events.iter().all(|row| row.seq == i64::try_from(seq).unwrap()));
}

fn no_hooks() -> Box<dyn ferrobase_data::HookSession> {
    scripted::Scripted::boxed(HookTable::default(), Vec::new()).0
}

/// E5: in an explicit transaction an event joins its commit: it has the number of the writes of the transaction, and a
/// rollback leaves no row. A transaction with only an event commits. The 65th event of a transaction is refused, and the
/// transaction goes on.
#[test]
fn an_event_in_a_transaction_joins_its_commit() {
    let fx = open();
    let tx = scripted::full_transaction(&fx.db, origin(Some(member("alice"))), no_hooks()).unwrap();
    let write = TxRequest::Write {
        records: true,
        authority: Authority::Full,
        ops: vec![insert("demo/r", "r2", &[("title", Value::Text("two".into()))])],
    };
    assert!(matches!(tx.request(write), TxReply::Written(_)));
    assert_eq!(tx.request(TxRequest::AuditEvent(event("in.tx", Some("r"), Some("r2"), 1))), TxReply::Done);
    let TxReply::Committed(seq) = tx.request(TxRequest::Commit { key: None }) else { panic!("the commit") };
    let seq = i64::try_from(seq).unwrap();
    let numbers: Vec<i64> = fx
        .db
        .read_for_tests(move |conn| {
            conn.prepare("SELECT _seq FROM audit WHERE record = ?1")?.query_map([test_id("r2")], |r| r.get(0))?.collect()
        })
        .unwrap();
    assert_eq!(numbers, [seq, seq], "the create row and the event share the commit");
    assert_eq!(fx.actors(), [("in.tx".to_string(), "user".to_string(), Some(test_id("alice")))]);

    let tx = scripted::full_transaction(&fx.db, origin(None), no_hooks()).unwrap();
    assert_eq!(tx.request(TxRequest::AuditEvent(event("rolled.back", None, None, 1))), TxReply::Done);
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    assert_eq!(fx.events().len(), 1, "a rollback leaves no event");

    let tx = scripted::full_transaction(&fx.db, origin(None), no_hooks()).unwrap();
    for n in 0..64 {
        assert_eq!(tx.request(TxRequest::AuditEvent(event("bulk", None, None, n))), TxReply::Done);
    }
    let TxReply::Failed(refused) = tx.request(TxRequest::AuditEvent(event("bulk", None, None, 64))) else { panic!("the 65th") };
    assert_eq!(refused.code, "audit_event");
    let TxReply::Committed(alone) = tx.request(TxRequest::Commit { key: None }) else { panic!("a commit of events only") };
    assert!(i64::try_from(alone).unwrap() > seq);
    assert_eq!(fx.events().len(), 65, "the event of before and the 64 of this commit");
}

/// E6: who reads an event through the read rule (`_auditTarget`): a member reads the record rows of `r` but no event, also
/// not the event that names `r1`, which the member reads; a manager reads the event with no collection and the event of
/// the `managers` collection `m`, never the event of the `rule` collection `r`; a superuser reads each. The read API
/// gives the same rows to the reader `Managers`, and each row to `All`.
#[test]
fn a_manager_reads_the_events_with_no_collection_or_of_a_managers_collection() {
    let fx = open();
    let events = vec![event("loose", None, None, 1), event("of.m", Some("m"), None, 2), event("of.r", Some("r"), Some("r1"), 3)];
    fx.db.write_events(origin(None), events, None).unwrap();
    let row = |op: &str, what: &str| (op.to_string(), what.to_string());

    assert_eq!(fx.read_as(&member("alice")), [row("create", "demo/r")], "a member reads by the record rule only");
    assert_eq!(fx.read_as(&manager()), [row("create", "demo/r"), row("event", "loose"), row("event", "of.m")]);
    let all = [row("create", "demo/r"), row("event", "loose"), row("event", "of.m"), row("event", "of.r")];
    assert_eq!(fx.read_as(&member("dave")), all, "a superuser");

    let kinds = |reader| {
        let page = fx.db.audit_log(reader, &AuditQuery::default()).unwrap();
        let mut kinds: Vec<String> = page.rows.iter().filter_map(|row| row.kind.clone()).collect();
        kinds.sort();
        kinds
    };
    assert_eq!(kinds(AuditReader::Managers), ["loose", "of.m"]);
    assert_eq!(kinds(AuditReader::All), ["loose", "of.m", "of.r"]);
}

/// E7: the age cut of the trim removes an event as it removes a record row; the cap counts an event that names a record
/// in the one cap of that record; the uninstall of a package removes its events, also those with no collection, and
/// keeps the events of another package.
#[test]
fn the_trim_and_the_uninstall_remove_events() {
    let fx = open();
    fx.db.write_events(origin(None), vec![event("old", None, None, 1)], None).unwrap();
    fx.clock.advance(Duration::from_secs(60));
    let newer = NOW + 60_000;
    fx.db.write_events(origin(None), vec![event("of.r", Some("r"), Some("r1"), 2)], None).unwrap();
    let age = TrimCut::Age { before: newer };
    let (_, step) = fx.db.system_write(Vec::new(), move |tx| trim_step(tx, age, 1000)).unwrap();
    assert_eq!(step.deleted, 2, "the old event and the create row of r1");
    assert_eq!(fx.actors(), [("of.r".to_string(), "system".to_string(), None)]);

    fx.db
        .write_as(
            &Authority::Full,
            vec![Op::Update {
                collection: name("demo/r"),
                id: RowId::from(test_id("r1").as_str()),
                set: [("title".to_string(), Value::Text("new".into()))].into(),
            }],
        )
        .unwrap();
    let cap = TrimCut::Cap { after: Watermark::default(), keep: 1 };
    let (_, step) = fx.db.system_write(Vec::new(), move |tx| trim_step(tx, cap, 1000)).unwrap();
    assert_eq!(step.deleted, 1, "the record r1 has its event and its update row: the older (the event) goes");
    assert_eq!(fx.events(), Vec::new());

    fx.db.write_events(origin(None), vec![event("loose", None, None, 3), event("of.m", Some("m"), None, 4)], None).unwrap();
    let theirs = AuditEvent::new(&package("other"), "theirs", None, None, serde_json::json!({})).unwrap();
    fx.db.write_events(origin(None), vec![theirs], None).unwrap();
    let deleted = fx
        .db
        .with_writer(|conn| {
            let tx = conn.transaction().unwrap();
            let report = uninstall_on(&tx, &package("demo"), &[name("demo/m"), name("demo/r")], &[], 0).unwrap();
            tx.commit().unwrap();
            report.deleted.get("audit").copied()
        })
        .unwrap();
    assert_eq!(deleted, Some(3), "the two events of demo and the update row of r1");
    assert_eq!(fx.actors(), [("theirs".to_string(), "system".to_string(), None)]);
}

/// E8: a hook and a guard write no event: an event joins no savepoint, so it would stay after the rollback of the write
/// that ran the hook. A hook gets `unavailable_here`.
#[test]
fn a_hook_writes_no_event() {
    let fx = open();
    // The hook runs on the writer thread: it keeps the reply of its request, and the test asserts it after the write.
    let seen = Arc::new(std::sync::Mutex::new(None));
    let held = seen.clone();
    let hook: scripted::Script = Arc::new(move |_, server, session, _| {
        let reply = server.serve(TxRequest::AuditEvent(event("in.hook", None, None, 1)), session);
        *held.lock().unwrap() = Some(reply);
        Ok(ferrobase_data::HookReply::Done)
    });
    let table = HookTable { before_commit: vec![(0, name("demo/r"))], ..HookTable::default() };
    let (session, calls) = scripted::Scripted::boxed(table, vec![hook]);
    let ops = vec![insert("demo/r", "r3", &[])];
    fx.db.write_keyed_with(&Authority::Full, origin(None), None, ops, Some(session)).unwrap();
    assert_eq!(calls.count(), 1, "the hook ran");
    let reply = seen.lock().unwrap().take();
    assert!(matches!(reply, Some(TxReply::Failed(ref refused)) if refused.code == "unavailable_here"), "{reply:?}");
    assert_eq!(fx.events(), Vec::new());
}
