//! The JS offboard hooks of a user delete (plan offboard, Task 5; D3, F2, F3, F9, F10, C2, C3, C5): `hooks.offboard` and
//! `hooks.offboard.before` of server code run on the writer, in the transaction of `Database::offboard_write`, outside
//! the auth scope. The hook gets the leaver, the new owner, the actor, the options and the marks, and `ctx.db` on the
//! transaction; it returns nothing or counts; a `reject` refuses the delete, each other end fails it, and nothing of a
//! refused or failed delete commits.
//!
//! Test rules: no sleep, no poll, no time bound, no random input; `HANG_GUARD` is a failure path only. The pool runs on a
//! held timer: no limit comes by real time.
use crate::data_support;
use crate::support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    AuthGuard, Authority, CollectionName, Database, Durability, HookLimits, OffboardParties, OffboardPlan, OffboardReport, OffboardTarget,
    OffboardUser, Op, Options, Origin, PackageAccess, PackageName, Peers, Row, RowId, Schema, ServerCode, User, Value, WriteError, test_id,
};
use ferrobase_js::{Bundle, BundleModule, BundlePackage, LoadError, Pool, PoolSettings, Registrations, RuntimeSettings, RuntimeThread};
use serde_json::{Map, Value as Json, json};
use support::TestTimer;

/// The private tables of auth and the guarded `users` columns, as in the auth crate.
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

const PRIVATE_DDL: &str = r#"
    CREATE TABLE "_credentials" ("user" TEXT NOT NULL, "value" TEXT NOT NULL) STRICT;
    CREATE TABLE "_changes" ("n" INTEGER PRIMARY KEY AUTOINCREMENT, "user" TEXT NOT NULL, "kind" TEXT NOT NULL) STRICT;
    CREATE TABLE "_marks" ("seq" INTEGER PRIMARY KEY NOT NULL, "session" TEXT NOT NULL, "actor" TEXT NOT NULL,
        "user" TEXT NOT NULL, "at" INTEGER NOT NULL) STRICT;
    INSERT INTO "_credentials" ("user", "value") VALUES ('someone', 'secret');
"#;

const CORE: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "users": {
            "fields": {
                "name": { "type": "text", "required": true, "default": "" },
                "role": { "type": "text", "required": true, "default": "member" },
                "email": { "type": "text", "required": false },
                "username": { "type": "text", "required": false },
                "deleted": { "type": "bool", "required": true, "default": false },
                "disabled": { "type": "bool", "required": true, "default": false },
                "superuser": { "type": "bool", "required": true, "default": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        }
    }
}"#;

