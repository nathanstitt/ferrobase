//! The offboard write of a user delete (plan offboard, Task 2; D2, D3, F1-F6, F9, F11, C2, C3, C5, C6): the core reassign,
//! the two phases of package steps, the auth scope around them, the counts, the dry run and the rollback of a refused or
//! failed step.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use crate::scripted::{Script, Scripted};

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
};

use ferrobase_data::{
    ActorKind, AuditActor, AuditEntry, AuditReaders, AuditSet, AuthGuard, Authority, CollectionName, Commit, Database, HookCall,
    HookDeadline, HookError, HookInput, HookKind, HookReply, HookSession, HookTable, KvAnswer, KvOp, MAX_COUNT, OffboardCounts,
    OffboardError, OffboardInput, OffboardParties, OffboardPhase, OffboardPlan, OffboardReport, OffboardTarget, OffboardTx, OffboardUser,
    Op, Options, PackageAccess, PackageName, Peers, Row, RustStep, Schema, TimeoutKind, TxReply, TxRequest, TxServer, Value, WriteError,
    explain_denied, package_scope::PackageScope, test_id,
};

/// The private tables of auth and the guarded `users` columns: `role` and `deleted` are guarded, as in the auth crate.
const GUARD: AuthGuard = AuthGuard {
    private_tables: &["_credentials", "_changes", "_marks"],
    users_columns: &["role", "deleted", "email", "disabled", "superuser"],
    changes_table: "_changes",
    trigger_insert_tables: &[],
    marks_table: "_marks",
    triggers: &[],
    trigger_tables: &[],
    trigger_columns: &[],
};

const CORE: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "users": {
            "fields": {
                "name": { "type": "text", "required": true, "default": "" },
                "role": { "type": "text", "required": true, "default": "member" },
                "email": { "type": "text", "required": false },
                "deleted": { "type": "bool", "required": true, "default": false },
                "disabled": { "type": "bool", "required": true, "default": false },
                "superuser": { "type": "bool", "required": true, "default": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        }
    }
}"#;

/// `labels` sorts before `members`, so its rewrite runs before the unique clash of `members`.
const NOTES: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "labels": {
            "fields": {
                "owner": { "type": "relation", "target": "users", "onDelete": "restrict", "required": false, "offboard": "reassign" }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "members": {
            "fields": {
                "user": { "type": "relation", "target": "users", "onDelete": "restrict", "required": false, "offboard": "reassign" }
            },
            "indexes": [{ "fields": ["user"], "unique": true }],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "relation", "target": "users", "onDelete": "restrict", "required": false, "offboard": "reassign" }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRIVATE_DDL: &str = r#"
    CREATE TABLE "_credentials" ("user" TEXT NOT NULL, "value" TEXT NOT NULL) STRICT;
    CREATE TABLE "_changes" ("n" INTEGER PRIMARY KEY AUTOINCREMENT, "user" TEXT NOT NULL, "kind" TEXT NOT NULL) STRICT;
    CREATE TABLE "_marks" ("seq" INTEGER PRIMARY KEY NOT NULL, "session" TEXT NOT NULL, "actor" TEXT NOT NULL,
        "user" TEXT NOT NULL, "at" INTEGER NOT NULL) STRICT;
"#;

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn id(text: &str) -> String {
    test_id(text)
}

fn users() -> CollectionName {
    CollectionName::parse("users").unwrap()
}

fn notes(short: &str) -> CollectionName {
    CollectionName::parse(&format!("notes/{short}")).unwrap()
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

struct Fx {
    db: Database,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

/// The users `leaver`, `heir` and `other`; the notes `n1` and `n2` of `leaver` and `n3` of `other`; the member rows `m1`
/// of `leaver` and `m2` of `other`.
fn open() -> Fx {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&name("notes"), NOTES).unwrap()).unwrap();
    open_with(schema)
}

/// [`open`] with the core collection `audit`, which records `owner` of `notes/notes` and `user` of `notes/members`.
fn open_audited() -> Fx {
    let mut core: serde_json::Value = serde_json::from_str(CORE).unwrap();
    let audit: serde_json::Value = serde_json::from_str(&crate::audit_fixture::core_audit()).unwrap();
    core["collections"]["audit"] = audit["collections"]["audit"].clone();
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core.to_string()).unwrap();
    schema.merge(Schema::from_compiled(&name("notes"), NOTES).unwrap()).unwrap();
    let entry = |field: &str| AuditEntry { fields: vec![field.into()], redact: Vec::new(), parent: None, readers: AuditReaders::Rule };
    schema.set_audit(AuditSet::new([(notes("notes"), entry("owner")), (notes("members"), entry("user"))]));
    schema.validate().unwrap();
    open_with(schema)
}

/// [`open`] with `writes.maxChangeBytes` = `cap`.
fn open_capped(cap: u64) -> Fx {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&name("notes"), NOTES).unwrap()).unwrap();
    open_with_cap(schema, cap)
}

fn open_with(schema: Schema) -> Fx {
    open_with_cap(schema, Options::default().max_change_bytes)
}

fn open_with_cap(schema: Schema, cap: u64) -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let commits: Arc<Mutex<Vec<Arc<Commit>>>> = Arc::default();
    let seen = commits.clone();
    let options = Options {
        on_commit: Box::new(move |commit| seen.lock().unwrap().push(commit)),
        durability: ferrobase_data::Durability::Off,
        max_change_bytes: cap,
        ..Options::default()
    };
    let db = open_at(dir.path(), schema, options);
    let fx = Fx { db, commits, _dir: dir };
    let mut ops: Vec<Op> = ["leaver", "heir", "other"]
        .into_iter()
        .map(|user| Op::Insert { collection: users(), row: row(&[("id", text(&id(user)))]) })
        .collect();
    ops.extend([
        insert("notes", "n1", "owner", "leaver"),
        insert("notes", "n2", "owner", "leaver"),
        insert("notes", "n3", "owner", "other"),
        insert("members", "m1", "user", "leaver"),
        insert("members", "m2", "user", "other"),
    ]);
    fx.db.system_write(ops, |_| Ok(())).unwrap();
    fx
}

