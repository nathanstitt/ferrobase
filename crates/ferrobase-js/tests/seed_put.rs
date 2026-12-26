//! `ctx.put` of a seed (plan 4d, Task 5, ruling 26): the reentrant write that creates a row, or updates a row that the seed
//! owns, and never changes a row that it does not own; and the seed requests `seed.owned` and `seed.mark`, which only the
//! transaction of a seed can send.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::seed::{SEED_EPOCH_MS, SeedSource, seed_row_id};
use ferrobase_data::{Authority, CollectionName, Database, Durability, Op, Options, PackageAccess, PackageName, Row, RowId, Schema, Value};
use ferrobase_js::seed::{
    SeedClockInfo, SeedEnv, SeedFuture, SeedRunInfo, SeedServiceError, SeedServices, SeedUser, SeedUserArgs, SeedUserListed,
};
use ferrobase_js::{Bundle, BundleModule, BundlePackage, CallError, Pool, PoolSettings};
use support::{Events, HANG_GUARD, TestTimer, collect_events, shared_settings, tokio_runtime_with};

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false }, "body": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The jobs of the tests: a job that sends the request of the seed as the test names it, inside `db.transaction`, and a job
/// that reads `_seeded` with raw SQL.
const PRELUDE: &str = "import { jobs, hooks, db, kv, __registerSeed as registerLoader } from 'ferrobase:server'
// The seed of a test is in the entry: its loader gives it at once.
const __registerSeed = (run) => registerLoader(async () => ({ default: run }))
// A hook of the table runs for a put: it changes the title `hook-me`.
hooks.before('demo/notes', 'create', ({ record }) => { if (record.title === 'hook-me') record.title = 'hooked' })
jobs.define('seed_in_tx', async ({ payload }) => {
    return await db.transaction(async () => {
        const text = JSON.stringify({ op: payload.op, name: 'test', view: 'tx', as: null, collection: 'demo/notes', id: 'x1' })
        const answer = JSON.parse(await __test.request(text))
        return answer.error?.code ?? 'answered'
    })
})
jobs.define('sql_seeded', async () => {
    try { await db.sql`SELECT * FROM _seeded`; return 'answered' } catch (error) { return error.code }
})
";

/// The services of a seed: none of them is used here (nor in `seed_clock.rs`).
pub(crate) struct NoServices;

impl SeedServices for NoServices {
    fn create_user(&self, _package: PackageName, _run: SeedRunInfo, _args: SeedUserArgs) -> SeedFuture<Result<SeedUser, SeedServiceError>> {
        Box::pin(async { Err(SeedServiceError::new("unavailable", "no users here")) })
    }

    fn user(&self, _email: String) -> SeedFuture<Result<Option<SeedUser>, SeedServiceError>> {
        Box::pin(async { Ok(None) })
    }

    fn users(
        &self,
        _seeded: Option<bool>,
        _after: Option<String>,
        _limit: u16,
    ) -> SeedFuture<Result<Vec<SeedUserListed>, SeedServiceError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn delete_user(&self, _package: PackageName, _run: SeedRunInfo, _email: String) -> SeedFuture<Result<bool, SeedServiceError>> {
        Box::pin(async { Ok(false) })
    }

    fn asset(&self, _package: PackageName, _path: String) -> SeedFuture<Result<Bytes, SeedServiceError>> {
        Box::pin(async { Err(SeedServiceError::new("not_found", "no assets here")) })
    }
}

/// A seed pool of the package `demo` on a database whose clock is the clock of the seed source of the environment `env`.
struct Seeded {
    _dir: tempfile::TempDir,
    runtime: tokio::runtime::Runtime,
    db: Arc<Database>,
    pool: Arc<Pool>,
    events: Events,
    env: &'static str,
}

