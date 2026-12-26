//! The seat check (`crate::seat` of the data core; TinyCld gap G62): each insert or update of `users` that gives a row a
//! seat runs the seat hooks of the server code before its statement, in the same transaction, and a refusal or a failure
//! leaves nothing. The check is in the shared op path, so it holds for a system write, a full-authority write, a client
//! write, a write of a Rust package and a write of a hook's `db`. Raw SQL is not checked (the reviewed exception).
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use crate::{scripted, support, timer::TestTimer};

use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use ferrobase_data::{
    Authority, CollectionName, Database, HookCall, HookError, HookKind, HookReply, HookSession, HookTable, NoServerCode, Op, Operation,
    Options, Origin, PackageAccess, PackageName, Row, Schema, SeatActor, SeatCause, SeatCounts, SeatInput, SeatKind, SeatScript, SqlValue,
    TxReply, TxRequest, TxServer, User, UserId, Value, WriteClaim, WriteError,
    package_scope::{PackageDb, PackageScope},
    test_id,
};
use scripted::{Script, Scripted};

/// `users` as the auth crate has it (the seat fields), open to each client: the client write tests need the rules.
const CORE: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "users": {
            "fields": {
                "name": { "type": "text", "required": true, "default": "" },
                "role": { "type": "text", "required": true, "default": "member" },
                "email": { "type": "text", "required": false },
                "username": { "type": "text", "required": false },
                "disabled": { "type": "bool", "required": true, "default": false },
                "superuser": { "type": "bool", "required": true, "default": false },
                "deleted": { "type": "bool", "required": true, "default": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// `users` with no `deleted` column: the count of the live rows cannot be read.
const CORE_NO_DELETED: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "users": {
            "fields": {
                "name": { "type": "text", "required": true, "default": "" },
                "role": { "type": "text", "required": true, "default": "member" },
                "disabled": { "type": "bool", "required": true, "default": false },
                "superuser": { "type": "bool", "required": true, "default": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const APP: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// A private table that the `also` step of a system write writes.
const PRIVATE_DDL: &str = r#"CREATE TABLE "_audit" ("n" INTEGER PRIMARY KEY AUTOINCREMENT, "what" TEXT NOT NULL) STRICT;"#;

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    open_with(CORE)
}

fn open_with(core: &str) -> Fx {
    open_options(core, Options::default())
}

/// The fixture with a hook timer that only the test moves.
fn open_timed() -> (Fx, Arc<TestTimer>) {
    let timer = Arc::new(TestTimer::default());
    (open_options(CORE, Options { hook_timer: timer.clone(), ..Options::default() }), timer)
}

fn open_options(core: &str, options: Options) -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let mut schema = Schema::from_compiled(&PackageName::builtin(), core).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), APP).unwrap()).unwrap();
    let options = Options { durability: ferrobase_data::Durability::Off, ..options };
    let db = Database::open(&dir.path().join("db"), schema.clone(), options).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(PRIVATE_DDL))).unwrap().unwrap();
    Fx { db: Arc::new(db), _dir: dir }
}

fn users() -> CollectionName {
    CollectionName::parse("users").unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

/// An insert of the user `name` with the role `role` and the fields `more`.
fn insert(name: &str, role: &str, more: &[(&str, Value)]) -> Op {
    let mut row = row(more);
    row.insert("id".into(), text(&test_id(name)));
    row.insert("role".into(), text(role));
    row.insert("name".into(), text(name));
    Op::Insert { collection: users(), row }
}

fn update(name: &str, set: &[(&str, Value)]) -> Op {
    Op::Update { collection: users(), id: test_id(name).into(), set: row(set) }
}

fn origin() -> Origin {
    Origin::new("r1".into(), None)
}

fn refuse(message: &str) -> HookError {
    HookError::Rejected { reason: "seat_cap".into(), message: message.into(), field: None }
}

/// Each `users` row: (id, role, disabled, superuser, deleted), by id.
fn stored(db: &Database) -> Vec<(String, String, bool, bool, bool)> {
    db.with_writer(|conn| {
        let mut statement = conn.prepare("SELECT id, role, disabled, superuser, deleted FROM users ORDER BY id").unwrap();
        statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    })
    .unwrap()
}

/// The rows of `_audit`, and the sequence number of the last commit.
fn audit_and_seq(db: &Database) -> (i64, i64) {
    db.with_writer(|conn| {
        let audit = conn.query_row("SELECT count(*) FROM _audit", [], |r| r.get(0)).unwrap();
        let seq = conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).unwrap();
        (audit, seq)
    })
    .unwrap()
}