fn open_at(dir: &Path, schema: Schema, options: Options) -> Database {
    let db = Database::open(&dir.join("db"), schema.clone(), options).unwrap();
    let ddl = crate::support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(PRIVATE_DDL))).unwrap().unwrap();
    db.guard_auth(GUARD).unwrap();
    db
}

/// An insert of the row `row_id` of `notes/<short>` whose `field` points at `user`.
fn insert(short: &str, row_id: &str, field: &str, user: &str) -> Op {
    Op::Insert { collection: notes(short), row: row(&[("id", text(&id(row_id))), (field, text(&id(user)))]) }
}

impl Fx {
    /// The user that `field` of the row `row_id` of the table `table` points at, as a test id name.
    fn points_at(&self, table: &str, row_id: &str) -> String {
        let sql = match table {
            "notes_notes" => "SELECT owner FROM notes_notes WHERE id = ?1",
            "notes_members" => "SELECT user FROM notes_members WHERE id = ?1",
            "notes_labels" => "SELECT owner FROM notes_labels WHERE id = ?1",
            other => panic!("no statement for {other}"),
        };
        let row_id = id(row_id);
        let user: String = self.db.with_writer(move |conn| conn.query_row(sql, [row_id], |r| r.get(0))).unwrap().unwrap();
        ["leaver", "heir", "other"].into_iter().find(|name| id(name) == user).unwrap_or("?").to_string()
    }

    /// The role and the `deleted` mark of the user `user`.
    fn user_state(&self, user: &str) -> (String, bool) {
        let user = id(user);
        self.db
            .with_writer(move |conn| {
                conn.query_row("SELECT role, deleted FROM users WHERE id = ?1", [user], |r| Ok((r.get(0)?, r.get(1)?)))
            })
            .unwrap()
            .unwrap()
    }

    fn count(&self, sql: &'static str) -> i64 {
        self.db.with_writer(move |conn| conn.query_row(sql, [], |r| r.get(0))).unwrap().unwrap()
    }

    fn credentials(&self) -> i64 {
        self.db.auth_read(|conn| conn.query_row("SELECT count(*) FROM _credentials", [], |r| r.get(0))).unwrap()
    }

    fn commit_count(&self) -> usize {
        self.commits.lock().unwrap().len()
    }

    fn last_commit(&self) -> Arc<Commit> {
        self.commits.lock().unwrap().last().cloned().unwrap()
    }

    /// What a write must leave as it found: the rows, the users row, the private table, the commits and the number.
    fn snapshot(&self) -> (Vec<String>, (String, bool), i64, usize, u64) {
        let rows = [("notes_notes", "n1"), ("notes_notes", "n2"), ("notes_members", "m1")]
            .into_iter()
            .map(|(table, row_id)| self.points_at(table, row_id))
            .collect();
        (rows, self.user_state("leaver"), self.credentials(), self.commit_count(), self.db.seq().unwrap())
    }
}

/// The parties of a delete of `leaver`, with `to` as the new owner.
fn parties(to: Option<&str>) -> OffboardParties {
    OffboardParties {
        leaver: OffboardUser { id: id("leaver").into(), name: "Leaver".into(), email: None, username: None, role: "member".into() },
        to: to.map(|to| OffboardTarget { id: id(to).into(), name: to.into(), role: "member".into() }),
        actor: None,
        options: serde_json::Map::new(),
        dry_run: false,
        self_delete: false,
    }
}

/// The packages: `notes`; `a`, `b` and `c`, which require `notes`; `x`, which requires nothing.
fn access() -> Arc<PackageAccess> {
    let needs_notes = || Peers { required: BTreeSet::from([name("notes")]), optional: BTreeSet::new() };
    Arc::new(PackageAccess::new(BTreeMap::from([
        (name("notes"), Peers::default()),
        (name("a"), needs_notes()),
        (name("b"), needs_notes()),
        (name("c"), needs_notes()),
        (name("x"), Peers::default()),
    ])))
}