fn seeded(seed_body: &str, env: &'static str) -> Seeded {
    let events = collect_events();
    let timer = TestTimer::held();
    let source = Arc::new(SeedSource::new(SEED_EPOCH_MS, env));
    let settings = PoolSettings { seed: Some(source.clone()), ..shared_settings(1, 4) };
    // `other` is installed and is no peer of `demo`.
    let mut schema = Schema::from_compiled(&name("demo"), SCHEMA).unwrap();
    schema.merge(Schema::from_compiled(&name("other"), SCHEMA).unwrap()).unwrap();
    let code = format!("{PRELUDE}{seed_body}");
    let bundle = Bundle {
        modules: vec![
            BundleModule { name: "server/demo.js".to_string(), code, map: None },
            BundleModule { name: "server/other.js".to_string(), code: "export {}\n".to_string(), map: None },
        ],
        packages: vec![
            BundlePackage { package: name("demo"), entry: "server/demo.js".to_string() },
            BundlePackage { package: name("other"), entry: "server/other.js".to_string() },
        ],
        access: PackageAccess::new(
            [(name("demo"), ferrobase_data::Peers::default()), (name("other"), ferrobase_data::Peers::default())].into_iter().collect(),
        ),
        grants: ferrobase_data::PackageGrants::app_code([name("demo"), name("other")]),
        build_id: "seed".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    };
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema.clone()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options =
        Options { durability: Durability::Off, hook_timer: timer, clock: source.clock(), seed: Some(source), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
    let ddl = data_support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    pool.attach_seed(Arc::new(NoServices));
    let runtime = tokio_runtime_with(&events);
    Seeded { _dir: dir, runtime, db, pool, events, env }
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

impl Seeded {
    /// The result of the run `run` of the seed of `demo`; a wait past `HANG_GUARD` fails the test.
    fn run(&self, run: i64) -> Result<(), CallError> {
        let clock = SeedClockInfo { day: "2026-01-01".to_string(), utc_offset_minutes: 0 };
        let info = SeedRunInfo { env: SeedEnv::parse(self.env).unwrap(), run, clock };
        let package = name("demo");
        let call = self.pool.run_seed(&package, info, Duration::from_secs(3600));
        match self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await }) {
            Ok(result) => result,
            Err(_) => panic!("the seed did not end in {HANG_GUARD:?}; counts {:?}", self.pool.counts()),
        }
    }

    /// The text that the job `job` of `demo` gives for `payload`.
    fn job(&self, job: &str, payload: &str) -> String {
        let package = name("demo");
        let call = self.pool.run_package_for_tests(&package, job, payload);
        match self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await }) {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => panic!("the job {job} failed: {error:?}"),
            Err(_) => panic!("the job {job} did not end in {HANG_GUARD:?}"),
        }
    }

    fn row(&self, id: &str) -> Option<Row> {
        self.db.get_record(&Authority::Full, &notes(), &RowId::from(id.to_string())).unwrap()
    }

    fn field(&self, id: &str, field: &str) -> Option<Value> {
        self.row(id).and_then(|row| row.get(field).cloned())
    }

    /// The (package, env, collection, id, run) of each row of `_seeded`, in order.
    fn marks(&self) -> Vec<(String, String, String, String, i64)> {
        self.db
            .with_writer(|conn| {
                let mut statement =
                    conn.prepare("SELECT package, env, collection, id, run FROM _seeded ORDER BY package, env, collection, id").unwrap();
                statement
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap()
            })
            .unwrap()
    }

    fn count(&self) -> usize {
        let rows = self.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap();
        rows.len()
    }

    fn logged(&self, text: &str) -> bool {
        self.events.all().iter().any(|event| event.message.contains(text))
    }
}

fn text(value: &str) -> Option<Value> {
    Some(Value::Text(value.to_string()))
}

/// The seed of K2: the first run puts a title and a body; a later run puts another title and no body. The run that comes
/// later is the one that finds the key of the first.
const PUT_TWICE: &str = "__registerSeed(async (ctx) => {
    const first = (await kv.get('ran')) === null
    await kv.set('ran', 1)
    const row = { id: ctx.id('n1'), title: first ? 'one' : 'two' }
    if (first) row.body = 'keep'
    await ctx.put('demo/notes', row)
})
";

/// K2: `ctx.put` creates a row and marks it; a second run updates the row that the seed owns, keeps a field that it does not
/// give, and raises `_version` and the run of the mark.
#[test]
fn put_creates_then_updates_its_own_row() {
    let server = seeded(PUT_TWICE, "test");
    let id = seed_row_id("demo", "test", "n1").unwrap();
    server.run(1).unwrap_or_else(|error| panic!("the first run failed: {error:?}"));
    assert_eq!(server.field(&id, "title"), text("one"));
    assert_eq!(server.field(&id, "_version"), Some(Value::Int(1)));
    let mark = |run: i64| vec![("demo".to_string(), "test".to_string(), "demo/notes".to_string(), id.clone(), run)];
    assert_eq!(server.marks(), mark(1));

    server.run(2).unwrap_or_else(|error| panic!("the second run failed: {error:?}"));
    assert_eq!(server.count(), 1, "the second run made the row again");
    assert_eq!(server.field(&id, "title"), text("two"));
    assert_eq!(server.field(&id, "body"), text("keep"), "a field that the put does not give keeps its value");
    assert_eq!(server.field(&id, "_version"), Some(Value::Int(2)));
    assert_eq!(server.marks(), mark(2));
}

