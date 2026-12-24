//! The seat rule of server code (`hooks.beforeSeat`; TinyCld gap G62, Task 3 of the seat-refusal plan): the data layer
//! calls it before each insert or update of `users` that gives a row a seat, in the transaction of the write. The rule
//! gets `{ kind, user, old, actor, seats }`, it is pure (each `db`, KV, job, network request throws `unavailable_here`;
//! `config` and `log` work), the value it returns is ignored, `reject` refuses with the app's message, and each other end
//! fails closed. The rules of two packages run in registration order; the first refusal wins. A write of a job, of a
//! hook's `db` and of `db.transaction` is checked on the session of that write.
//!
//! Test rules: no sleep, no poll, no time bound, no random input; `HANG_GUARD` is a failure path only. The pool runs on a
//! held timer: no limit comes by real time.
use crate::data_support;
use crate::support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, Op, Options, Origin, PackageAccess, PackageName, Peers, Row, Schema, SeatActor,
    SeatCause, SeatKind, ServerCode, TxReply, TxRequest, Value, WriteError, test_id,
};
use ferrobase_js::{Bundle, BundleModule, BundlePackage, PackageConfig, Pool, PoolSettings};
use ferrobase_testlog::Capturing;
use serde_json::{Value as Json, json};
use support::{CALL_MEMORY, HANG_GUARD, TestTimer};

/// `users` with the fields of the seat check, as the auth crate has it.
const CORE_SCHEMA: &str = r#"{
    "formatVersion": 6,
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

const ITEMS_SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "items": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The seat rule of `alpha`: names of the row pick a case, else a cap of `config.get('cap')` seats for each role but
/// `guest`. The return value tries to give the row a role and the superuser flag: it is ignored. It also has a job that
/// changes a role, the same in `db.transaction`, and a `before` hook of `alpha/items` whose `db` changes a role.
const ALPHA: &str = "import { hooks, jobs, db, kv, config, log, reject, mail, push, secrets, tokens } from 'ferrobase:server'
hooks.beforeSeat(async (ctx) => {
    log.info('seat', `alpha ${ctx.user.name}`)
    if (ctx.user.name === 'shape') throw reject('shape', JSON.stringify({ ...ctx, db: typeof ctx.db.get }))
    if (ctx.user.name === 'boom') throw new Error('boom')
    if (ctx.user.name === 'loop') { __test.mark('loop'); for (;;) {} }
    if (ctx.user.name === 'oom') { const a = []; for (;;) a.push({ i: a.length }) }
    if (ctx.user.name === 'both') throw reject('alpha_first', 'alpha refused')
    if (ctx.user.name === 'pure') {
        const codes = {}
        const attempts = {
            ctxGet: () => ctx.db.get('users', ctx.user.id),
            ctxUpdate: () => ctx.db.update('users', ctx.user.id, { role: 'guest' }),
            dbGet: () => db.get('users', ctx.user.id),
            dbFind: () => db.find('users', {}),
            dbCreate: () => db.create('alpha/items', { title: 'from a seat rule' }),
            dbAs: () => db.as({ id: ctx.user.id, role: 'member' }).get('users', ctx.user.id),
            dbTransaction: () => db.transaction(async () => {}),
            dbSql: () => db.sql`SELECT 1`,
            kvSet: () => kv.set('k', 'v'),
            kvGet: () => kv.get('k'),
            enqueue: () => jobs.enqueue('role', {}),
            secrets: () => secrets.get('key'),
            tokens: () => tokens.sign({ purpose: 'login', subject: 's', ttl: 60000 }),
            fetch: () => fetch('https://example.test/'),
            mail: () => mail.send({ to: ['a@example.test'], subject: 's', text: 't' }),
            mailLimits: () => mail.limits(),
            push: () => push.send({ users: [ctx.user.id], title: 't' }),
            timer: () => new Promise((resolve) => setTimeout(resolve, 1)),
        }
        for (const [key, attempt] of Object.entries(attempts)) {
            try { await attempt(); codes[key] = 'worked' } catch (error) { codes[key] = error.code ?? String(error) }
        }
        codes.config = config.get('cap')
        throw reject('pure', JSON.stringify(codes))
    }
    const taken = ctx.seats.live - (ctx.seats.byRole.guest ?? 0)
    if (ctx.user.role !== 'guest' && taken >= config.get('cap')) throw reject('seat_cap', 'no free seat')
    ctx.user.role = 'admin'
    return { role: 'admin', superuser: true }
})
jobs.define('role', async ({ payload }) => {
    try { await db.update('users', payload.id, { role: payload.role }); return 'passed' } catch (error) { return { code: error.code, message: error.message } }
})
jobs.define('txrole', async ({ payload }) => {
    try {
        await db.transaction(async (tx) => { await tx.update('users', payload.id, { role: payload.role }) })
        return 'passed'
    } catch (error) { return { code: error.code, message: error.message } }
})
";