fn step_with(
    package: &str,
    phase: OffboardPhase,
    private: &[&str],
    work: impl FnOnce(&mut OffboardTx<'_>, &OffboardInput) -> Result<OffboardCounts, OffboardError> + Send + 'static,
) -> RustStep {
    let scope = PackageScope {
        package: name(package),
        private_tables: private.iter().map(|table| (*table).to_string()).collect(),
        access: access(),
    };
    RustStep { package: name(package), phase, scope: Arc::new(scope), run: Box::new(work) }
}

fn step(
    package: &str,
    work: impl FnOnce(&mut OffboardTx<'_>, &OffboardInput) -> Result<OffboardCounts, OffboardError> + Send + 'static,
) -> RustStep {
    step_with(package, OffboardPhase::Main, &[], work)
}

fn rust_plan(steps: Vec<RustStep>) -> OffboardPlan {
    OffboardPlan { session: None, rust: steps }
}

/// A plan with the JS session of package `c`: its main hook is `main`, and its `before` hook `before` when given.
fn js_plan(steps: Vec<RustStep>, main: Script, before: Option<Script>) -> (OffboardPlan, crate::scripted::Seen) {
    let mut table = HookTable { offboard: BTreeMap::from([(name("c"), 0)]), ..HookTable::default() };
    let mut scripts = vec![main];
    if let Some(before) = before {
        table.offboard_before.insert(name("c"), 1);
        scripts.push(before);
    }
    let (session, seen) = Scripted::boxed(table, scripts);
    (OffboardPlan { session: Some(session), rust: steps }, seen)
}

fn script(
    f: impl Fn(&HookCall, &mut dyn TxServer, &mut dyn HookSession, HookDeadline) -> Result<HookReply, HookError> + Send + Sync + 'static,
) -> Script {
    Arc::new(f)
}

fn js_fails(error: HookError) -> Script {
    script(move |_, _, _, _| Err(error.clone()))
}

fn js_counts(counts: OffboardCounts) -> Script {
    script(move |_, _, _, _| Ok(HookReply::Counts(counts.clone())))
}

fn counts(pairs: &[(&str, u64)]) -> OffboardCounts {
    pairs.iter().map(|(key, count)| ((*key).to_string(), *count)).collect()
}

/// The owner of the note `n1`, read by a Rust step.
fn owner_of_n1(tx: &mut OffboardTx<'_>) -> String {
    let n1 = id("n1");
    tx.read(move |conn| conn.query_row("SELECT owner FROM notes_notes WHERE id = ?1", [n1], |r| r.get(0))).unwrap()
}

fn offboard(fx: &Fx, parties: OffboardParties, plan: OffboardPlan, ops: Vec<Op>) -> Result<(Option<u64>, OffboardReport), WriteError> {
    fx.db.offboard_write(move |_| Ok(parties), plan, ops, |_, report| Ok(report.clone()))
}

/// The ops of the state change of the leaver: guarded columns, so they pass only in the auth scope.
fn state_change() -> Vec<Op> {
    let set = row(&[("role", text("guest")), ("deleted", Value::Bool(true))]);
    vec![Op::Update { collection: users(), id: id("leaver").into(), set }]
}

#[test]
fn transfer_rewrites_each_declared_field_and_counts_it() {
    let fx = open();
    let (seq, report) = offboard(&fx, parties(Some("heir")), OffboardPlan::default(), Vec::new()).unwrap();
    assert_eq!(fx.points_at("notes_notes", "n1"), "heir");
    assert_eq!(fx.points_at("notes_notes", "n2"), "heir");
    assert_eq!(fx.points_at("notes_notes", "n3"), "other");
    assert_eq!(fx.points_at("notes_members", "m1"), "heir");
    assert_eq!(fx.points_at("notes_members", "m2"), "other");
    // `notes/labels.owner` has no rewritten row, so no key.
    let expected = BTreeMap::from([("notes/notes.owner".to_string(), 2), ("notes/members.user".to_string(), 1)]);
    assert_eq!(report.reassigned, expected);
    assert!(report.packages.is_empty());
    let commit = fx.last_commit();
    assert_eq!(Some(commit.seq), seq);
    let changed: BTreeSet<(String, String)> = commit
        .changes
        .iter()
        .map(|change| {
            let new = change.new.as_ref().unwrap();
            let Some(Value::Text(row_id)) = new.get("id") else { panic!("no id") };
            (change.collection.to_string(), row_id.clone())
        })
        .collect();
    let expected: BTreeSet<(String, String)> = [("notes/notes", "n1"), ("notes/notes", "n2"), ("notes/members", "m1")]
        .into_iter()
        .map(|(collection, row_id)| (collection.to_string(), id(row_id)))
        .collect();
    assert_eq!(changed, expected);
}

#[test]
fn keep_rewrites_nothing() {
    let fx = open();
    let before = fx.snapshot();
    let (_, report) = offboard(&fx, parties(None), OffboardPlan::default(), Vec::new()).unwrap();
    assert_eq!(report, OffboardReport::default());
    assert_eq!(fx.snapshot(), before);
}

#[test]
fn a_unique_clash_aborts_with_conflict() {
    let fx = open();
    fx.db.system_write(vec![insert("members", "m3", "user", "heir"), insert("labels", "l1", "owner", "leaver")], |_| Ok(())).unwrap();
    let before = fx.snapshot();
    let error = offboard(&fx, parties(Some("heir")), OffboardPlan::default(), state_change()).unwrap_err();
    assert_eq!(error.code(), "conflict");
    assert_eq!(
        error,
        WriteError::ReassignConflict { field: "notes/members.user".into(), index: "ix_notes_members:user".into(), package: "notes".into() }
    );
    // The rewrite of `labels` ran before the clash, and rolled back with it.
    assert_eq!(fx.points_at("notes_labels", "l1"), "leaver");
    assert_eq!(fx.snapshot(), before);
}

#[test]
fn the_steps_run_in_package_name_order_after_the_reassign() {
    let fx = open();
    let order: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let record = |package: &'static str| {
        let order = order.clone();
        move |tx: &mut OffboardTx<'_>, _: &OffboardInput| {
            order.lock().unwrap().push((package.to_string(), owner_of_n1(tx)));
            Ok::<_, OffboardError>(OffboardCounts::new())
        }
    };
    let js_order = order.clone();
    let js = script(move |_, tx, session, _| {
        let find = TxRequest::Find {
            authority: Authority::Full,
            collection: notes("notes"),
            filter: None,
            order: Vec::new(),
            limit: None,
            expand: None,
            shape: ferrobase_data::ReadShape::default(),
        };
        let TxReply::Records(rows) = tx.serve(find, session) else { panic!("no records") };
        let n1 = rows.iter().find(|row| row.get("id") == Some(&text(&id("n1")))).unwrap();
        let Some(Value::Text(owner)) = n1.get("owner") else { panic!("no owner") };
        js_order.lock().unwrap().push(("c".into(), owner.clone()));
        Ok(HookReply::Done)
    });
    let (plan, seen) = js_plan(vec![step("b", record("b")), step("a", record("a"))], js, None);
    offboard(&fx, parties(Some("heir")), plan, Vec::new()).unwrap();
    let heir = id("heir");
    assert_eq!(*order.lock().unwrap(), [("a".into(), heir.clone()), ("b".into(), heir.clone()), ("c".into(), heir)]);
    // The JS call (ruling F3): kind `offboard`, the collection `users`, no operation, a CPU budget.
    let calls = seen.calls();
    assert_eq!(calls.len(), 1);
    let (call, deadline, _) = &calls[0];
    assert_eq!((call.kind, call.collection.clone(), call.operation), (HookKind::Offboard, users(), None));
    assert!(deadline.cpu.is_some());
}