/// A system write of `ops` whose `also` step adds one row to `_audit`.
fn system(db: &Database, ops: Vec<Op>) -> Result<u64, WriteError> {
    db.system_write(ops, |tx| {
        tx.execute("INSERT INTO _audit (what) VALUES ('write')", []).map(|_| ()).map_err(|e| WriteError::Storage(e.to_string()))
    })
    .map(|(seq, ())| seq)
}

/// The fixture with two live members `a` and `b`, written before any seat code is attached.
fn with_two() -> Fx {
    let fx = open();
    system(&fx.db, vec![insert("a", "member", &[]), insert("b", "member", &[])]).unwrap();
    fx
}

#[test]
fn an_insert_over_the_cap_is_refused_and_one_under_it_passes() {
    let fx = open();
    let script = SeatScript::cap(2);
    fx.db.attach_seat_code(script.source());
    system(&fx.db, vec![insert("a", "member", &[])]).unwrap();
    system(&fx.db, vec![insert("b", "member", &[])]).unwrap();
    let error = system(&fx.db, vec![insert("c", "member", &[])]).expect_err("no free seat");
    assert_eq!((error.code(), error.to_string().as_str()), ("seat_refused", "no free seat"), "{error:?}");
    // A guest takes no seat in this app's rule: the hook runs and passes it.
    system(&fx.db, vec![insert("g", "guest", &[])]).unwrap();
    let ids: Vec<String> = stored(&fx.db).into_iter().map(|row| row.0).collect();
    let mut want = vec![test_id("a"), test_id("b"), test_id("g")];
    want.sort();
    assert_eq!(ids, want);
    assert_eq!(script.calls(), 4);
}

#[test]
fn each_update_kind_is_checked_and_named() {
    let fx = with_two();
    system(&fx.db, vec![insert("d", "member", &[("disabled", Value::Bool(true))]), insert("g", "guest", &[]), insert("s", "member", &[])])
        .unwrap();
    // Live: a, b, g, s. The cap counts every live row but the target.
    let cap = Arc::new(AtomicUsize::new(10));
    let held = cap.clone();
    let script = SeatScript::new(
        move |input| {
            if input.seats.live >= held.load(Ordering::SeqCst) as u64 { Err(refuse("no free seat")) } else { Ok(()) }
        },
    );
    fx.db.attach_seat_code(script.source());
    for (op, kind) in [
        (update("d", &[("disabled", Value::Bool(false))]), SeatKind::Enable),
        (update("g", &[("role", text("member"))]), SeatKind::Role),
        (update("s", &[("superuser", Value::Bool(true))]), SeatKind::Superuser),
    ] {
        cap.store(3, Ordering::SeqCst);
        let before = stored(&fx.db);
        let error = system(&fx.db, vec![op.clone()]).expect_err("over the cap");
        assert_eq!(error.code(), "seat_refused", "{kind:?}: {error:?}");
        assert_eq!(stored(&fx.db), before, "{kind:?}: a refused update changes nothing");
        cap.store(10, Ordering::SeqCst);
        system(&fx.db, vec![op]).unwrap();
        let inputs = script.inputs();
        let last = inputs.last().unwrap();
        assert_eq!((last.kind, &last.actor), (kind, &SeatActor::System));
        assert!(last.old.is_some(), "{kind:?}: an update has its old row");
    }
    // A role change from a seat role to `guest` is a role change too: only the app knows which roles are seats.
    let calls = script.calls();
    system(&fx.db, vec![update("a", &[("role", text("guest"))])]).unwrap();
    assert_eq!(script.calls(), calls + 1);
    assert_eq!(script.inputs().last().unwrap().kind, SeatKind::Role);
}

#[test]
fn a_rename_a_disable_a_delete_and_a_lost_superuser_call_no_hook() {
    let fx = with_two();
    system(&fx.db, vec![update("b", &[("superuser", Value::Bool(true))])]).unwrap();
    let script = SeatScript::new(|_| Err(refuse("never")));
    fx.db.attach_seat_code(script.source());
    system(&fx.db, vec![update("a", &[("name", text("Alice")), ("email", text("a@x.test"))])]).unwrap();
    system(&fx.db, vec![update("b", &[("superuser", Value::Bool(false))])]).unwrap();
    system(&fx.db, vec![update("a", &[("disabled", Value::Bool(true))])]).unwrap();
    // A disabled row that changes its role takes no seat: it is not live after the op.
    system(&fx.db, vec![update("a", &[("role", text("admin"))])]).unwrap();
    system(&fx.db, vec![update("b", &[("deleted", Value::Bool(true))])]).unwrap();
    system(&fx.db, vec![Op::Delete { collection: users(), id: test_id("a").into() }]).unwrap();
    // An insert of a row that is not live takes no seat.
    system(&fx.db, vec![insert("x", "member", &[("disabled", Value::Bool(true))])]).unwrap();
    assert_eq!(script.calls(), 0);
}