/// `alpha/notes.owner` is a reassign field.
const ALPHA_SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "log": {
            "fields": { "entry": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "seen": {
            "fields": { "entry": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "notes": {
            "fields": {
                "owner": { "type": "relation", "target": "users", "onDelete": "restrict", "required": false, "offboard": "reassign" }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const BETA_SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "log": {
            "fields": { "entry": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The hooks of `alpha`: `ctx.options.case` picks what the main hook does. Each case that writes logs a row of
/// `alpha/log` first, so that a test sees that nothing of a failed delete stays. The `after` hooks of `alpha/notes`,
/// `alpha/log` and `users` keep `collection:op:origin` in `alpha/seen`, which has no hook.
const ALPHA: &str = "import { hooks, reject, auth } from 'ferrobase:server'
const note = (ctx, entry) => ctx.db.create('alpha/log', { entry: typeof entry === 'string' ? entry : JSON.stringify(entry) })
for (const [address, op] of [['alpha/notes', 'update'], ['alpha/log', 'create'], ['users', 'update']]) {
    hooks.after(address, op, async (ctx) => { await ctx.db.create('alpha/seen', { entry: `${address}:${op}:${ctx.origin}` }) })
}
hooks.before('alpha/log', 'create', ({ record }) => {
    if (record.entry === 'nested') throw reject('nested_no', 'the before hook refuses')
})
hooks.offboard.before(async (ctx) => {
    if (ctx.options.case !== 'phases') return
    const row = await ctx.db.get('alpha/notes', ctx.options.note)
    await note(ctx, `before:${row.owner}`)
    return { seen: 1, before: 1 }
})
hooks.offboard(async (ctx) => {
    const c = ctx.options.case
    if (c === 'phases') {
        const row = await ctx.db.get('alpha/notes', ctx.options.note)
        await note(ctx, `main:${row.owner}`)
        return { seen: 2 }
    }
    if (c === 'shape') {
        let changed = 'kept'
        try { ctx.options.case = 'other' } catch { changed = 'threw' }
        await note(ctx, { user: ctx.user, to: ctx.to, actor: ctx.actor, options: ctx.options, dryRun: ctx.dryRun, self: ctx.self, frozen: Object.isFrozen(ctx.options), changed })
        return { logged: 1 }
    }
    if (c === 'reject') { await note(ctx, 'reject'); throw reject('no_heir', 'x') }
    if (c === 'nested') { await note(ctx, 'nested'); return }
    if (c === 'capped') {
        try {
            for (let i = 0; i < 40; i++) await note(ctx, 'x'.repeat(100 * 1024))
        } catch (error) {
            if (error.code === 'write_too_large') { __test.mark('offboard-capped'); throw reject('capped_no', 'over the cap') }
        }
        return
    }
    if (c === 'throw') { await note(ctx, 'throw'); throw new Error('boom') }
    if (c === 'loop') { await note(ctx, 'loop'); __test.mark('offboard-loop'); for (;;) {} }
    if (c === 'oom') { await note(ctx, 'oom'); const a = []; for (;;) a.push({ i: a.length }) }
    if (c === 'guarded') {
        const attempts = {
            sqlRole: () => ctx.db.sql`UPDATE users SET role = 'admin' WHERE id = ${ctx.user.id}`,
            credentials: () => ctx.db.sql`SELECT * FROM _credentials`,
            updateRole: () => ctx.db.update('users', ctx.user.id, { role: 'admin' }),
        }
        let code = 'worked'
        try { await attempts[ctx.options.attempt]() } catch (error) { code = error.code ?? String(error) }
        await note(ctx, code)
        return
    }
    if (c === 'auth') {
        const codes = {}
        try { await auth.admin.remove(ctx.user.id); codes.remove = 'worked' } catch (error) { codes.remove = error.code ?? String(error) }
        try { await auth.removeSelf(); codes.removeSelf = 'worked' } catch (error) { codes.removeSelf = error.code ?? String(error) }
        await note(ctx, codes)
        return
    }
    if (c === 'commit') { await note(ctx, 'alpha'); return { written: 1 } }
    if (c === 'dry') { await note(ctx, { dryRun: ctx.dryRun }); return { dry: 1 } }
    if (c === 'counts') return ctx.options.counts
    if (c === 'text') return 'text'
    if (c === 'array') return [1]
})
";

/// The hook of `beta`, which runs after the hook of `alpha` (package-name order): it writes a row, or refuses.
const BETA: &str = "import { hooks, reject } from 'ferrobase:server'
hooks.offboard(async (ctx) => {
    if (ctx.options.case !== 'commit') return
    if (ctx.options.beta === 'refuse') throw reject('beta_no', 'beta refuses')
    await ctx.db.create('beta/log', { entry: 'beta' })
    return { written: 1 }
})
";

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&name("alpha"), ALPHA_SCHEMA).unwrap()).unwrap();
    schema.merge(Schema::from_compiled(&name("beta"), BETA_SCHEMA).unwrap()).unwrap();
    schema
}

fn access(packages: &[&str]) -> PackageAccess {
    PackageAccess::new(packages.iter().map(|package| (name(package), Peers::default())).collect())
}

/// A bundle of the packages `entries`, each with the text of its entry module.
fn bundle(entries: &[(&str, &str)]) -> Bundle {
    Bundle {
        modules: entries
            .iter()
            .map(|(package, code)| BundleModule { name: format!("server/{package}.js"), code: support::fingerprinted(code), map: None })
            .collect(),
        packages: entries
            .iter()
            .map(|(package, _)| BundlePackage { package: name(package), entry: format!("server/{package}.js") })
            .collect(),
        access: access(&entries.iter().map(|(package, _)| *package).collect::<Vec<_>>()),
        // Raw SQL needs its grant: the guard test proves the auth guard refuses it even then.
        grants: ferrobase_data::PackageGrants::app_code(entries.iter().map(|(package, _)| name(package))),
        build_id: "offboard".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

fn users() -> CollectionName {
    CollectionName::parse("users").unwrap()
}

fn collection(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

/// The cap on the change bytes of one transaction: 40 log rows of 100 KiB are over it.
const CHANGE_CAP: u64 = 2 * 1024 * 1024;

/// The transaction limit for hooks of the tests: the endless hook is stopped at it, well before the wall limit.
const TRANSACTION_LIMIT: Duration = Duration::from_secs(1);

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    timer: Arc<TestTimer>,
}

/// The server of `alpha` and `beta` with the users `leaver` (member, with the email and the user name), `heir` and
/// `other`, and the note `n1` of `leaver`. It has no shared thread, so no `after` run runs.
fn server() -> Server {
    server_with(PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 0, ..PoolSettings::default() })
}

/// [`server`] with one shared thread of 8 places, on which the `after` runs run.
fn server_with_after() -> Server {
    server_with(PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 8 * support::CALL_MEMORY,
        after_calls: 8,
        ..PoolSettings::default()
    })
}

fn server_with(settings: PoolSettings) -> Server {
    let timer = TestTimer::held();
    let pool = Pool::start_with_timer(bundle(&[("alpha", ALPHA), ("beta", BETA)]), Arc::new(schema()), settings, timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let hook_limits = HookLimits { transaction: TRANSACTION_LIMIT, wall: Duration::from_secs(600), ..HookLimits::default() };
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        hook_limits,
        packages: Some(Arc::new(access(&["alpha", "beta"]))),
        max_change_bytes: CHANGE_CAP,
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(PRIVATE_DDL))).unwrap().unwrap();
    db.guard_auth(GUARD).unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let leaver = row(&[
        ("id", text(&test_id("leaver"))),
        ("name", text("Lee")),
        ("email", text("lee@example.test")),
        ("username", text("lee")),
        ("role", text("member")),
    ]);
    let heir = row(&[("id", text(&test_id("heir"))), ("name", text("Hal")), ("role", text("admin"))]);
    let other = row(&[("id", text(&test_id("other"))), ("name", text("Oz"))]);
    let note = row(&[("id", text(&test_id("n1"))), ("owner", text(&test_id("leaver")))]);
    let ops = vec![
        Op::Insert { collection: users(), row: leaver },
        Op::Insert { collection: users(), row: heir },
        Op::Insert { collection: users(), row: other },
        Op::Insert { collection: collection("alpha/notes"), row: note },
    ];
    db.system_write(ops, |_| Ok(())).unwrap();
    Server { _dir: dir, db, pool, timer }
}

/// The leaver as its row is.
fn leaver() -> OffboardUser {
    OffboardUser {
        id: test_id("leaver").into(),
        name: "Lee".to_string(),
        email: Some("lee@example.test".to_string()),
        username: Some("lee".to_string()),
        role: "member".to_string(),
    }
}

fn heir() -> OffboardTarget {
    OffboardTarget { id: test_id("heir").into(), name: "Hal".to_string(), role: "admin".to_string() }
}

fn admin() -> User {
    ferrobase_data::test_user(test_id("other"), "admin")
}

/// One delete request.
struct Delete {
    to: Option<OffboardTarget>,
    actor: Option<User>,
    options: Json,
    dry_run: bool,
}

impl Delete {
    /// A Keep-mode delete by the CLI with the options `options`.
    fn keep(options: Json) -> Delete {
        Delete { to: None, actor: None, options, dry_run: false }
    }
}

impl Server {
    /// The offboard write of the leaver with `delete`: the session of the pool, the parties, and the state change of the
    /// users row (the role becomes the empty text, `deleted` true).
    fn delete(&self, delete: Delete) -> Result<OffboardReport, WriteError> {
        let session = self.pool.offboard_session().map_err(|_| WriteError::Busy)?;
        let Json::Object(options) = delete.options else { panic!("the options must be an object") };
        let parties =
            OffboardParties { leaver: leaver(), to: delete.to, actor: delete.actor, options, dry_run: delete.dry_run, self_delete: false };
        let set = row(&[("role", text("")), ("deleted", Value::Bool(true))]);
        let ops = vec![Op::Update { collection: users(), id: RowId::from(test_id("leaver")), set }];
        let (_, report) = self.db.offboard_write(
            move |_| Ok(parties),
            OffboardPlan { session, rust: Vec::new() },
            ops,
            |_, report| Ok(report.clone()),
        )?;
        Ok(report)
    }

    /// The entries of the log of `package`, in no order that matters.
    fn log(&self, package: &str) -> Vec<String> {
        self.entries(&format!("{package}/log"))
    }

    /// The entries of `alpha/seen` (`collection:op:origin` of each `after` run), sorted, after the `after` runs settle.
    fn seen(&self) -> Vec<String> {
        support::tokio_runtime().block_on(async {
            let after = support::after_runner(&self.pool, &self.db);
            support::settle(&after).await;
            assert_eq!(after.after_failures(), (0, 0), "an after run failed");
        });
        self.entries("alpha/seen")
    }

    /// A client batch of `user`, as the sync server makes it: the session, the guards, then the write.
    fn client_write(&self, user: &User, ops: Vec<Op>) {
        let mut session = self.pool.session(&ops).unwrap_or_else(|_| panic!("the pool gave no session for the client batch"));
        let origin = Origin::client("offboard-test".to_string(), user.clone());
        if let Some(session) = session.as_mut() {
            let old = vec![None; ops.len()];
            self.pool.guard(session.as_mut(), user, &origin, &ops, &old).unwrap();
        }
        self.db.write_keyed_with(&Authority::User(user.clone()), origin, None, ops, session).unwrap();
    }

    /// The entries of the collection `address`, sorted.
    fn entries(&self, address: &str) -> Vec<String> {
        let mut rows: Vec<String> = self
            .db
            .query(&admin(), &collection(address), None)
            .unwrap()
            .rows
            .into_iter()
            .map(|row| match row.get("entry") {
                Some(Value::Text(entry)) => entry.clone(),
                other => panic!("a log row with no entry: {other:?}"),
            })
            .collect();
        rows.sort();
        rows
    }

    /// The one log entry of `alpha` as JSON.
    fn logged(&self) -> Json {
        let log = self.log("alpha");
        assert_eq!(log.len(), 1, "{log:?}");
        serde_json::from_str(&log[0]).unwrap_or_else(|error| panic!("{} is not JSON: {error}", log[0]))
    }

    /// The role and the `deleted` mark of the leaver.
    fn leaver_state(&self) -> (String, bool) {
        let found = self.db.get_record(&Authority::Full, &users(), &RowId::from(test_id("leaver"))).unwrap().unwrap();
        let role = match found.get("role") {
            Some(Value::Text(role)) => role.clone(),
            other => panic!("no role: {other:?}"),
        };
        (role, found.get("deleted") == Some(&Value::Bool(true)))
    }

    /// The owner of the note `n1`, as a test id name.
    fn note_owner(&self) -> String {
        let found = self.db.get_record(&Authority::Full, &collection("alpha/notes"), &RowId::from(test_id("n1"))).unwrap().unwrap();
        let owner = match found.get("owner") {
            Some(Value::Text(owner)) => owner.clone(),
            other => panic!("no owner: {other:?}"),
        };
        ["leaver", "heir", "other"].into_iter().find(|key| test_id(key) == owner).unwrap_or("?").to_string()
    }

    /// Nothing of a delete stayed: no log row, the leaver live with the role `member`, the note of the leaver.
    fn unchanged(&self) {
        assert_eq!((self.log("alpha"), self.log("beta")), (Vec::new(), Vec::new()), "no row of a hook stays");
        assert_eq!(self.leaver_state(), ("member".to_string(), false), "the leaver is live");
        assert_eq!(self.note_owner(), "leaver", "the reassign rolled back");
    }
}

/// The package of a failed delete; each other result fails the test.
fn failed(result: Result<OffboardReport, WriteError>) -> PackageName {
    match result {
        Err(WriteError::Offboard { package, refusal: None }) => package,
        other => panic!("not offboard_failed: {other:?}"),
    }
}

/// The table of the load of `code` as the package `alpha`, or the error of the load or of the check.
fn table(code: &str) -> Result<Registrations, LoadError> {
    let bundle = bundle(&[("alpha", code)]);
    let (_runtime, raw) = RuntimeThread::start(&bundle, &RuntimeSettings::default())?;
    Registrations::check(raw, &schema(), &bundle.access)
}

/// A second hook of a phase in one package is the load error `offboard_twice`, with the position of the second call; one
/// hook of each phase loads, into the two tables of the phases.
#[test]
fn a_second_offboard_registration_is_refused() {
    let import = "import { hooks } from 'ferrobase:server'\n";
    for (twice, function) in [
        ("hooks.offboard(() => {})\nhooks.offboard(() => {})\n", "hooks.offboard"),
        ("hooks.offboard.before(() => {})\nhooks.offboard.before(() => {})\n", "hooks.offboard.before"),
    ] {
        match table(&format!("{import}{twice}")) {
            Err(LoadError::Registration { code, message, position }) => {
                assert_eq!(code, "offboard_twice", "{message}");
                assert!(message.contains(&format!("calls {function} twice")), "{message}");
                assert!(position.starts_with("server/alpha.js:3:"), "the second call: {position}");
            }
            other => panic!("a second {function} must be refused: {other:?}"),
        }
    }
    let both = table(&format!("{import}hooks.offboard(() => {{}})\nhooks.offboard.before(() => {{}})\n")).unwrap();
    assert_eq!(both.hooks.offboard.keys().collect::<Vec<_>>(), [&name("alpha")]);
    assert_eq!(both.hooks.offboard_before.keys().collect::<Vec<_>>(), [&name("alpha")]);
    assert_ne!(both.hooks.offboard.get(&name("alpha")), both.hooks.offboard_before.get(&name("alpha")));
    match table(&format!("{import}hooks.offboard(3)\n")) {
        Err(LoadError::Registration { message, .. }) => assert!(message.contains("not a function"), "{message}"),
        other => panic!("a hook that is no function must be refused: {other:?}"),
    }
}

/// The context: the leaver as the row was, the new owner (`null` in Keep mode), the actor (`null` for the CLI), the
/// options (frozen), the marks; the counts reach the report.
#[test]
fn the_context_has_user_to_actor_and_db() {
    let server = server();
    let report =
        server.delete(Delete { to: Some(heir()), actor: Some(admin()), options: json!({ "case": "shape", "k": [1] }), dry_run: false });
    let report = report.unwrap();
    let want_user = json!({ "id": test_id("leaver"), "name": "Lee", "email": "lee@example.test", "username": "lee", "role": "member" });
    assert_eq!(
        server.logged(),
        json!({
            "user": want_user,
            "to": { "id": test_id("heir"), "name": "Hal", "role": "admin" },
            "actor": { "id": test_id("other"), "role": "admin", "session": { "kind": "user", "mfa": false, "package": null, "reason": null } },
            "options": { "case": "shape", "k": [1] },
            "dryRun": false,
            "self": false,
            "frozen": true,
            "changed": "threw",
        })
    );
    assert_eq!(report.packages.get(&name("alpha")), Some(&[("logged".to_string(), 1)].into()));
    assert_eq!(server.leaver_state(), (String::new(), true), "the delete committed");

    // Keep mode, by the CLI: no new owner, no actor.
    let server = self::server();
    server.delete(Delete::keep(json!({ "case": "shape" }))).unwrap();
    let logged = server.logged();
    assert_eq!((&logged["to"], &logged["actor"]), (&Json::Null, &Json::Null), "{logged}");
    assert_eq!(server.note_owner(), "leaver", "Keep mode keeps the rows");
}

/// `throw reject(code, message)` refuses the delete with the package, the code and the message; a `reject` of a `before`
/// hook of a write of `ctx.db` that the hook does not catch refuses it with that reason. Nothing stays.
#[test]
fn a_reject_is_offboard_refused() {
    let server = server();
    let result = server.delete(Delete { to: Some(heir()), ..Delete::keep(json!({ "case": "reject" })) });
    match result {
        Err(WriteError::Offboard { package, refusal: Some((reason, message)) }) => {
            assert_eq!((package, reason.as_str(), message.as_str()), (name("alpha"), "no_heir", "x"));
        }
        other => panic!("not offboard_refused: {other:?}"),
    }
    server.unchanged();
    match server.delete(Delete::keep(json!({ "case": "nested" }))) {
        Err(WriteError::Offboard { package, refusal: Some((reason, _)) }) => {
            assert_eq!((package, reason.as_str()), (name("alpha"), "nested_no"));
        }
        other => panic!("not offboard_refused: {other:?}"),
    }
    server.unchanged();
}

/// A hook that goes over the change cap, catches the error and then throws an uncaught `reject` is no refusal: the delete
/// is `write_too_large` (ruling 26, G226), and nothing stays. The hook rejects only on the code `write_too_large`.
#[test]
fn a_reject_after_a_write_over_the_change_cap_is_write_too_large() {
    let server = server();
    match server.delete(Delete::keep(json!({ "case": "capped" }))) {
        Err(WriteError::TooLarge { .. }) => {}
        other => panic!("not write_too_large: {other:?}"),
    }
    // The mark is just before the `reject`: the hook did throw it.
    server.pool.wait_for_request_for_tests("mark:offboard-capped");
    server.unchanged();
}

/// A plain throw, a hook that never ends (stopped at the transaction limit for hooks) and a hook that fills its memory each
/// fail the delete with `offboard_failed`; no row of the hook stays, and the writer serves the next delete.
#[test]
fn a_throw_or_a_timeout_is_offboard_failed() {
    let server = server();
    assert_eq!(failed(server.delete(Delete { to: Some(heir()), ..Delete::keep(json!({ "case": "throw" })) })), name("alpha"));
    server.unchanged();

    let (sender, receiver) = std::sync::mpsc::channel();
    let looping = Arc::new(server);
    let deleting = looping.clone();
    let writer = ferrobase_log::spawn_thread(move || {
        let _ = sender.send(deleting.delete(Delete { to: Some(heir()), ..Delete::keep(json!({ "case": "loop" })) }));
    });
    looping.pool.wait_for_request_for_tests("mark:offboard-loop");
    looping.timer.advance(TRANSACTION_LIMIT * 2);
    let result = support::within_guard(&receiver, "the end of the endless offboard hook");
    writer.join().unwrap();
    assert_eq!(failed(result), name("alpha"));
    looping.unchanged();

    assert_eq!(failed(looping.delete(Delete::keep(json!({ "case": "oom" })))), name("alpha"));
    looping.unchanged();
    looping.delete(Delete::keep(json!({ "case": "commit" }))).unwrap();
    assert_eq!(looping.log("alpha"), ["alpha"], "the writer and a new runtime serve the next delete");
}

/// The hook runs outside the auth scope, with the SQL grant. A raw update of `users.role` and a read of `_credentials`
/// are `forbidden_sql`, which the hook can catch. A record update of `users.role` is refused by the auth guard as a storage
/// error, which fails the delete closed even when the hook catches it: `offboard_failed`, and the role stays.
#[test]
fn the_hook_cannot_change_guarded_columns() {
    for attempt in ["sqlRole", "credentials"] {
        let server = server();
        server.delete(Delete::keep(json!({ "case": "guarded", "attempt": attempt }))).unwrap();
        assert_eq!(server.log("alpha"), ["forbidden_sql"], "{attempt}");
        assert_eq!(server.leaver_state(), (String::new(), true), "only the state change of the delete set the role");
    }
    let server = server();
    assert_eq!(failed(server.delete(Delete::keep(json!({ "case": "guarded", "attempt": "updateRole" })))), name("alpha"));
    server.unchanged();
}

/// A row that a hook writes commits with the delete; when the hook of a later package refuses, the row of the earlier
/// package rolls back with the rest.
#[test]
fn the_hook_writes_commit_with_the_delete() {
    let server = server();
    let report = server.delete(Delete { to: Some(heir()), ..Delete::keep(json!({ "case": "commit" })) }).unwrap();
    assert_eq!((server.log("alpha"), server.log("beta")), (vec!["alpha".to_string()], vec!["beta".to_string()]));
    assert_eq!(server.note_owner(), "heir");
    assert_eq!(report.reassigned, BTreeMap::from([("alpha/notes.owner".to_string(), 1)]));
    let written = |count| Some([("written".to_string(), count)].into());
    assert_eq!((report.packages.get(&name("alpha")).cloned(), report.packages.get(&name("beta")).cloned()), (written(1), written(1)));

    let server = self::server();
    let result = server.delete(Delete { to: Some(heir()), ..Delete::keep(json!({ "case": "commit", "beta": "refuse" })) });
    match result {
        Err(WriteError::Offboard { package, refusal: Some((reason, _)) }) => {
            assert_eq!((package, reason.as_str()), (name("beta"), "beta_no"));
        }
        other => panic!("not the refusal of beta: {other:?}"),
    }
    server.unchanged();
}

/// The `after` hooks of a user delete get `ctx.origin` `offboard`: for the users row, for each reassigned row and for
/// each write of `hooks.offboard`. A system write gets `server` and a client batch `client`; the writes of the `after`
/// runs (`alpha/seen`) have no hook, so they add no entry.
#[test]
fn an_after_hook_of_an_offboard_write_has_the_origin_offboard() {
    let server = server_with_after();
    server.delete(Delete { to: Some(heir()), ..Delete::keep(json!({ "case": "commit" })) }).unwrap();
    assert_eq!(server.seen(), ["alpha/log:create:offboard", "alpha/notes:update:offboard", "users:update:offboard"]);

    let note = |owner: &str| Op::Update {
        collection: collection("alpha/notes"),
        id: RowId::from(test_id("n1")),
        set: row(&[("owner", text(&test_id(owner)))]),
    };
    server.db.system_write(vec![note("other")], |_| Ok(())).unwrap();
    server.client_write(&ferrobase_data::test_user(test_id("other"), "member"), vec![note("heir")]);
    let want = [
        "alpha/log:create:offboard",
        "alpha/notes:update:client",
        "alpha/notes:update:offboard",
        "alpha/notes:update:server",
        "users:update:offboard",
    ];
    assert_eq!(server.seen(), want);
}

/// The `before` hook sees the rows as they were before the core reassign, the main hook after it; the counts of both
/// phases are summed by key.
#[test]
fn the_before_phase_runs_before_the_reassign() {
    let server = server();
    let options = json!({ "case": "phases", "note": test_id("n1") });
    let report = server.delete(Delete { to: Some(heir()), ..Delete::keep(options) }).unwrap();
    let want = vec![format!("before:{}", test_id("leaver")), format!("main:{}", test_id("heir"))];
    let mut want = want;
    want.sort();
    assert_eq!(server.log("alpha"), want);
    assert_eq!(report.packages.get(&name("alpha")), Some(&[("before".to_string(), 1), ("seen".to_string(), 3)].into()));
}

/// A return value that is not nothing or a record of whole counts of 0 or more under the limits fails the delete.
#[test]
fn a_bad_counts_record_is_offboard_failed() {
    let server = server();
    let many: Map<String, Json> = (0..33).map(|index| (format!("k{index}"), json!(1))).collect();
    for counts in [
        json!({ "Bad": 1 }),
        json!({ "a": -1 }),
        json!({ "a": 1.5 }),
        json!({ "a": "1" }),
        json!({ "a": 9_007_199_254_740_992_u64 }),
        Json::Object(many),
    ] {
        assert_eq!(failed(server.delete(Delete::keep(json!({ "case": "counts", "counts": counts.clone() })))), name("alpha"), "{counts}");
        server.unchanged();
    }
    for case in ["text", "array"] {
        assert_eq!(failed(server.delete(Delete::keep(json!({ "case": case })))), name("alpha"), "{case}");
        server.unchanged();
    }
    let report =
        server.delete(Delete::keep(json!({ "case": "counts", "counts": { "a": 0, "zMax_9": 9_007_199_254_740_991_u64 } }))).unwrap();
    assert_eq!(report.packages.get(&name("alpha")), Some(&[("a".to_string(), 0), ("zMax_9".to_string(), 9_007_199_254_740_991)].into()));
}

/// The counts of each package reach the report; a package that returns nothing has no key.
#[test]
fn counts_reach_the_answer() {
    let server = server();
    let report = server.delete(Delete::keep(json!({ "case": "dry" }))).unwrap();
    assert_eq!(report.packages.keys().collect::<Vec<_>>(), [&name("alpha")], "beta returned nothing: {:?}", report.packages);
    assert_eq!(report.packages.get(&name("alpha")), Some(&[("dry".to_string(), 1)].into()));
}

/// A dry run: the hook sees `ctx.dryRun` true, the report has its counts, and nothing commits.
#[test]
fn dry_run_is_visible_and_rolls_back() {
    let server = server();
    let report = server.delete(Delete { to: Some(heir()), dry_run: true, ..Delete::keep(json!({ "case": "commit" })) }).unwrap();
    assert_eq!(report.reassigned, BTreeMap::from([("alpha/notes.owner".to_string(), 1)]));
    assert_eq!(report.packages.len(), 2, "{:?}", report.packages);
    server.unchanged();
    let server = self::server();
    let dry = Delete { dry_run: true, ..Delete::keep(json!({ "case": "shape" })) };
    // The hook's log row rolls back with the rest, so the mark is read from a delete that commits.
    server.delete(dry).unwrap();
    server.unchanged();
    let real = Delete::keep(json!({ "case": "shape" }));
    server.delete(real).unwrap();
    assert_eq!(server.logged()["dryRun"], false);
    let server = self::server();
    let options = json!({ "case": "counts", "counts": { "dry": 1 } });
    let report = server.delete(Delete { dry_run: true, ..Delete::keep(options) }).unwrap();
    assert_eq!(report.packages.get(&name("alpha")), Some(&[("dry".to_string(), 1)].into()));
}

/// The user delete of server code does not work in an offboard hook: `auth.admin.remove` and `auth.removeSelf` throw
/// `unavailable_here`, so a hook never waits for the writer that runs it.
#[test]
fn auth_admin_remove_in_a_hook_is_unavailable_here() {
    let server = server();
    server.delete(Delete::keep(json!({ "case": "auth" }))).unwrap();
    assert_eq!(server.logged(), json!({ "remove": "unavailable_here", "removeSelf": "unavailable_here" }));
}

/// A bundle with no offboard hook takes no runtime for a delete: the session is `None`. A retired pool is busy.
#[test]
fn no_hook_no_session() {
    let none = Pool::start_with_timer(
        bundle(&[("alpha", "import { hooks } from 'ferrobase:server'\nhooks.before('alpha/log', 'create', () => {})\n")]),
        Arc::new(schema()),
        PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 0, ..PoolSettings::default() },
        TestTimer::held(),
    )
    .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    assert!(none.offboard_session().unwrap().is_none());
    let server = server();
    assert!(server.pool.offboard_session().unwrap().is_some(), "a bundle with an offboard hook leases a runtime");
    server.pool.retire();
    assert!(server.pool.offboard_session().is_err(), "a retired pool is busy");
}