/// K3: a row that a user made is never changed, and is never marked; a row that another environment or another package
/// seeded is not the seed's either. The twin is K2.
#[test]
fn put_never_changes_a_users_row() {
    let body = "__registerSeed(async (ctx) => {
    for (const id of ['n2', 'n3', 'n4']) {
        try {
            await ctx.put('demo/notes', { id: ctx.id(id), title: 'seed' })
            ctx.log.info('seed', id + ':answered')
        } catch (error) {
            ctx.log.info('seed', id + ':' + error.code)
        }
    }
})
";
    let server = seeded(body, "test");
    let (users, other_env, other_package) = (
        seed_row_id("demo", "test", "n2").unwrap(),
        seed_row_id("demo", "test", "n3").unwrap(),
        seed_row_id("demo", "test", "n4").unwrap(),
    );
    let made = |id: &str| Op::Insert {
        collection: notes(),
        row: [("id", id), ("title", "theirs")].iter().map(|(key, value)| ((*key).to_string(), Value::Text((*value).to_string()))).collect(),
    };
    server.db.system_write(vec![made(&users), made(&other_env), made(&other_package)], |_| Ok(())).unwrap();
    server.db.mark_seeded("demo", "demo", "demo/notes", &other_env, 1).unwrap();
    server.db.mark_seeded("other", "test", "demo/notes", &other_package, 1).unwrap();

    server.run(1).unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    for id in ["n2", "n3", "n4"] {
        assert!(server.logged(&format!("{id}:seed_row_not_seeded")), "{id}: {:?}", server.events.all());
    }
    for id in [&users, &other_env, &other_package] {
        assert_eq!(server.field(id, "title"), text("theirs"), "the row of another owner changed");
        assert_eq!(server.field(id, "_version"), Some(Value::Int(1)));
    }
    // Only the two marks that the test made are there: the seed marked no row that is not its own.
    let planted = |package: &str, env: &str, id: &str| (package.to_string(), env.to_string(), "demo/notes".to_string(), id.to_string(), 1);
    let mut expected = vec![planted("demo", "demo", &other_env), planted("other", "test", &other_package)];
    expected.sort();
    assert_eq!(server.marks(), expected);
}

/// The id of `ctx.put` is a text: the refusal is `invalid_row`, and no row is made. The twin is K2.
#[test]
fn put_needs_a_text_id() {
    let body = "__registerSeed(async (ctx) => {
    const codes = []
    const attempt = async (row) => { try { await ctx.put('demo/notes', row); codes.push('answered') } catch (error) { codes.push(error.code) } }
    await attempt({ title: 'no id' })
    await attempt({ id: 7, title: 'a number' })
    await attempt(null)
    ctx.log.info('seed', 'codes:' + codes.join(','))
})
";
    let server = seeded(body, "test");
    server.run(1).unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    assert!(server.logged("codes:invalid_row,invalid_row,invalid_row"), "{:?}", server.events.all());
    assert_eq!(server.count(), 0);
    assert!(server.marks().is_empty());
}

/// K5: the requests `seed.owned` and `seed.mark` are for the transaction of a seed. A job gets `unavailable_here` inside its
/// transaction, a seed gets it outside a transaction, and raw SQL cannot read `_seeded`. The twin is K2.
#[test]
fn seed_requests_only_in_a_seed_transaction() {
    let body = "__registerSeed(async (ctx) => {
    const codes = []
    for (const op of ['seed.owned', 'seed.mark']) {
        const text = JSON.stringify({ op, name: 'test', view: 'tx', as: null, collection: 'demo/notes', id: 'x1' })
        const answer = JSON.parse(await __test.request(text))
        codes.push(answer.error?.code ?? 'answered')
    }
    ctx.log.info('seed', 'outside:' + codes.join(','))
    try { await ctx.db.sql`SELECT * FROM _seeded` } catch (error) { ctx.log.info('seed', 'sql:' + error.code) }
})
";
    let server = seeded(body, "test");
    for op in ["seed.owned", "seed.mark"] {
        assert_eq!(server.job("seed_in_tx", &format!(r#"{{"op":"{op}"}}"#)), r#""unavailable_here""#, "{op}");
    }
    assert!(server.marks().is_empty(), "a job marked a row");

    server.run(1).unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    assert!(server.logged("outside:unavailable_here,unavailable_here"), "{:?}", server.events.all());
    assert!(server.logged("sql:forbidden_sql"), "{:?}", server.events.all());
    assert!(server.marks().is_empty(), "a seed marked a row outside a transaction");
    assert_eq!(server.job("sql_seeded", "null"), r#""forbidden_sql""#);
}

/// A put to a collection of a package that is not installed is `unknown_collection`, and to one of an installed package that
/// is no peer `collection_not_a_peer` (the request of `seed.mark` itself, too); nothing is marked.
#[test]
fn a_put_to_a_collection_that_is_not_its_own_marks_nothing() {
    let body = "__registerSeed(async (ctx) => {
    const codes = []
    for (const collection of ['ghost/notes', 'other/notes']) {
        try { await ctx.put(collection, { id: ctx.id('o1'), title: 'x' }); codes.push('answered') } catch (error) { codes.push(error.code) }
    }
    const text = JSON.stringify({ op: 'seed.mark', name: 'test', view: 'tx', as: null, collection: 'other/notes', id: 'x1' })
    await db.transaction(async () => { codes.push(JSON.parse(await __test.request(text)).error?.code) })
    ctx.log.info('seed', 'peer:' + codes.join(','))
})
";
    let server = seeded(body, "test");
    server.run(1).unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    assert!(server.logged("peer:unknown_collection,collection_not_a_peer,collection_not_a_peer"), "{:?}", server.events.all());
    assert!(server.marks().is_empty());
}

impl Seeded {
    fn seq(&self) -> i64 {
        self.db.with_writer(|conn| conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).unwrap()).unwrap()
    }
}