#[test]
fn the_counts_leave_the_target_out_and_count_earlier_ops_of_the_batch() {
    let fx = open();
    system(
        &fx.db,
        vec![
            insert("a", "member", &[]),
            insert("b", "admin", &[("superuser", Value::Bool(true))]),
            insert("c", "member", &[("disabled", Value::Bool(true))]),
            insert("d", "guest", &[("deleted", Value::Bool(true))]),
            insert("e", "guest", &[]),
        ],
    )
    .unwrap();
    let script = SeatScript::new(|_| Ok(()));
    fx.db.attach_seat_code(script.source());
    // `f` is made by the first op of the batch, so `g` counts it.
    system(&fx.db, vec![insert("f", "member", &[]), insert("g", "member", &[])]).unwrap();
    let inputs = script.inputs();
    let counts = |live, superusers, roles: &[(&str, u64)]| SeatCounts {
        live,
        superusers,
        by_role: roles.iter().map(|(role, n)| ((*role).to_string(), *n)).collect(),
    };
    assert_eq!(inputs[0].seats, counts(3, 1, &[("admin", 1), ("guest", 1), ("member", 1)]));
    assert_eq!(inputs[1].seats, counts(4, 1, &[("admin", 1), ("guest", 1), ("member", 2)]));
    // The target of an update is left out: `b` changes its role, and the counts hold the others only.
    system(&fx.db, vec![update("b", &[("role", text("member"))])]).unwrap();
    let last = script.inputs().last().cloned().unwrap();
    assert_eq!(last.seats, counts(4, 0, &[("guest", 1), ("member", 3)]));
    assert_eq!(last.user.role, "member");
    assert_eq!(last.old.as_ref().map(|old| (old.role.as_str(), old.superuser)), Some(("admin", true)));
}

#[test]
fn no_attached_code_and_no_seat_hook_mean_no_check() {
    let fx = with_two();
    // No source: no check.
    system(&fx.db, vec![insert("c", "member", &[])]).unwrap();
    // A source with no server code: no check.
    fx.db.attach_seat_code(Arc::new(|| None));
    system(&fx.db, vec![insert("d", "member", &[])]).unwrap();
    // Server code with no seat hook (the default `seat_session`): no check.
    let code: Arc<dyn ferrobase_data::ServerCode> = Arc::new(NoServerCode);
    fx.db.attach_seat_code(Arc::new(move || Some(code.clone())));
    system(&fx.db, vec![insert("e", "member", &[])]).unwrap();
    assert_eq!(stored(&fx.db).len(), 5);
}

#[test]
fn a_seated_system_write_gives_its_kind_and_actor() {
    let fx = open();
    let script = SeatScript::new(|_| Ok(()));
    fx.db.attach_seat_code(script.source());
    for (name, kind, actor) in [
        ("i", SeatKind::Invite, SeatActor::User(UserId::from(test_id("admin")))),
        ("s", SeatKind::Setup, SeatActor::Cli),
        ("e", SeatKind::Seed, SeatActor::Package(PackageName::parse("demo").unwrap())),
    ] {
        let cause = SeatCause { kind, actor: actor.clone() };
        fx.db.system_write_seated(cause, |_| Ok(()), vec![insert(name, "member", &[("email", text("x@x.test"))])], |_| Ok(())).unwrap();
        let last = script.inputs().last().cloned().unwrap();
        assert_eq!((last.kind, last.actor), (kind, actor));
        assert_eq!(last.old, None);
        assert_eq!((last.user.id.as_str(), last.user.email.as_deref()), (test_id(name).as_str(), Some("x@x.test")));
    }
    // A system write with no cause: `create`, by the system.
    system(&fx.db, vec![insert("c", "member", &[])]).unwrap();
    let last = script.inputs().last().cloned().unwrap();
    assert_eq!((last.kind, last.actor), (SeatKind::Create, SeatActor::System));
}