#[test]
fn the_before_steps_run_before_the_reassign_and_the_main_steps_after_it() {
    let fx = open();
    let order: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let record = |label: &'static str| {
        let order = order.clone();
        move |tx: &mut OffboardTx<'_>, _: &OffboardInput| {
            order.lock().unwrap().push((label.to_string(), owner_of_n1(tx)));
            Ok::<_, OffboardError>(OffboardCounts::new())
        }
    };
    let phase_of = |order: Arc<Mutex<Vec<(String, String)>>>, label: &'static str| -> Script {
        script(move |call, _, _, _| {
            let HookInput::Offboard { phase, .. } = &call.input else { panic!("not an offboard call") };
            order.lock().unwrap().push((format!("{label}:{phase:?}"), String::new()));
            Ok(HookReply::Done)
        })
    };
    let steps = vec![
        step_with("b", OffboardPhase::Main, &[], record("b main")),
        step_with("b", OffboardPhase::Before, &[], record("b before")),
        step_with("a", OffboardPhase::Main, &[], record("a main")),
        step_with("a", OffboardPhase::Before, &[], record("a before")),
    ];
    let (plan, _) = js_plan(steps, phase_of(order.clone(), "c main"), Some(phase_of(order.clone(), "c before")));
    offboard(&fx, parties(Some("heir")), plan, Vec::new()).unwrap();
    let (leaver, heir) = (id("leaver"), id("heir"));
    let expected: Vec<(String, String)> = vec![
        ("a before".into(), leaver.clone()),
        ("b before".into(), leaver),
        ("c before:Before".into(), String::new()),
        ("a main".into(), heir.clone()),
        ("b main".into(), heir),
        ("c main:Main".into(), String::new()),
    ];
    assert_eq!(*order.lock().unwrap(), expected);
}

#[test]
fn a_step_sees_the_leaver_before_the_state_change() {
    let fx = open();
    let seen: Arc<Mutex<Option<(String, bool)>>> = Arc::default();
    let keep = seen.clone();
    let plan = rust_plan(vec![step("a", move |tx, input| {
        let leaver = input.user.id.to_string();
        let state =
            tx.read(move |conn| conn.query_row("SELECT role, deleted FROM users WHERE id = ?1", [leaver], |r| Ok((r.get(0)?, r.get(1)?))))?;
        *keep.lock().unwrap() = Some(state);
        Ok(OffboardCounts::new())
    })]);
    offboard(&fx, parties(None), plan, state_change()).unwrap();
    assert_eq!(*seen.lock().unwrap(), Some(("member".to_string(), false)));
    assert_eq!(fx.user_state("leaver"), ("guest".to_string(), true));
}

#[test]
fn a_step_runs_outside_the_auth_scope() {
    let fx = open();
    let before = fx.snapshot();
    // Each step ignores the refusal: the write still fails.
    let refusals: Arc<Mutex<Vec<String>>> = Arc::default();
    let keep = refusals.clone();
    let update = step("a", move |tx, input| {
        let leaver = input.user.id.to_string();
        let result = tx.read(move |conn| conn.execute("UPDATE users SET role = ?1 WHERE id = ?2", ["owner".to_string(), leaver]));
        keep.lock().unwrap().push(result.unwrap_err().to_string());
        Ok(OffboardCounts::new())
    });
    let error = offboard(&fx, parties(None), rust_plan(vec![update]), Vec::new()).unwrap_err();
    assert_eq!(error, WriteError::Offboard { package: name("a"), refusal: None });
    // The package layer lets `_credentials` pass (a private table of the step), so the refusal is the guard's.
    let keep = refusals.clone();
    let read = step_with("a", OffboardPhase::Main, &["_credentials"], move |tx, _| {
        let result = tx.read(|conn| conn.query_row("SELECT count(*) FROM _credentials", [], |r| r.get::<_, i64>(0)));
        keep.lock().unwrap().push(result.unwrap_err().to_string());
        Ok(OffboardCounts::new())
    });
    let error = offboard(&fx, parties(None), rust_plan(vec![read]), Vec::new()).unwrap_err();
    assert_eq!(error.code(), "offboard_failed");
    let refusals = refusals.lock().unwrap().clone();
    assert_eq!(refusals.len(), 2);
    assert!(refusals[0].contains("users.role"), "{}", refusals[0]);
    assert!(refusals[1].contains("_credentials"), "{}", refusals[1]);
    assert_eq!(fx.snapshot(), before);
}

#[test]
fn a_statement_prepared_in_the_scope_is_not_used_outside() {
    const SQL: &str = "UPDATE users SET role = ?1 WHERE id = ?2";
    let fx = open();
    let seen: Arc<Mutex<Option<Result<usize, WriteError>>>> = Arc::default();
    let keep = seen.clone();
    let plan = rust_plan(vec![step("a", move |tx, input| {
        let leaver = input.user.id.to_string();
        *keep.lock().unwrap() = Some(tx.execute_cached_for_tests(SQL, &[&"owner", &leaver]));
        Ok(OffboardCounts::new())
    })]);
    let first = move |tx: &rusqlite::Transaction<'_>| {
        tx.prepare_cached(SQL).and_then(|mut statement| statement.execute(["member".to_string(), id("leaver")])).unwrap();
        Ok(parties(None))
    };
    let error = fx.db.offboard_write(first, plan, Vec::new(), |_, _| Ok(())).unwrap_err();
    assert_eq!(error.code(), "offboard_failed");
    let result = seen.lock().unwrap().clone().unwrap();
    assert!(result.as_ref().is_err_and(|error| error.to_string().contains("users.role")), "{result:?}");
    assert_eq!(fx.user_state("leaver").0, "member");
}