/// A `before` hook of `alpha/items` whose `db` changes a role, and a job that runs it. Only the bundle of the hook tests
/// has it: with no hook but the seat rules, only the seat rules make a transaction need a runtime.
const ALPHA_HOOK: &str = "import { hooks as hooks2, jobs as jobs2, db as db2 } from 'ferrobase:server'
hooks2.before('alpha/items', 'create', async ({ record, db }) => {
    try { await db.update('users', record.title, { role: 'member' }); record.title = 'passed' } catch (error) { record.title = `${error.code}:${error.message}` }
})
jobs2.define('item', async ({ payload }) => (await db2.create('alpha/items', { title: payload.id })).title)
";

/// The seat rule of `beta`, registered after the rule of `alpha`.
const BETA: &str = "import { hooks, log, reject } from 'ferrobase:server'
hooks.beforeSeat((ctx) => {
    log.info('seat', `beta ${ctx.user.name}`)
    if (ctx.user.name === 'both' || ctx.user.name === 'beta') throw reject('beta_refused', 'beta refused')
})
";

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap();
    schema.merge(Schema::from_compiled(&name("alpha"), ITEMS_SCHEMA).unwrap()).unwrap();
    schema.merge(Schema::from_compiled(&name("beta"), ITEMS_SCHEMA).unwrap()).unwrap();
    schema
}

fn access() -> PackageAccess {
    PackageAccess::new([(name("alpha"), Peers::default()), (name("beta"), Peers::default())].into())
}