#[test]
fn a_full_authority_write_over_the_cap_is_refused_and_under_it_passes() {
    let fx = with_two();
    let script = SeatScript::cap(2);
    fx.db.attach_seat_code(script.source());
    let error = fx.db.write_as(&Authority::Full, vec![insert("c", "member", &[])]).expect_err("over the cap");
    assert_eq!(error.code(), "seat_refused", "{error:?}");
    // Under the cap: the role change of `a` counts only `b`.
    fx.db.write_as(&Authority::Full, vec![update("a", &[("role", text("admin"))])]).unwrap();
    assert_eq!(stored(&fx.db).iter().find(|row| row.0 == test_id("a")).map(|row| row.1.clone()), Some("admin".to_string()));
    // Over the cap: with a cap of 1, the role change of `b` counts `a`.
    let script = SeatScript::cap(1);
    fx.db.attach_seat_code(script.source());
    let error = fx.db.write_as(&Authority::Full, vec![update("b", &[("role", text("admin"))])]).expect_err("over the cap");
    assert_eq!(error.code(), "seat_refused", "{error:?}");
    assert_eq!(stored(&fx.db).iter().find(|row| row.0 == test_id("b")).map(|row| row.1.clone()), Some("member".to_string()));
    // A client write of a user, with no session of its own, is checked the same way.
    let alice = ferrobase_data::test_user(test_id("a"), "member");
    let error = fx.db.write(&alice, vec![insert("d", "member", &[])]).expect_err("over the cap");
    assert_eq!(error.code(), "seat_refused", "{error:?}");
    assert_eq!(script.inputs().last().map(|input| input.actor.clone()), Some(SeatActor::User(UserId::from(test_id("a")))));
    assert_eq!(stored(&fx.db).len(), 2);
}

/// `seat_refused` is the app's decision, as `rejected` is: a keyed client write stores it, and the repeat reads it back
/// with its code and message and runs no hook.
#[test]
fn a_keyed_refusal_is_stored_and_read_back() {
    let fx = with_two();
    let script = SeatScript::cap(2);
    fx.db.attach_seat_code(script.source());
    let alice = ferrobase_data::test_user(test_id("a"), "member");
    let key = ferrobase_data::WriteKey::parse("0123456789abcdef").unwrap();
    let first = fx.db.write_keyed(&alice, &key, vec![insert("c", "member", &[])]).expect_err("over the cap");
    assert_eq!(first.code(), "seat_refused", "{first:?}");
    let again = fx.db.write_keyed(&alice, &key, vec![insert("c", "member", &[])]).expect_err("the stored refusal");
    assert!(matches!(again, WriteError::Stored { .. }), "{again:?}");
    assert_eq!((again.code(), again.to_string().as_str()), ("seat_refused", "no free seat"));
    assert_eq!(script.calls(), 1);
}

/// `seat_check_failed` can pass on a retry: it is not stored, and the repeat runs the check again.
#[test]
fn a_keyed_check_failure_is_not_stored() {
    let fx = with_two();
    let script = SeatScript::cap(10);
    script.set_busy(true);
    fx.db.attach_seat_code(script.source());
    let alice = ferrobase_data::test_user(test_id("a"), "member");
    let key = ferrobase_data::WriteKey::parse("0123456789abcdef").unwrap();
    let first = fx.db.write_keyed(&alice, &key, vec![insert("c", "member", &[])]).expect_err("no runtime");
    assert_eq!(first.code(), "seat_check_failed", "{first:?}");
    script.set_busy(false);
    fx.db.write_keyed(&alice, &key, vec![insert("c", "member", &[])]).unwrap();
    assert_eq!(script.calls(), 1);
}

#[test]
fn a_write_with_its_own_session_checks_on_that_session() {
    let fx = with_two();
    // No source is attached: the session of the write serves the seat hook.
    let script = SeatScript::cap(2);
    let error = fx
        .db
        .write_keyed_with(&Authority::Full, origin(), None, vec![insert("c", "member", &[])], Some(script.session_box()))
        .expect_err("over the cap");
    assert_eq!(error.code(), "seat_refused", "{error:?}");
    assert_eq!(script.calls(), 1);
    assert_eq!(stored(&fx.db).len(), 2);
}

/// Server code whose `seat_session` counts its calls: the source of a test that a write with its own session asks for no
/// second session.
struct CountedSeat {
    script: Arc<SeatScript>,
    asked: AtomicUsize,
}

impl ferrobase_data::ServerCode for CountedSeat {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, ferrobase_data::Busy> {
        Ok(None)
    }

    fn guard(&self, _: &mut dyn HookSession, _: &User, _: &ferrobase_data::Origin, _: &[Op], _: &[Option<Row>]) -> Result<(), WriteError> {
        Ok(())
    }

    fn seat_session(&self) -> Result<Option<Box<dyn HookSession>>, ferrobase_data::Busy> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Ok(Some(self.script.session_box()))
    }
}