#[test]
fn a_statement_prepared_outside_the_scope_is_not_used_in_it() {
    const SQL: &str = "INSERT INTO touch (id) VALUES (?1)";
    let fx = open();
    // An app trigger may change `users` outside the scope, and never in it (`guard::decide`).
    fx.db
        .with_writer(|conn| {
            conn.execute_batch(
                "CREATE TABLE touch (id TEXT); CREATE TRIGGER touch_user AFTER INSERT ON touch BEGIN UPDATE users SET name = 'touched' WHERE id = NEW.id; END",
            )
        })
        .unwrap()
        .unwrap();
    let outside: Arc<Mutex<Option<Result<usize, WriteError>>>> = Arc::default();
    let keep = outside.clone();
    let plan = rust_plan(vec![step("a", move |tx, _| {
        *keep.lock().unwrap() = Some(tx.execute_cached_for_tests(SQL, &[&id("other")]));
        Ok(OffboardCounts::new())
    })]);
    let inside: Arc<Mutex<Option<Result<usize, String>>>> = Arc::default();
    let keep = inside.clone();
    let also = move |tx: &rusqlite::Transaction<'_>, _: &OffboardReport| {
        let result = tx
            .prepare_cached(SQL)
            .and_then(|mut statement| statement.execute([id("leaver")]))
            .map_err(|error| explain_denied(error).to_string());
        *keep.lock().unwrap() = Some(result);
        Ok(())
    };
    fx.db.offboard_write(|_| Ok(parties(None)), plan, Vec::new(), also).unwrap();
    assert_eq!(outside.lock().unwrap().clone().unwrap(), Ok(1));
    let inside = inside.lock().unwrap().clone().unwrap();
    assert!(inside.as_ref().is_err_and(|error| error.contains("users")), "{inside:?}");
}

#[test]
fn a_statement_that_the_offboard_prepared_in_the_scope_is_not_used_by_a_later_command() {
    const SQL: &str = "UPDATE users SET role = ?1 WHERE id = ?2";
    let fx = open();
    // `also` runs in the scope, after the last flush in the batch: only the flush of the writer after the batch clears it.
    let also = |tx: &rusqlite::Transaction<'_>, _: &OffboardReport| {
        tx.prepare_cached(SQL)
            .and_then(|mut statement| statement.execute(["member".to_string(), id("leaver")]))
            .map_err(|e| WriteError::Storage(e.to_string()))?;
        Ok(())
    };
    fx.db.offboard_write(|_| Ok(parties(None)), OffboardPlan::default(), Vec::new(), also).unwrap();
    let later = fx
        .db
        .with_writer(|conn| {
            conn.prepare_cached(SQL)
                .and_then(|mut statement| statement.execute(["owner".to_string(), id("leaver")]))
                .map_err(|error| explain_denied(error).to_string())
        })
        .unwrap();
    assert!(later.as_ref().is_err_and(|error| error.contains("users.role")), "{later:?}");
    assert_eq!(fx.user_state("leaver").0, "member");
}

#[test]
fn a_statement_that_an_earlier_command_prepared_outside_the_scope_is_not_used_by_the_offboard() {
    // The text of `KvOp::Delete`: the key-value arm of the writer prepares it outside the scope and caches it. That arm
    // does not flush the cache and does not set the authorizer again after it (a `with_writer` closure sets it again,
    // and that expires each statement). Only the flush of the offboard arm before it enters the scope clears it.
    const SQL: &str = "DELETE FROM _kv WHERE package = ?1 AND key = ?2 RETURNING expires_at";
    let fx = open();
    // An app trigger may change `users` outside the scope, and never in it (`guard::decide`).
    fx.db
        .with_writer(|conn| {
            conn.execute_batch("CREATE TRIGGER kv_user AFTER DELETE ON _kv BEGIN UPDATE users SET name = 'touched' WHERE id = OLD.key; END")
        })
        .unwrap()
        .unwrap();
    let earlier = fx.db.kv(KvOp::Delete { package: "app".into(), key: id("other") }, None);
    assert_eq!(earlier.ok(), Some(KvAnswer::Deleted(false)));
    let inside: Arc<Mutex<Option<Result<usize, String>>>> = Arc::default();
    let keep = inside.clone();
    let first = move |tx: &rusqlite::Transaction<'_>| {
        let result = tx
            .prepare_cached(SQL)
            .and_then(|mut statement| {
                let rows = statement.query_map(["app".to_string(), id("leaver")], |_| Ok(()))?.count();
                Ok(rows)
            })
            .map_err(|error| explain_denied(error).to_string());
        *keep.lock().unwrap() = Some(result);
        Ok(parties(None))
    };
    fx.db.offboard_write(first, OffboardPlan::default(), Vec::new(), |_, _| Ok(())).unwrap();
    let inside = inside.lock().unwrap().clone().unwrap();
    assert!(inside.as_ref().is_err_and(|error| error.contains("users")), "{inside:?}");
}

#[test]
fn a_failed_write_of_a_step_leaves_none_of_its_ops() {
    let fx = open();
    let seen: Arc<Mutex<Option<String>>> = Arc::default();
    let keep = seen.clone();
    // The second insert takes the id of `n1`: a decided error, which the step ignores.
    let partial = step("a", move |tx, _| {
        let error = tx.write(vec![insert("notes", "n9", "owner", "heir"), insert("notes", "n1", "owner", "heir")]).unwrap_err();
        *keep.lock().unwrap() = Some(error.code().to_string());
        Ok(OffboardCounts::new())
    });
    let (seq, _) = offboard(&fx, parties(Some("heir")), rust_plan(vec![partial]), Vec::new()).unwrap();
    assert_eq!(seen.lock().unwrap().as_deref(), Some("conflict"));
    assert_eq!(fx.count("SELECT count(*) FROM notes_notes"), 3);
    let commit = fx.last_commit();
    assert_eq!(Some(commit.seq), seq);
    let n9 = text(&id("n9"));
    assert!(commit.changes.iter().all(|change| change.new.as_ref().and_then(|new| new.get("id")) != Some(&n9)), "{commit:?}");
}

/// A write whose ops change the leaver, whose `also` writes `_credentials` and sets `ran`.
fn full_write(fx: &Fx, plan: OffboardPlan) -> (Result<(Option<u64>, ()), WriteError>, bool) {
    let ran = Arc::new(Mutex::new(false));
    let keep = ran.clone();
    let also = move |tx: &rusqlite::Transaction<'_>, _: &OffboardReport| {
        tx.execute("INSERT INTO _credentials (user, value) VALUES ('u', 'v')", []).map_err(|e| WriteError::Storage(e.to_string()))?;
        *keep.lock().unwrap() = true;
        Ok(())
    };
    let result = fx.db.offboard_write(|_| Ok(parties(Some("heir"))), plan, state_change(), also);
    let ran = *ran.lock().unwrap();
    (result, ran)
}