/// The bundle of `alpha` (with `ALPHA_HOOK` when `hooked`) and `beta`.
fn bundle(hooked: bool) -> Bundle {
    let alpha = if hooked { format!("{ALPHA}{ALPHA_HOOK}") } else { ALPHA.to_string() };
    let entries = [("alpha", alpha), ("beta", BETA.to_string())];
    Bundle {
        modules: entries
            .iter()
            .map(|(package, code)| BundleModule { name: format!("server/{package}.js"), code: code.clone(), map: None })
            .collect(),
        packages: entries
            .iter()
            .map(|(package, _)| BundlePackage { package: name(package), entry: format!("server/{package}.js") })
            .collect(),
        access: access(),
        grants: Default::default(),
        build_id: "seat".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

fn users() -> CollectionName {
    CollectionName::parse("users").unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// A live `users` row `key` with the name `key` and the role `role`.
fn user(key: &str, role: &str) -> Row {
    [("id", text(&test_id(key))), ("name", text(key)), ("role", text(role))]
        .into_iter()
        .map(|(field, value)| (field.to_string(), value))
        .collect()
}

fn insert(row: Row) -> Op {
    Op::Insert { collection: users(), row }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    timer: Arc<TestTimer>,
    logs: Capturing,
}

/// The server of `alpha` and `beta`, with a cap of 2 seats and the rows `rows`, written before the pool becomes the seat
/// code of the database (a `Weak`, as the binary attaches it): the rows are not checked. The bundle has no hook but the
/// seat rules.
fn server(rows: Vec<Op>) -> Server {
    server_with(rows, false, PoolSettings { write_runtimes: 2, ..PoolSettings::default() })
}

/// `server`, with `ALPHA_HOOK` in the bundle when `hooked`, and the number of write runtimes and the queue wait of `sizes`.
fn server_with(rows: Vec<Op>, hooked: bool, sizes: PoolSettings) -> Server {
    let logs = Capturing::start();
    let timer = TestTimer::held();
    let config = PackageConfig::new(BTreeMap::from([(name("alpha"), BTreeMap::from([("cap".to_string(), Some(json!(2)))]))]));
    let settings = PoolSettings {
        write_runtimes: sizes.write_runtimes,
        queue_wait: sizes.queue_wait,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 8 * CALL_MEMORY,
        package_config: Arc::new(config),
        ..PoolSettings::default()
    };
    let pool = Pool::start_with_timer(bundle(hooked), Arc::new(schema()), settings, timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        on_commit: Box::new(pool.after_listener()),
        packages: Some(Arc::new(access())),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    if !rows.is_empty() {
        db.write_as(&Authority::Full, rows).unwrap();
    }
    let weak = Arc::downgrade(&pool);
    db.attach_seat_code(Arc::new(move || weak.upgrade().map(|pool| pool as Arc<dyn ServerCode>)));
    Server { _dir: dir, db, pool, timer, logs }
}

impl Server {
    /// The result of the job `job` of `alpha` with `payload`, as JSON.
    fn run(&self, job: &str, payload: &Json) -> Json {
        let runtime = support::tokio_runtime();
        let (pool, job_text, payload) = (self.pool.clone(), job.to_string(), payload.to_string());
        let result = runtime.block_on(async move {
            tokio::time::timeout(HANG_GUARD, pool.run_package_for_tests(&name("alpha"), &job_text, &payload)).await
        });
        match result {
            Ok(Ok(text)) => serde_json::from_str(&text).unwrap_or_else(|error| panic!("{text} is not JSON: {error}")),
            Ok(Err(error)) => panic!("the job {job} failed: {error:?}"),
            Err(_) => panic!("the job {job} did not end in {HANG_GUARD:?}"),
        }
    }

    /// The role of the row `key`, or `None` when there is no row.
    fn role(&self, key: &str) -> Option<String> {
        let row = self.row(key)?;
        match row.get("role") {
            Some(Value::Text(role)) => Some(role.clone()),
            other => panic!("the row {key} has no role: {other:?}"),
        }
    }

    /// The row `key`, or `None` when there is no row.
    fn row(&self, key: &str) -> Option<Row> {
        self.db.get_record(&Authority::Full, &users(), &ferrobase_data::RowId::from(test_id(key))).unwrap()
    }

    /// The texts of the `alpha` and `beta` log lines of the seat rules, in their order.
    fn seat_lines(&self) -> Vec<String> {
        self.logs
            .captured()
            .events
            .iter()
            .filter(|event| {
                event.target == "ferrobase::server_code" && (event.message.starts_with("alpha ") || event.message.starts_with("beta "))
            })
            .map(|event| event.message.clone())
            .collect()
    }
}

/// The message of a `seat_refused` refusal; each other result fails the test.
fn refused(result: Result<impl std::fmt::Debug, WriteError>) -> String {
    match result {
        Err(WriteError::SeatRefused { message }) => message,
        other => panic!("not a seat refusal: {other:?}"),
    }
}

/// The JSON of a refusal whose message is JSON (the cases `shape` and `pure`).
fn refused_json(result: Result<impl std::fmt::Debug, WriteError>) -> Json {
    let message = refused(result);
    serde_json::from_str(&message).unwrap_or_else(|error| panic!("{message} is not JSON: {error}"))
}

/// Live rows: u1 (member), g1 (guest), su (admin, superuser); and d1 (member, disabled), which does not count.
fn seeded_rows() -> Vec<Op> {
    let mut su = user("su", "admin");
    su.insert("superuser".to_string(), Value::Bool(true));
    let mut d1 = user("d1", "member");
    d1.insert("disabled".to_string(), Value::Bool(true));
    vec![insert(user("u1", "member")), insert(user("g1", "guest")), insert(su), insert(d1)]
}

/// The seat context that `alpha` sent back for the row `key` (name `shape`), with `kind`, `old` and `actor`.
fn shape(key: &str, kind: &str, old: Json, actor: Json) -> Json {
    json!({
        "kind": kind,
        "user": {
            "id": test_id(key), "role": "member", "superuser": false, "disabled": false,
            "email": "shape@example.test", "username": "shape", "name": "shape",
        },
        "old": old,
        "actor": actor,
        "seats": { "live": 3, "superusers": 1, "byRole": { "member": 1, "guest": 1, "admin": 1 } },
        "db": "function",
    })
}

fn shape_row(key: &str) -> Row {
    let mut row = user(key, "member");
    row.insert("name".to_string(), text("shape"));
    row.insert("email".to_string(), text("shape@example.test"));
    row.insert("username".to_string(), text("shape"));
    row
}

/// S1. The context of a seat rule: the kind, the row after and before, the actor of each kind, and the counts of the live
/// rows without the target (a disabled row does not count). A refused write leaves no row.
#[test]
fn a_seat_rule_gets_the_kind_the_rows_the_actor_and_the_counts() {
    let server = server(seeded_rows());
    let created = refused_json(server.db.write_as(&Authority::Full, vec![insert(shape_row("s1"))]));
    assert_eq!(created, shape("s1", "create", Json::Null, json!({ "kind": "system" })));
    assert_eq!(server.role("s1"), None, "a refused insert leaves no row");

    let invite = SeatCause { kind: SeatKind::Invite, actor: SeatActor::Package(name("alpha")) };
    let invited = refused_json(server.db.system_write_seated(invite, |_| Ok(()), vec![insert(shape_row("s2"))], |_| Ok(())));
    assert_eq!(invited, shape("s2", "invite", Json::Null, json!({ "kind": "package", "name": "alpha" })));
    let setup = SeatCause { kind: SeatKind::Setup, actor: SeatActor::Cli };
    let set_up = refused_json(server.db.system_write_seated(setup, |_| Ok(()), vec![insert(shape_row("s3"))], |_| Ok(())));
    assert_eq!(set_up, shape("s3", "setup", Json::Null, json!({ "kind": "cli" })));

    // An update of d1 that enables it and names it `shape`: the old row is the disabled one, the actor the user.
    let alice = ferrobase_data::test_user(test_id("alice"), "member");
    let set: Row =
        [("disabled", Value::Bool(false)), ("name", text("shape")), ("email", text("shape@example.test")), ("username", text("shape"))]
            .into_iter()
            .map(|(field, value)| (field.to_string(), value))
            .collect();
    let update = Op::Update { collection: users(), id: ferrobase_data::RowId::from(test_id("d1")), set };
    let enabled = refused_json(server.db.write_as(&Authority::User(alice), vec![update]));
    let old = json!({
        "id": test_id("d1"), "role": "member", "superuser": false, "disabled": true,
        "email": null, "username": null, "name": "d1",
    });
    assert_eq!(enabled, shape("d1", "enable", old, json!({ "kind": "user", "id": test_id("alice") })));
    assert_eq!(server.role("d1").as_deref(), Some("member"));
}

/// S2. A seat rule is pure: each `db` call (of `ctx` and of the module), KV, `jobs.enqueue`, `secrets`, `tokens`, `fetch`,
/// `mail`, `push` and a timer throw `unavailable_here`; `config` works.
#[test]
fn a_seat_rule_has_no_db_no_kv_no_jobs_and_no_network() {
    let server = server(Vec::new());
    let mut row = user("p1", "member");
    row.insert("name".to_string(), text("pure"));
    let codes = refused_json(server.db.write_as(&Authority::Full, vec![insert(row)]));
    let unavailable = "ctxGet ctxUpdate dbGet dbFind dbCreate dbAs dbTransaction dbSql kvSet kvGet enqueue secrets tokens fetch mail mailLimits push timer";
    let mut expected: serde_json::Map<String, Json> =
        unavailable.split(' ').map(|key| (key.to_string(), json!("unavailable_here"))).collect();
    expected.insert("config".to_string(), json!(2));
    assert_eq!(codes, Json::Object(expected));
    assert_eq!(server.role("p1"), None);
}

/// S3. The value that a seat rule returns, and a change of its context, do not change the row; a pass writes the row as
/// the write gave it. Under the cap a member passes; at the cap a member is refused with the app's message, and a guest
/// passes.
#[test]
fn a_seat_rule_cannot_change_the_row_and_reject_refuses_with_its_message() {
    let server = server(vec![insert(user("u1", "member"))]);
    server.db.write_as(&Authority::Full, vec![insert(user("u2", "member"))]).unwrap();
    assert_eq!(server.role("u2").as_deref(), Some("member"), "the rule set ctx.user.role and returned a role: both are ignored");
    let stored = server.row("u2").unwrap();
    assert_eq!(stored.get("superuser"), Some(&Value::Bool(false)));

    let message = refused(server.db.write_as(&Authority::Full, vec![insert(user("u3", "member"))]));
    assert_eq!(message, "no free seat");
    assert_eq!(server.role("u3"), None);
    server.db.write_as(&Authority::Full, vec![insert(user("g1", "guest"))]).unwrap();
    assert_eq!(server.role("g1").as_deref(), Some("guest"));
}

/// S4. A throw that is not a `reject` fails the check closed: `seat_check_failed`, and no row.
#[test]
fn a_throw_of_a_seat_rule_fails_the_check() {
    let server = server(Vec::new());
    let mut row = user("b1", "member");
    row.insert("name".to_string(), text("boom"));
    assert!(matches!(server.db.write_as(&Authority::Full, vec![insert(row)]), Err(WriteError::SeatCheckFailed)));
    assert_eq!(server.role("b1"), None);
}

/// S5. A seat rule that never ends is stopped at the record limit: `seat_check_failed`, and no row. The writer goes on.
#[test]
fn a_seat_rule_that_never_ends_fails_the_check_at_the_record_limit() {
    let server = server(Vec::new());
    let mut row = user("l1", "member");
    row.insert("name".to_string(), text("loop"));
    let (sender, receiver) = std::sync::mpsc::channel();
    let db = server.db.clone();
    let writer = ferrobase_log::spawn_thread(move || {
        let _ = sender.send(db.write_as(&Authority::Full, vec![insert(row)]));
    });
    server.pool.wait_for_request_for_tests("mark:loop");
    server.timer.advance(Duration::from_secs(1));
    let result = support::within_guard(&receiver, "the end of the endless seat rule");
    writer.join().unwrap();
    assert!(matches!(result, Err(WriteError::SeatCheckFailed)), "{result:?}");
    assert_eq!(server.role("l1"), None);
    server.db.write_as(&Authority::Full, vec![insert(user("g1", "guest"))]).unwrap();
    assert_eq!(server.role("g1").as_deref(), Some("guest"), "the writer serves the next write");
}

/// S6. The rules of two packages run in the order of their registration, and the first refusal wins: `beta` runs after
/// `alpha` passed, and does not run after `alpha` refused.
#[test]
fn the_rules_of_two_packages_run_in_order_and_the_first_refusal_wins() {
    let server = server(Vec::new());
    let mut row = user("t1", "guest");
    row.insert("name".to_string(), text("beta"));
    assert_eq!(refused(server.db.write_as(&Authority::Full, vec![insert(row)])), "beta refused");
    assert_eq!(server.seat_lines(), ["alpha beta", "beta beta"]);
    let mut row = user("t2", "guest");
    row.insert("name".to_string(), text("both"));
    assert_eq!(refused(server.db.write_as(&Authority::Full, vec![insert(row)])), "alpha refused");
    assert_eq!(server.seat_lines(), ["alpha beta", "beta beta", "alpha both"], "beta does not run after alpha refused");
}

/// S7. A role change by a job's `db.update` is checked on the job's own session: under the cap it passes, over it the job
/// gets `seat_refused` with the app's message, and the role stays.
#[test]
fn a_job_role_change_over_the_cap_is_refused_and_under_it_passes() {
    let server = server(vec![insert(user("u1", "member")), insert(user("g1", "guest")), insert(user("g2", "guest"))]);
    assert_eq!(server.run("role", &json!({ "id": test_id("g1"), "role": "member" })), json!("passed"));
    assert_eq!(server.role("g1").as_deref(), Some("member"));
    let refused = server.run("role", &json!({ "id": test_id("g2"), "role": "member" }));
    assert_eq!(refused, json!({ "code": "seat_refused", "message": "no free seat" }));
    assert_eq!(server.role("g2").as_deref(), Some("guest"));
}

/// S8. A role change in `db.transaction` is checked: under the cap it commits, over it the transaction gets `seat_refused`.
#[test]
fn a_transaction_role_change_is_checked() {
    let server = server(vec![insert(user("u1", "member")), insert(user("g1", "guest")), insert(user("g2", "guest"))]);
    assert_eq!(server.run("txrole", &json!({ "id": test_id("g1"), "role": "member" })), json!("passed"));
    assert_eq!(server.role("g1").as_deref(), Some("member"));
    let refused = server.run("txrole", &json!({ "id": test_id("g2"), "role": "member" }));
    assert_eq!(refused, json!({ "code": "seat_refused", "message": "no free seat" }));
    assert_eq!(server.role("g2").as_deref(), Some("guest"));
}

/// S11. With one free write runtime (the test holds the other) and no queue wait, a job's users write and a
/// `db.transaction` users write pass under the cap: each is checked on the session that it holds. A second runtime for
/// the seat (`seat_session`) would find none free and get `Busy`, but that is ignored: the check uses the write's own
/// session, so it never gives `seat_check_failed` here. The data-layer test
/// `a_write_with_its_own_session_takes_no_seat_session` proves that no second session is asked for.
#[test]
fn a_job_and_a_transaction_check_the_seat_on_their_own_runtime() {
    let sizes = PoolSettings { write_runtimes: 2, queue_wait: Duration::ZERO, ..PoolSettings::default() };
    let server = server_with(vec![insert(user("g1", "guest")), insert(user("g2", "guest"))], false, sizes);
    let _held = server.pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"));
    assert_eq!(server.pool.counts().free_write, 1, "one write runtime is free: the one that the job's write takes");
    assert_eq!(server.run("role", &json!({ "id": test_id("g1"), "role": "member" })), json!("passed"));
    assert_eq!(server.run("txrole", &json!({ "id": test_id("g2"), "role": "member" })), json!("passed"));
    assert_eq!((server.role("g1").as_deref(), server.role("g2").as_deref()), (Some("member"), Some("member")));
}

/// S12. A seat rule that reaches the memory limit of its runtime fails the check closed: `seat_check_failed`, no row, and
/// a new runtime serves the next seat rule.
#[test]
fn a_seat_rule_out_of_memory_fails_the_check() {
    let server = server(Vec::new());
    let mut row = user("m1", "member");
    row.insert("name".to_string(), text("oom"));
    let result = server.db.write_as(&Authority::Full, vec![insert(row)]);
    assert!(matches!(result, Err(WriteError::SeatCheckFailed)), "{result:?}");
    assert_eq!(server.role("m1"), None);
    assert_eq!(server.pool.counts().write_recreations, 1, "the runtime that reached its limit was made again");
    server.db.write_as(&Authority::Full, vec![insert(user("u1", "member"))]).unwrap();
    assert_eq!(server.role("u1").as_deref(), Some("member"), "the next seat rule runs and passes");
}

/// S10. The sessions of the pool: a write of `users` gets its own session when the bundle has a seat rule (so it takes no
/// second runtime for the seat), and `seat_session` takes no runtime when the bundle has none, and is `Busy` after the
/// retire of the pool.
#[test]
fn the_pool_gives_seat_sessions_only_for_a_bundle_with_a_seat_rule() {
    let server = server(Vec::new());
    let pool: &dyn ServerCode = &*server.pool;
    let users_write = [insert(user("x1", "member"))];
    let other = [Op::Insert { collection: CollectionName::parse("beta/items").unwrap(), row: Row::new() }];
    assert!(pool.session(&users_write).unwrap().is_some(), "a users write of a bundle with a seat rule has its own session");
    assert!(pool.session(&other).unwrap().is_none(), "a write with no hook and no users op needs no session");
    assert!(pool.seat_session().unwrap().is_some());

    let plain = support::pool_with("jobs.define('j', () => 1)\n", support::pool_settings(2));
    let free = plain.counts().free_write;
    assert!(matches!(ServerCode::seat_session(&*plain), Ok(None)), "no seat rule: no session");
    assert_eq!(plain.counts().free_write, free, "no runtime was taken");
    assert!(ServerCode::session(&*plain, &users_write).unwrap().is_none(), "no seat rule: a users write needs no session");
    server.pool.retire();
    assert!(ServerCode::seat_session(&*server.pool).is_err(), "a retired pool answers Busy");
}

/// S13. The swap race of `db.transaction`: after a swap, `no_hooks_session` can serve a table with a seat rule. Its table
/// keeps the seat rules (they are never cleared like the other hooks), so a write that grants a seat calls the session,
/// which has no runtime, and the write fails closed with `seat_check_failed`; the role stays.
#[test]
fn a_session_with_no_runtime_keeps_the_seat_rules_and_fails_closed() {
    let server = server(vec![insert(user("g1", "guest"))]);
    server.pool.swap(bundle(false)).unwrap_or_else(|error| panic!("the swap failed: {error}"));
    let session = server.pool.no_hooks_session();
    assert!(!session.table().seat.is_empty(), "the session keeps the seat rules");
    let origin = Origin::new("swap-race".to_string(), None);
    let tx = server.db.transaction_for(origin, ferrobase_data::HookAuthority::Full, session).unwrap();
    let set: Row = [("role".to_string(), text("member"))].into_iter().collect();
    let grant = Op::Update { collection: users(), id: ferrobase_data::RowId::from(test_id("g1")), set };
    match tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![grant] }) {
        TxReply::Failed(error) => assert_eq!(error.code, "seat_check_failed", "{error:?}"),
        other => panic!("the seat grant was not refused: {other:?}"),
    }
    drop(tx);
    assert_eq!(server.role("g1").as_deref(), Some("guest"));
}

/// S9. A role change by the `db` of a `before` hook is checked on the hook's session (a seat call nested in the hook):
/// under the cap it passes, over it the hook catches `seat_refused`, and the role stays.
#[test]
fn a_hook_role_change_over_the_cap_is_refused_and_under_it_passes() {
    let server = server_with(
        vec![insert(user("u1", "member")), insert(user("g1", "guest")), insert(user("g2", "guest"))],
        true,
        PoolSettings { write_runtimes: 2, ..PoolSettings::default() },
    );
    assert_eq!(server.run("item", &json!({ "id": test_id("g1") })), json!("passed"));
    assert_eq!(server.role("g1").as_deref(), Some("member"));
    assert_eq!(server.run("item", &json!({ "id": test_id("g2") })), json!("seat_refused:no free seat"));
    assert_eq!(server.role("g2").as_deref(), Some("guest"));
}