#[test]
fn a_write_with_its_own_session_takes_no_seat_session() {
    let fx = with_two();
    let script = SeatScript::cap(3);
    let code = Arc::new(CountedSeat { script: script.clone(), asked: AtomicUsize::new(0) });
    let source = code.clone();
    fx.db.attach_seat_code(Arc::new(move || Some(source.clone() as Arc<dyn ferrobase_data::ServerCode>)));
    // The write's own session has the seat hook: the check runs on it, and the attached source is never asked.
    fx.db.write_keyed_with(&Authority::Full, origin(), None, vec![insert("c", "member", &[])], Some(script.session_box())).unwrap();
    let error = fx
        .db
        .write_keyed_with(&Authority::Full, origin(), None, vec![insert("d", "member", &[])], Some(script.session_box()))
        .expect_err("over the cap");
    assert_eq!(error.code(), "seat_refused", "{error:?}");
    assert_eq!(script.calls(), 2, "each write ran the seat hook on its own session");
    assert_eq!(code.asked.load(Ordering::SeqCst), 0, "a write with its own session asks for no seat session");
    // A write with no session of its own takes one from the source.
    fx.db.write_as(&Authority::Full, vec![insert("g", "guest", &[])]).unwrap();
    assert_eq!(code.asked.load(Ordering::SeqCst), 1);
}

#[test]
fn a_package_write_for_a_user_over_the_cap_is_refused() {
    let fx = with_two();
    // The role change of `a` counts `b`: a cap of 1 refuses it.
    let script = SeatScript::cap(1);
    fx.db.attach_seat_code(script.source());
    let access = Arc::new(PackageAccess::new([(PackageName::parse("demo").unwrap(), Default::default())].into()));
    let scope = PackageScope { package: PackageName::parse("demo").unwrap(), private_tables: BTreeSet::new(), access };
    let package = PackageDb::new(fx.db.clone(), scope);
    let user = User::server(UserId::from(test_id("a")), "member".into());
    let ops = vec![update("a", &[("role", text("admin"))])];
    let error = package.write_for_user(&user, (origin(), None), ops, (&NoServerCode, WriteClaim::new())).expect_err("over the cap");
    assert_eq!(error.code(), "seat_refused", "{error:?}");
    assert_eq!(script.calls(), 1);
    assert_eq!(stored(&fx.db).iter().map(|row| row.1.as_str()).collect::<Vec<_>>(), vec!["member", "member"]);
}

/// A `before` hook of `notes` that writes `users` through its `db`, with full authority: the reply of the write.
fn writing_hook(replies: Arc<Mutex<Vec<TxReply>>>) -> Script {
    Arc::new(move |call: &HookCall, tx: &mut dyn TxServer, session: &mut dyn HookSession, _| {
        let request = TxRequest::Write { records: true, authority: Authority::Full, ops: vec![update("a", &[("role", text("admin"))])] };
        replies.lock().unwrap().push(tx.serve(request, session));
        Ok(scripted::record_of(call).map_or(HookReply::Done, HookReply::Record))
    })
}

#[test]
fn a_hook_write_over_the_cap_is_refused_on_the_hook_session() {
    let fx = with_two();
    let replies = Arc::new(Mutex::new(Vec::new()));
    let seat_calls = Arc::new(AtomicUsize::new(0));
    let counted = seat_calls.clone();
    let seat: Script = Arc::new(move |call: &HookCall, _: &mut dyn TxServer, _: &mut dyn HookSession, _| {
        assert_eq!(call.kind, HookKind::Seat);
        counted.fetch_add(1, Ordering::SeqCst);
        Err(refuse("no free seat"))
    });
    let table = HookTable { before: [((notes(), Operation::Create), vec![0])].into(), seat: vec![1], ..HookTable::default() };
    let (session, _) = Scripted::boxed(table, vec![writing_hook(replies.clone()), seat]);
    let note = Op::Insert { collection: notes(), row: row(&[("id", text(&test_id("n1"))), ("title", text("t"))]) };
    fx.db.write_keyed_with(&Authority::Full, origin(), None, vec![note], Some(session)).unwrap();
    let replies = replies.lock().unwrap().clone();
    match replies.as_slice() {
        [TxReply::Failed(error)] => assert_eq!((error.code, error.message.as_str()), ("seat_refused", "no free seat")),
        other => panic!("the nested write was not refused: {other:?}"),
    }
    assert_eq!(seat_calls.load(Ordering::SeqCst), 1);
    // The hook caught the refusal and went on: the note commits, the role does not change.
    assert_eq!(stored(&fx.db).iter().map(|row| row.1.as_str()).collect::<Vec<_>>(), vec!["member", "member"]);
    let notes: i64 = fx.db.with_writer(|conn| conn.query_row("SELECT count(*) FROM demo_notes", [], |r| r.get(0)).unwrap()).unwrap();
    assert_eq!(notes, 1);
}

#[test]
fn a_raw_sql_role_change_is_not_checked() {
    let fx = with_two();
    let script = SeatScript::new(|_| Err(refuse("never")));
    fx.db.attach_seat_code(script.source());
    // The reviewed exception (spec 1c 5.5): raw SQL runs no record check, the seat check neither.
    fx.db.with_writer(|conn| conn.execute("UPDATE users SET role = 'admin'", []).unwrap()).unwrap();
    assert_eq!(script.calls(), 0);
    assert!(stored(&fx.db).iter().all(|row| row.1 == "admin"));
}