#[test]
fn a_refusal_rolls_everything_back() {
    let fx = open();
    let before = fx.snapshot();
    let refuse = step("a", |tx, _| {
        tx.write(vec![insert("notes", "n9", "owner", "heir")])?;
        Err(OffboardError::Refused { code: "keep_it".into(), message: "the rows stay".into() })
    });
    let (result, ran) = full_write(&fx, rust_plan(vec![refuse]));
    let error = result.unwrap_err();
    assert_eq!(error, WriteError::Offboard { package: name("a"), refusal: Some(("keep_it".into(), "the rows stay".into())) });
    assert_eq!((error.code(), error.reason()), ("offboard_refused", Some("keep_it")));
    assert!(!ran);
    assert_eq!(fx.snapshot(), before);
    assert_eq!(fx.count("SELECT count(*) FROM notes_notes"), 3);
    // A JS rejection is a refusal too.
    let rejected = HookError::Rejected { reason: "keep_it".into(), message: "no".into(), field: None };
    let (plan, _) = js_plan(Vec::new(), js_fails(rejected), None);
    let (result, ran) = full_write(&fx, plan);
    assert_eq!(result.unwrap_err(), WriteError::Offboard { package: name("c"), refusal: Some(("keep_it".into(), "no".into())) });
    assert!(!ran);
    assert_eq!(fx.snapshot(), before);
}

#[test]
fn a_failure_rolls_everything_back() {
    let fx = open();
    let before = fx.snapshot();
    let fail = step("a", |_, _| Err(OffboardError::Failed("secret-cause-rust".into())));
    let (result, ran) = full_write(&fx, rust_plan(vec![fail]));
    let error = result.unwrap_err();
    assert_eq!(error, WriteError::Offboard { package: name("a"), refusal: None });
    assert_eq!(error.code(), "offboard_failed");
    assert!(!error.to_string().contains("secret"), "{error}");
    assert!(!ran);
    assert_eq!(fx.snapshot(), before);
    for failure in
        [HookError::Timeout(TimeoutKind::Wall), HookError::Threw { message: "secret-cause-js".into(), stack: "at secret (x.js:1)".into() }]
    {
        let (plan, _) = js_plan(Vec::new(), js_fails(failure.clone()), None);
        let (result, ran) = full_write(&fx, plan);
        let error = result.unwrap_err();
        assert_eq!(error, WriteError::Offboard { package: name("c"), refusal: None }, "{failure:?}");
        assert!(!error.to_string().contains("secret"), "{error}");
        assert!(!ran);
        assert_eq!(fx.snapshot(), before);
    }
}

/// The update of the title of `n1` to 8,192 bytes: over a cap of 4,096 changed bytes.
fn big_title() -> Op {
    let set = row(&[("title", text(&"x".repeat(8_192)))]);
    Op::Update { collection: notes("notes"), id: id("n1").into(), set }
}

/// Ruling 26 (G226): a step whose write goes over `writes.maxChangeBytes` fails the delete with `write_too_large`, not
/// `offboard_failed`: when the step gives the error back, and when it ignores it.
#[test]
fn a_step_over_the_change_cap_gives_write_too_large() {
    let fx = open_capped(4_096);
    let before = fx.snapshot();
    let gives_back = step("a", |tx, _| {
        tx.write(vec![big_title()]).map_err(OffboardError::from)?;
        Ok(OffboardCounts::new())
    });
    let ignores = step("a", |tx, _| {
        let _ = tx.write(vec![big_title()]);
        Ok(counts(&[("moved", 1)]))
    });
    for (variant, plan) in [("gives back", rust_plan(vec![gives_back])), ("ignores", rust_plan(vec![ignores]))] {
        let (result, ran) = full_write(&fx, plan);
        let error = result.unwrap_err();
        assert!(matches!(error, WriteError::TooLarge { .. }), "{variant}: {error:?}");
        assert_eq!(error.code(), "write_too_large", "{variant}");
        assert!(!ran, "{variant}");
        assert_eq!(fx.snapshot(), before, "{variant}");
    }
}

/// Ruling 26 (G226): a JS offboard hook whose write goes over `writes.maxChangeBytes` fails the delete with
/// `write_too_large`: when the hook ignores the failed write, and when it throws after it.
#[test]
fn a_js_step_over_the_change_cap_gives_write_too_large() {
    let fx = open_capped(4_096);
    let before = fx.snapshot();
    let write = |tx: &mut dyn TxServer, session: &mut dyn HookSession| {
        let request = TxRequest::Write { authority: Authority::Full, ops: vec![big_title()], records: false };
        tx.serve(request, session)
    };
    let ignores = script(move |_, tx, session, _| {
        let reply = write(tx, session);
        assert!(matches!(reply, TxReply::Failed(_)), "{reply:?}");
        Ok(HookReply::Done)
    });
    let throws = script(move |_, tx, session, _| {
        write(tx, session);
        Err(HookError::Threw { message: "the write failed".into(), stack: String::new() })
    });
    for (variant, main) in [("ignores", ignores), ("throws", throws)] {
        let (plan, _) = js_plan(Vec::new(), main, None);
        let (result, ran) = full_write(&fx, plan);
        let error = result.unwrap_err();
        assert!(matches!(error, WriteError::TooLarge { .. }), "{variant}: {error:?}");
        assert_eq!(error.code(), "write_too_large", "{variant}");
        assert!(!ran, "{variant}");
        assert_eq!(fx.snapshot(), before, "{variant}");
    }
}