/// A run again that puts the same values changes no row: no `_version`, no sequence number (so no change reaches a client);
/// only the run of the mark goes up. The twin: a changed value is an update.
#[test]
fn a_put_of_the_same_values_changes_nothing() {
    let body = "__registerSeed(async (ctx) => {
    const second = (await kv.get('ran')) !== null
    if (!second) await kv.set('ran', 1)
    await ctx.put('demo/notes', { id: ctx.id('s1'), title: 'same', body: second ? 'changed' : 'b' })
    await ctx.put('demo/notes', { id: ctx.id('s2'), title: 'same' })
})
";
    let server = seeded(body, "test");
    server.run(1).unwrap_or_else(|error| panic!("the first run failed: {error:?}"));
    let (changing, unchanged) = (seed_row_id("demo", "test", "s1").unwrap(), seed_row_id("demo", "test", "s2").unwrap());
    let after_first = server.seq();
    server.run(2).unwrap_or_else(|error| panic!("the second run failed: {error:?}"));
    assert_eq!(server.field(&unchanged, "_version"), Some(Value::Int(1)), "an unchanged row was updated");
    assert_eq!(server.field(&changing, "_version"), Some(Value::Int(2)), "the twin: a changed value is an update");
    // The one update is the only commit with a number: the kv write and the marks have none.
    assert_eq!(server.seq(), after_first + 1, "a put of the same values took a sequence number");
    let runs: Vec<i64> = server.marks().iter().map(|mark| mark.4).collect();
    assert_eq!(runs, [2, 2], "the run of each mark goes up");
}

/// `row.id` is read one time: a getter that gives other ids cannot create one row and mark another.
#[test]
fn a_getter_cannot_split_the_id_of_a_put() {
    let body = "__registerSeed(async (ctx) => {
    let reads = 0
    const ids = [ctx.id('g1'), ctx.id('g2'), ctx.id('g3')]
    const row = { title: 'getter' }
    Object.defineProperty(row, 'id', { enumerable: true, get() { return ids[reads++ % 3] } })
    await ctx.put('demo/notes', row)
    ctx.log.info('seed', 'reads:' + reads)
})
";
    let server = seeded(body, "test");
    server.run(1).unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    let rows = server.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap();
    assert_eq!(rows.len(), 1);
    let created = rows[0].get("id").cloned();
    let marks = server.marks();
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert_eq!(created, Some(Value::Text(marks[0].3.clone())), "the row and its mark have two ids");
    assert!(server.logged("reads:1"), "{:?}", server.events.all());
}

/// The hooks and the validation of the collection apply to a put, as the plan rules. The twin: a title that no hook changes.
#[test]
fn hooks_and_validation_apply_to_a_put() {
    let body = "__registerSeed(async (ctx) => {
    await ctx.put('demo/notes', { id: ctx.id('h1'), title: 'hook-me' })
    await ctx.put('demo/notes', { id: ctx.id('h2'), title: 'plain' })
    try { await ctx.put('demo/notes', { id: ctx.id('h3'), title: 7 }) } catch (error) { ctx.log.info('seed', 'invalid:' + error.code) }
})
";
    let server = seeded(body, "test");
    server.run(1).unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    assert_eq!(server.field(&seed_row_id("demo", "test", "h1").unwrap(), "title"), text("hooked"));
    assert_eq!(server.field(&seed_row_id("demo", "test", "h2").unwrap(), "title"), text("plain"));
    assert!(server.logged("invalid:invalid_row"), "{:?}", server.events.all());
    assert_eq!(server.marks().len(), 2, "a refused put left a mark");
}