/// A mapped stack as a seat rule's throw gives it: a header line with the message, then the frames.
const THROWN_STACK: &str = "Error: boom a@x.test\n    at seatRule (rules.ts:3:9)\n    at <anonymous>";

#[test]
fn each_failure_of_the_hook_refuses_the_write() {
    let long = "x".repeat(10_000);
    let cases: Vec<(&str, HookError, &str)> = vec![
        ("rejected", refuse("the plan has 2 seats"), "seat_refused"),
        ("threw", HookError::Threw { message: "boom a@x.test".into(), stack: THROWN_STACK.into() }, "seat_check_failed"),
        ("failed", HookError::Failed("boom".into()), "seat_check_failed"),
        ("timeout", HookError::Timeout(ferrobase_data::TimeoutKind::Wall), "seat_check_failed"),
        ("cpu", HookError::Timeout(ferrobase_data::TimeoutKind::Cpu), "seat_check_failed"),
        ("out of memory", HookError::OutOfMemory, "seat_check_failed"),
        ("denied", HookError::Denied, "seat_check_failed"),
    ];
    for (name, answer, code) in cases {
        let fx = with_two();
        let before = (stored(&fx.db), audit_and_seq(&fx.db));
        let script = SeatScript::new(move |_| Err(answer.clone()));
        fx.db.attach_seat_code(script.source());
        let (log, result) = ferrobase_testlog::capture(|| system(&fx.db, vec![insert("c", "member", &[("email", text("c@x.test"))])]));
        let error = result.expect_err(name);
        assert_eq!(error.code(), code, "{name}: {error:?}");
        if code == "seat_refused" {
            assert_eq!(error.to_string(), "the plan has 2 seats");
        }
        // Nothing of the write is stored: no row, no row of `also`, no commit number.
        assert_eq!((stored(&fx.db), audit_and_seq(&fx.db)), before, "{name}");
        let failures: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("seat_check_failed")).collect();
        if code == "seat_check_failed" {
            assert_eq!(failures.len(), 1, "{name}: one error line: {failures:?}");
            assert_eq!(failures[0].level, tracing::Level::ERROR);
            assert_eq!(failures[0].field("kind"), Some("create"));
            // A throw keeps its stack frames on the line, so that the line that failed can be found; the message (and a
            // stack line that is not a frame, which can repeat it) stays out.
            let stack = if name == "threw" { Some("    at seatRule (rules.ts:3:9)\n    at <anonymous>") } else { None };
            assert_eq!(failures[0].field("stack"), stack, "{name}: {failures:?}");
            assert!(!format!("{:?}", failures[0].fields).contains("boom"), "{name}: the thrown message is in the log");
        } else {
            assert!(failures.is_empty(), "{name}: {failures:?}");
        }
        // No email address in any line of the log of the write.
        for event in &log.events {
            let line = format!("{} {:?}", event.message, event.fields);
            assert!(!line.contains("@x.test"), "{name}: an email address is in the log: {line}");
        }
    }
    // The app's message is capped as a stored refusal.
    let fx = with_two();
    let script = SeatScript::new(move |_| Err(refuse(&long)));
    fx.db.attach_seat_code(script.source());
    let error = system(&fx.db, vec![insert("c", "member", &[])]).expect_err("refused");
    assert_eq!(error.to_string().len(), 8 * 1024);
}

#[test]
fn a_panic_of_the_session_refuses_the_write() {
    let fx = with_two();
    let script = SeatScript::new(|_| panic!("the seat session panicked"));
    fx.db.attach_seat_code(script.source());
    let (log, result) = ferrobase_testlog::capture(|| system(&fx.db, vec![insert("c", "member", &[])]));
    let error = result.expect_err("a panic fails closed");
    assert_eq!(error.code(), "seat_check_failed", "{error:?}");
    assert_one_failure(&log, &["create"]);
    assert_eq!(stored(&fx.db).len(), 2);
    // The writer goes on.
    system(&fx.db, vec![update("a", &[("name", text("Alice"))])]).unwrap();
}

/// The `seat_check_failed` lines of `log`: exactly one ERROR line for each kind of `kinds`, in order.
fn assert_one_failure(log: &ferrobase_testlog::Captured, kinds: &[&str]) {
    let failures: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("seat_check_failed")).collect();
    let got: Vec<_> = failures.iter().map(|event| (event.level, event.field("kind"))).collect();
    let want: Vec<_> = kinds.iter().map(|kind| (tracing::Level::ERROR, Some(*kind))).collect();
    assert_eq!(got, want, "{failures:?}");
}