#[test]
fn offboard_tx_writes_only_addressable_collections() {
    let fx = open();
    let before = fx.snapshot();
    let refused: Arc<Mutex<Option<String>>> = Arc::default();
    let keep = refused.clone();
    // `x` cannot address `notes`; the step ignores the refusal, and the write still fails.
    let stray = step("x", move |tx, _| {
        let error = tx.write(vec![insert("notes", "n9", "owner", "heir")]).unwrap_err();
        *keep.lock().unwrap() = Some(error.code().to_string());
        Ok(OffboardCounts::new())
    });
    let error = offboard(&fx, parties(None), rust_plan(vec![stray]), Vec::new()).unwrap_err();
    assert_eq!(error, WriteError::Offboard { package: name("x"), refusal: None });
    assert_eq!(refused.lock().unwrap().as_deref(), Some("package_scope"));
    assert_eq!(fx.snapshot(), before);
    // The positive control: `a` requires `notes`.
    let peer = step("a", |tx, _| {
        tx.write(vec![insert("notes", "n9", "owner", "heir")])?;
        Ok(OffboardCounts::new())
    });
    offboard(&fx, parties(None), rust_plan(vec![peer]), Vec::new()).unwrap();
    assert_eq!(fx.count("SELECT count(*) FROM notes_notes"), 4);
}

#[test]
fn the_ops_and_also_run_in_the_scope_after_the_steps() {
    let fx = open();
    let add = step("a", |tx, _| {
        tx.write(vec![insert("notes", "n9", "owner", "heir")])?;
        Ok(OffboardCounts::new())
    });
    let also = |tx: &rusqlite::Transaction<'_>, report: &OffboardReport| {
        tx.execute("INSERT INTO _credentials (user, value) VALUES ('u', 'v')", []).map_err(|e| WriteError::Storage(e.to_string()))?;
        let notes: i64 =
            tx.query_row("SELECT count(*) FROM notes_notes", [], |r| r.get(0)).map_err(|e| WriteError::Storage(e.to_string()))?;
        Ok((notes, report.clone()))
    };
    let (seq, (notes, report)) = fx.db.offboard_write(|_| Ok(parties(Some("heir"))), rust_plan(vec![add]), state_change(), also).unwrap();
    assert!(seq.is_some());
    assert_eq!(notes, 4);
    assert_eq!(report.reassigned.get("notes/notes.owner"), Some(&2));
    assert_eq!(fx.user_state("leaver"), ("guest".to_string(), true));
    assert_eq!(fx.credentials(), 1);
}

#[test]
fn a_dry_run_returns_the_counts_and_changes_nothing() {
    let fx = open();
    let before = fx.snapshot();
    let add = step("a", |tx, _| {
        tx.write(vec![insert("notes", "n9", "owner", "heir")])?;
        Ok(counts(&[("moved", 1)]))
    });
    let (plan, _) = js_plan(vec![add], js_counts(counts(&[("closed", 2)])), None);
    let dry = OffboardParties { dry_run: true, ..parties(Some("heir")) };
    let also = |tx: &rusqlite::Transaction<'_>, report: &OffboardReport| {
        tx.execute("INSERT INTO _credentials (user, value) VALUES ('u', 'v')", []).map_err(|e| WriteError::Storage(e.to_string()))?;
        Ok(report.clone())
    };
    let (seq, report) = fx.db.offboard_write(move |_| Ok(dry), plan, state_change(), also).unwrap();
    assert_eq!(seq, None);
    let expected = BTreeMap::from([("notes/notes.owner".to_string(), 2), ("notes/members.user".to_string(), 1)]);
    assert_eq!(report.reassigned, expected);
    assert_eq!(report.packages, BTreeMap::from([(name("a"), counts(&[("moved", 1)])), (name("c"), counts(&[("closed", 2)]))]));
    assert_eq!(fx.snapshot(), before);
    assert_eq!(fx.count("SELECT count(*) FROM notes_notes"), 3);
    // The writer still commits the next write with the next number.
    let (seq, _) = offboard(&fx, parties(Some("heir")), OffboardPlan::default(), Vec::new()).unwrap();
    assert_eq!(seq, Some(before.4 + 1));
}

/// The `(op, collection, record, actor_kind)` of each audit row; of the commit `seq` only when given.
fn audit_rows(fx: &Fx, seq: Option<u64>) -> BTreeSet<(String, String, String, String)> {
    let seq = seq.map(|seq| i64::try_from(seq).unwrap());
    fx.db
        .with_writer(move |conn| {
            let mut statement = conn.prepare("SELECT op, collection, record, actor_kind FROM audit WHERE ?1 IS NULL OR _seq = ?1").unwrap();
            statement.query_map([seq], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
        })
        .unwrap()
}

/// The actor of a delete of the control socket.
fn cli() -> AuditActor {
    AuditActor { kind: ActorKind::Cli, user: None, named: false }
}

/// Nothing in a user delete can change the audit log, also when it ignores the refusal; each case leaves the audit log
/// as it was. No collection row changes, so a delete that passes takes the path of a commit with no new number.
/// - A raw statement of a step (`read`) is out of the package's reach (`package_scope`): the delete fails
///   (`offboard_failed`).
/// - An op of a step (`write`) is refused before it runs (`audit_read_only`, a decided refusal, as for a record write of
///   server code): the step can go on, and the delete commits with no change of the audit log.
/// - A statement of `also` that the read-only layer refuses: the commit sees the refusal that `also` ignored, and the
///   delete fails with `audit_read_only`.
#[test]
fn a_write_of_the_audit_log_in_a_user_delete_changes_no_audit_row() {
    let fx = open_audited();
    let before = audit_rows(&fx, None);
    let ignored: Arc<Mutex<Vec<String>>> = Arc::default();
    let (raw_seen, op_seen) = (ignored.clone(), ignored.clone());
    let raw = step("a", move |tx, _| {
        let refused = tx.read(|conn| conn.execute("DELETE FROM audit", [])).unwrap_err();
        raw_seen.lock().unwrap().push(refused.code().to_string());
        Ok(OffboardCounts::new())
    });
    let op = step("a", move |tx, _| {
        let row = row(&[("id", text(&id("a1")))]);
        let refused = tx.write(vec![Op::Insert { collection: CollectionName::parse("audit").unwrap(), row }]).unwrap_err();
        op_seen.lock().unwrap().push(refused.code().to_string());
        Ok(OffboardCounts::new())
    });
    let mut ends = Vec::new();
    for step in [raw, op] {
        let end = offboard(&fx, parties(None), rust_plan(vec![step]), Vec::new());
        ends.push(end.map_or_else(|error| error.code().to_string(), |_| "committed".to_string()));
        assert_eq!(audit_rows(&fx, None), before);
    }
    let also = |tx: &rusqlite::Transaction<'_>, _: &OffboardReport| {
        // The error of the statement is ignored: the commit must still see the refusal.
        let _ = tx.execute("DELETE FROM audit", []);
        Ok(())
    };
    let error = fx.db.offboard_write(|_| Ok(parties(None)), OffboardPlan::default(), Vec::new(), also).unwrap_err();
    ends.push(error.code().to_string());
    assert_eq!(audit_rows(&fx, None), before);
    let ignored = ignored.lock().unwrap().clone();
    assert_eq!(ignored, ["package_scope", "audit_read_only"], "the errors that the steps ignored");
    assert_eq!(ends, ["offboard_failed", "committed", "audit_read_only"]);
}