#[test]
fn busy_refuses_a_seat_and_passes_a_rename() {
    let fx = with_two();
    let script = SeatScript::cap(10);
    script.set_busy(true);
    fx.db.attach_seat_code(script.source());
    let before = (stored(&fx.db), audit_and_seq(&fx.db));
    let (log, (insert_error, role_error)) = ferrobase_testlog::capture(|| {
        let insert_error = system(&fx.db, vec![insert("c", "member", &[])]).expect_err("no runtime");
        let role_error = fx.db.write_as(&Authority::Full, vec![update("a", &[("role", text("admin"))])]).expect_err("no runtime");
        (insert_error, role_error)
    });
    assert_eq!(insert_error.code(), "seat_check_failed", "{insert_error:?}");
    assert_eq!(role_error.code(), "seat_check_failed", "{role_error:?}");
    assert_one_failure(&log, &["create", "role"]);
    assert_eq!((stored(&fx.db), audit_and_seq(&fx.db)), before);
    // An op that grants no seat needs no runtime, and logs no failure.
    let (log, renamed) = ferrobase_testlog::capture(|| system(&fx.db, vec![update("a", &[("name", text("Alice"))])]));
    renamed.unwrap();
    assert_one_failure(&log, &[]);
    assert_eq!(script.calls(), 0);
}

/// Server code whose `seat_session` panics.
struct PanicsCode;

impl ferrobase_data::ServerCode for PanicsCode {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, ferrobase_data::Busy> {
        Ok(None)
    }

    fn guard(&self, _: &mut dyn HookSession, _: &User, _: &ferrobase_data::Origin, _: &[Op], _: &[Option<Row>]) -> Result<(), WriteError> {
        Ok(())
    }

    fn seat_session(&self) -> Result<Option<Box<dyn HookSession>>, ferrobase_data::Busy> {
        panic!("the server code panicked when it gave a seat session")
    }
}

/// A panic of the server code when the seat session is taken fails closed with one line that has the kind, and only
/// for an op that grants a seat.
#[test]
fn a_panic_when_the_seat_session_is_taken_logs_once_with_the_kind() {
    let fx = with_two();
    let code: Arc<dyn ferrobase_data::ServerCode> = Arc::new(PanicsCode);
    fx.db.attach_seat_code(Arc::new(move || Some(code.clone())));
    let (log, result) = ferrobase_testlog::capture(|| system(&fx.db, vec![insert("c", "member", &[])]));
    let error = result.expect_err("a panic fails closed");
    assert_eq!(error.code(), "seat_check_failed", "{error:?}");
    assert_one_failure(&log, &["create"]);
    let cause = log.events.iter().find(|event| event.field("event") == Some("seat_check_failed")).and_then(|event| event.field("cause"));
    assert!(cause.is_some_and(|cause| cause.contains("panicked")), "{cause:?}");
    assert_eq!(stored(&fx.db).len(), 2);
    let (log, renamed) = ferrobase_testlog::capture(|| system(&fx.db, vec![update("a", &[("name", text("Alice"))])]));
    renamed.unwrap();
    assert_one_failure(&log, &[]);
}

/// A write of an explicit transaction is checked on the session of the transaction; a refused write leaves no row.
#[test]
fn an_explicit_transaction_write_over_the_cap_is_refused() {
    let fx = with_two();
    let script = SeatScript::cap(2);
    let tx = crate::scripted::full_transaction(&fx.db, origin(), script.session_box()).unwrap();
    let reply = tx.request(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![insert("c", "member", &[])] });
    match reply {
        TxReply::Failed(error) => assert_eq!((error.code, error.message.as_str()), ("seat_refused", "no free seat")),
        other => panic!("the write was not refused: {other:?}"),
    }
    // The refusal is a decision: the transaction goes on, and its commit has no row of the refused write.
    let guest = tx.request(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![insert("g", "guest", &[])] });
    assert!(matches!(guest, TxReply::Written(_)), "{guest:?}");
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(script.calls(), 2);
    let ids: BTreeSet<String> = stored(&fx.db).into_iter().map(|row| row.0).collect();
    assert_eq!(ids, ["a", "b", "g"].iter().map(|name| test_id(name)).collect());
}