/// The audit log records the writes of a user delete as it records each system write: the core reassign and the write
/// of a step, with the actor kind of the delete. A dry run records nothing.
#[test]
fn the_audit_log_records_the_offboard_and_a_dry_run_records_nothing() {
    let fx = open_audited();
    let before = audit_rows(&fx, None);
    let add = || {
        step("a", |tx, _| {
            tx.write(vec![insert("notes", "n9", "owner", "heir")])?;
            Ok(OffboardCounts::new())
        })
    };
    let dry = OffboardParties { dry_run: true, ..parties(Some("heir")) };
    let also = |_: &rusqlite::Transaction<'_>, _: &OffboardReport| Ok(());
    let (seq, ()) = fx.db.offboard_write_as(cli(), move |_| Ok(dry), rust_plan(vec![add()]), state_change(), also).unwrap();
    assert_eq!(seq, None);
    assert_eq!(audit_rows(&fx, None), before);

    let (seq, ()) = fx.db.offboard_write_as(cli(), |_| Ok(parties(Some("heir"))), rust_plan(vec![add()]), state_change(), also).unwrap();
    let row = |op: &str, collection: &str, record: &str| (op.to_string(), collection.to_string(), id(record), "cli".to_string());
    let expected = BTreeSet::from([
        row("update", "notes/notes", "n1"),
        row("update", "notes/notes", "n2"),
        row("update", "notes/members", "m1"),
        row("create", "notes/notes", "n9"),
    ]);
    assert_eq!(audit_rows(&fx, seq), expected);
}

#[test]
fn a_bad_counts_record_fails() {
    let fx = open();
    let before = fx.snapshot();
    let many: OffboardCounts = (0..33).map(|n| (format!("k{n}"), 1)).collect();
    let bad = [
        counts(&[("Bad", 1)]),
        counts(&[("a-b", 1)]),
        counts(&[("", 1)]),
        counts(&[("a23456789012345678901234567890123", 1)]),
        counts(&[("big", MAX_COUNT + 1)]),
        many,
    ];
    for record in bad {
        let shown = format!("{record:?}");
        let error = offboard(&fx, parties(Some("heir")), rust_plan(vec![step("a", move |_, _| Ok(record))]), Vec::new()).unwrap_err();
        assert_eq!(error, WriteError::Offboard { package: name("a"), refusal: None }, "{shown}");
        assert_eq!(fx.snapshot(), before, "{shown}");
    }
    let (plan, _) = js_plan(Vec::new(), script(|_, _, _, _| Ok(HookReply::Record(Row::new()))), None);
    let error = offboard(&fx, parties(None), plan, Vec::new()).unwrap_err();
    assert_eq!(error, WriteError::Offboard { package: name("c"), refusal: None });
    // The positive control: the longest key and the largest count.
    let good = counts(&[("a2345678901234567890123456789012", MAX_COUNT), ("aB_9", 0)]);
    let expected = good.clone();
    let (_, report) = offboard(&fx, parties(None), rust_plan(vec![step("a", move |_, _| Ok(good))]), Vec::new()).unwrap();
    assert_eq!(report.packages, BTreeMap::from([(name("a"), expected)]));
}

#[test]
fn the_counts_of_both_phases_merge() {
    let fx = open();
    let steps = vec![
        step_with("a", OffboardPhase::Before, &[], |_, _| Ok(counts(&[("x", 1), ("y", 2)]))),
        step_with("a", OffboardPhase::Main, &[], |_, _| Ok(counts(&[("x", 3)]))),
        step("b", |_, _| Ok(OffboardCounts::new())),
    ];
    let (plan, _) = js_plan(steps, js_counts(counts(&[("z", 4)])), Some(js_counts(counts(&[("z", 1)]))));
    let (_, report) = offboard(&fx, parties(None), plan, Vec::new()).unwrap();
    let expected = BTreeMap::from([(name("a"), counts(&[("x", 4), ("y", 2)])), (name("c"), counts(&[("z", 5)]))]);
    assert_eq!(report.packages, expected);
}

#[test]
fn the_input_carries_the_options_and_the_marks() {
    let fx = open();
    let mut options = serde_json::Map::new();
    options.insert("mode".into(), serde_json::Value::String("archive".into()));
    let given = OffboardParties { options: options.clone(), self_delete: true, ..parties(None) };
    let seen: Arc<Mutex<Option<OffboardInput>>> = Arc::default();
    let keep = seen.clone();
    let rust = step("a", move |_, input| {
        *keep.lock().unwrap() = Some(input.clone());
        Ok(OffboardCounts::new())
    });
    let (plan, calls) = js_plan(vec![rust], script(|_, _, _, _| Ok(HookReply::Done)), None);
    fx.db.offboard_write(move |_| Ok(given), plan, Vec::new(), |_, _| Ok(())).unwrap();
    let input = seen.lock().unwrap().clone().unwrap();
    assert_eq!((input.options.clone(), input.dry_run, input.self_delete), (options, false, true));
    assert_eq!(input.user.id.to_string(), id("leaver"));
    let calls = calls.calls();
    let HookInput::Offboard { phase, input: js_input } = &calls[0].0.input else { panic!("not an offboard call") };
    assert_eq!((*phase, js_input.as_ref()), (OffboardPhase::Main, &input));
}