/// The seat hooks of one op share one deadline: when the first hook uses it up, the next is not called, and the write is
/// refused with `seat_check_failed`.
#[test]
fn a_seat_deadline_used_up_before_a_call_fails_closed() {
    let (fx, timer) = open_timed();
    system(&fx.db, vec![insert("a", "member", &[])]).unwrap();
    let second = Arc::new(AtomicUsize::new(0));
    let counted = second.clone();
    let held = timer.clone();
    let slow: Script = Arc::new(move |_: &HookCall, _: &mut dyn TxServer, _: &mut dyn HookSession, _| {
        held.advance(std::time::Duration::from_secs(3600));
        Ok(HookReply::Done)
    });
    let next: Script = Arc::new(move |_: &HookCall, _: &mut dyn TxServer, _: &mut dyn HookSession, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(HookReply::Done)
    });
    let (session, _) = Scripted::boxed(HookTable { seat: vec![0, 1], ..HookTable::default() }, vec![slow, next]);
    let (log, result) = ferrobase_testlog::capture(|| {
        fx.db.write_keyed_with(&Authority::Full, origin(), None, vec![insert("c", "member", &[])], Some(session))
    });
    let error = result.expect_err("the deadline passed");
    assert_eq!(error.code(), "seat_check_failed", "{error:?}");
    assert_eq!(second.load(Ordering::SeqCst), 0);
    assert_one_failure(&log, &["create"]);
    assert_eq!(stored(&fx.db).len(), 1);
}

#[test]
fn a_failed_count_refuses_the_write() {
    let fx = open_with(CORE_NO_DELETED);
    let script = SeatScript::new(|_| Ok(()));
    fx.db.attach_seat_code(script.source());
    let error = system(&fx.db, vec![insert("c", "member", &[])]).expect_err("no count");
    assert_eq!(error.code(), "seat_check_failed", "{error:?}");
    assert_eq!(script.calls(), 0);
}

#[test]
fn the_seat_hook_is_pure() {
    let fx = with_two();
    let replies = Arc::new(Mutex::new(Vec::new()));
    let held = replies.clone();
    let seat: Script = Arc::new(move |call: &HookCall, tx: &mut dyn TxServer, session: &mut dyn HookSession, _| {
        let requests = vec![
            TxRequest::Get { authority: Authority::Full, collection: users(), id: test_id("a").into(), fields: None, memory_bytes: None },
            TxRequest::Write { records: true, authority: Authority::Full, ops: vec![update("a", &[("role", text("admin"))])] },
            TxRequest::Sql { text: "UPDATE users SET role = ?".into(), params: vec![SqlValue::Text("admin".into())], scope: None },
        ];
        for request in requests {
            let reply = tx.serve(request, session);
            held.lock().unwrap().push(reply);
        }
        // The answer is ignored: the hook cannot change the record.
        let SeatInputCall(input) = SeatInputCall::of(call);
        let mut changed = row(&[("id", text(&input.user.id)), ("role", text("admin")), ("superuser", Value::Bool(true))]);
        changed.insert("name".into(), text("changed"));
        Ok(HookReply::Record(changed))
    });
    let table = HookTable { seat: vec![0], ..HookTable::default() };
    let (session, _) = Scripted::boxed(table, vec![seat]);
    fx.db.write_keyed_with(&Authority::Full, origin(), None, vec![insert("c", "member", &[])], Some(session)).unwrap();
    let replies = replies.lock().unwrap().clone();
    assert_eq!(replies.len(), 3);
    for reply in replies {
        match reply {
            TxReply::Failed(error) => assert_eq!(error.code, "unavailable_here"),
            other => panic!("a seat hook got an answer: {other:?}"),
        }
    }
    let want: BTreeSet<_> = ["a", "b", "c"].iter().map(|name| (test_id(name), "member".to_string(), false, false, false)).collect();
    assert_eq!(stored(&fx.db).into_iter().collect::<BTreeSet<_>>(), want);
}

/// The seat input of a call.
struct SeatInputCall(SeatInput);

impl SeatInputCall {
    fn of(call: &HookCall) -> SeatInputCall {
        match &call.input {
            ferrobase_data::HookInput::Seat(input) => SeatInputCall((**input).clone()),
            other => panic!("not a seat call: {other:?}"),
        }
    }
}

#[test]
fn parallel_inserts_never_pass_the_cap() {
    let fx = open();
    let script = SeatScript::cap(3);
    fx.db.attach_seat_code(script.source());
    let threads: Vec<_> = (0..8)
        .map(|n| {
            let db = fx.db.clone();
            ferrobase_spawn::spawn_thread(move || system(&db, vec![insert(&format!("u{n}"), "member", &[])]))
        })
        .collect();
    let results: Vec<Result<u64, WriteError>> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
    let passed = results.iter().filter(|result| result.is_ok()).count();
    assert_eq!(passed, 3, "{results:?}");
    assert!(results.iter().filter_map(|result| result.as_ref().err()).all(|error| error.code() == "seat_refused"), "{results:?}");
    assert_eq!(stored(&fx.db).len(), 3);
}
