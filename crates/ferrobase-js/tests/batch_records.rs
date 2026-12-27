//! G118 part 1 and G121-(1): `db.batch` reads and returns no record, and `create` and `update` with `{ record: false }`
//! read and return none. So a write beside large stored `json` values does not parse them into the call: an offboard
//! hook at the default runtime memory (bars B1 and B3), and a job at the memory of a shared call. The stored answer of
//! a job key of such a write has no rows, and a run again gets none.
//!
//! Test rules: no sleep, no poll, no time bound; `HANG_GUARD` is a failure path only. The pool and the writer share a
//! held timer: no limit comes by real time.
use crate::data_support;
use crate::events;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    AuthGuard, Authority, CollectionName, Database, Durability, HookLimits, OffboardParties, OffboardPlan, OffboardReport, OffboardTarget,
    OffboardUser, Op, Options, PackageAccess, PackageName, Row, RowId, Schema, ServerCode, Value, WriteError, test_id,
};
use ferrobase_js::{CallError, Pool, PoolSettings};
use serde_json::{Value as Json, json};
use support::{TestTimer, bundle, tokio_runtime, within_guard};

/// The private tables of auth and the guarded `users` columns, as in `tests/offboard.rs`.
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
"#;

const CORE: &str = r#"{
    "formatVersion": 6,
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

/// `notes/notes`: a small field, `owner`, and the json field `data` that holds the large values. `owner` is no reassign
/// field: the core reassign runs before the main hook, so with it the hook would find no row to move.
const NOTES: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "relation", "target": "users", "onDelete": "restrict", "required": false },
                "data": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { hooks, jobs, db, routes, newId } from 'ferrobase:server'\n";

/// The hooks and the calls of the tests. The offboard hook takes the ids of the leaver's notes from an aggregate, as
/// TinyCld's `offboardRules` does with no `find`, and changes them in one batch.
const CODE: &str = "
hooks.offboard(async (ctx) => {
    const groups = await ctx.db.aggregate('notes/notes', {
        where: { owner: { _eq: ctx.user.id } },
        groupBy: ['id'],
        measures: [{ fn: 'count', as: 'n' }],
    })
    const ids = groups.map((group) => group.group[0])
    const set = ctx.options.case === 'owner' ? { owner: ctx.to.id } : { title: 'x' }
    const result = await ctx.db.batch(ids.map((id) => ({ update: 'notes/notes', id, set })))
    if (result !== undefined) throw new Error('db.batch gave a value')
})
// A throw of a route is the body `{ thrown }`, so that a test shows it.
const answered = (run) => async (_request, ctx) => {
    try {
        return await run(ctx)
    } catch (error) {
        return Response.json({ thrown: `${error.name}: ${error.message}`, code: error.code })
    }
}
routes.get('/records', answered(async (ctx) => {
    const db = ctx.admin.db
    const made = await db.create('notes/notes', { title: 'a' })
    const changed = await db.update('notes/notes', made.id, { title: 'b' })
    const batched = await db.batch([
        { create: 'notes/notes', record: { title: 'c' } },
        { update: 'notes/notes', id: made.id, set: { title: 'd' } },
    ])
    const inTx = await db.transaction(async (tx) => {
        const made = await tx.create('notes/notes', { title: 'e' })
        const changed = await tx.update('notes/notes', made.id, { title: 'f' })
        const batched = await tx.batch([{ update: 'notes/notes', id: made.id, set: { title: 'g' } }])
        return { made: [made.title, made._version], changed: [changed.title, changed._version, changed.id === made.id], batched: batched === undefined }
    })
    return Response.json({
        made: [made.title, made._version, typeof made.id],
        changed: [changed.title, changed._version, changed.id === made.id],
        batched: batched === undefined,
        inTx,
    })
}), { public: true })
routes.get('/no-record', answered(async (ctx) => {
    const db = ctx.admin.db
    const id = newId()
    const made = await db.create('notes/notes', { id, title: 'h' }, { record: false })
    const changed = await db.update('notes/notes', id, { title: 'i' }, { record: false })
    const inTx = await db.transaction(async (tx) => {
        const id = newId()
        const made = await tx.create('notes/notes', { id, title: 'j' }, { record: false })
        const changed = await tx.update('notes/notes', id, { title: 'k' }, { record: false })
        return [made === undefined, changed === undefined]
    })
    return Response.json({ made: made === undefined, changed: changed === undefined, inTx })
}), { public: true })
jobs.define('batched', async ({ payload }) => {
    const result = await db.batch([
        { create: 'notes/notes', record: { title: 'made' } },
        { update: 'notes/notes', id: payload.id, set: { title: 'changed' } },
    ])
    return result === undefined ? 'undefined' : result
})
jobs.define('updated', async ({ payload }) => {
    const record = await db.update('notes/notes', payload.id, { title: 'updated' })
    return [record.id, record.title, record._version]
})
jobs.define('large', async ({ payload }) => {
    await db.update('notes/notes', payload.id, { title: 'x' }, { record: false })
    const made = await db.create('notes/notes', { title: 'y' })
    return made.title
})
jobs.define('no-record', async ({ payload }) => {
    const changed = await db.update('notes/notes', payload.id, { title: 'nr' }, payload.record ? undefined : { record: false })
    const made = await db.create('notes/notes', { title: 'nr-made' }, { record: false })
    return [changed === undefined ? 'undefined' : changed.title, made === undefined ? 'undefined' : made.title]
})
jobs.define('options', async ({ payload }) => {
    const out = {}
    const attempt = async (label, run) => {
        try {
            await run()
            out[label] = 'worked'
        } catch (error) {
            out[label] = `${error.name}: ${error.message}`
        }
    }
    const id = payload.id
    await attempt('zero', () => db.update('notes/notes', id, { title: 'q' }, { record: 0 }))
    await attempt('records', () => db.update('notes/notes', id, { title: 'q' }, { records: false }))
    await attempt('createRecords', () => db.create('notes/notes', { title: 'q' }, { records: false }))
    await attempt('batch', () => db.batch([{ update: 'notes/notes', id, set: { title: 'q' } }], { record: false }))
    await attempt('delete', () => db.delete('notes/notes', id, { record: false }))
    await attempt('transaction', () => db.transaction(async () => 1, { record: false }))
    await attempt('inherited', () => db.update('notes/notes', id, { title: 'inherited' }, Object.create({ key: 'not a key' })))
    return out
})
// G121-(2): the record of a committed update does not fit in the call; the job catches the error and goes on.
const catchNotSent = async (id) => {
    try {
        await db.update('notes/notes', id, { title: 'x' })
        return 'sent'
    } catch (e) {
        const made = await db.create('notes/notes', { title: e.code + ':' + typeof e.seq })
        return made.title
    }
}
jobs.define('catch', async ({ payload }) => catchNotSent(payload.id))
jobs.define('catch-again', async ({ payload }) => {
    const title = await catchNotSent(payload.id)
    if (payload.fail) throw new Error('again')
    return title
})
// The update leaves the large title in the record. The job catches the error and goes on with a create.
jobs.define('not-sent-data', async ({ payload }) => {
    try {
        await db.update('notes/notes', payload.id, { data: { a: 1 } })
        return ['sent']
    } catch (e) {
        await db.create('notes/notes', { title: 'after' })
        return [e.code, e.seq, e.message]
    }
})
// The parse path: the reply of 1 MiB of `{}` fits the guard, and its parse runs out of memory.
jobs.define('parse-message', async ({ payload }) => {
    try {
        await db.update('notes/notes', payload.id, { title: 'x' })
        return ['sent']
    } catch (e) {
        return [e.code, e.seq, e.message]
    }
})
// The create at order 0 has the values of the payload: a run again with other values diverges there. The update
// after it is answered with `diverged: true`.
jobs.define('diverge', async ({ payload }) => {
    await db.create('notes/notes', { title: payload.first })
    if (payload.fail) throw new Error('again')
    try {
        await db.update('notes/notes', payload.id, { data: { a: 1 } })
        return ['sent']
    } catch (e) {
        return [e.code, e.seq]
    }
})
// As `diverge`, with a raw read after the divergence: the job returns the answer text of serve_outside as it is.
jobs.define('diverge-read', async ({ payload }) => {
    await db.create('notes/notes', { title: payload.first })
    if (payload.fail) throw new Error('again')
    return await __test.request(JSON.stringify({ op: 'get', name: 'x', view: 'global', as: null, collection: 'notes/notes', id: payload.id }))
})
// A record with text that is not ASCII reads back equal (the reply escapes it as \\uXXXX).
jobs.define('non-ascii', async ({ payload }) => {
    const made = await db.create('notes/notes', { title: payload.text, data: { text: payload.text } })
    const changed = await db.update('notes/notes', made.id, { title: payload.text + payload.text })
    return [made.title, made.data.text, changed.title]
})
jobs.define('in-tx', async ({ payload }) => {
    await db.transaction(async (tx) => {
        await tx.update('notes/notes', payload.id, { title: 'x' })
    })
    return 'committed'
})
routes.get('/not-sent/:id', async (_request, ctx) => {
    try {
        await ctx.admin.db.update('notes/notes', ctx.params.id, { title: 'x' })
        return Response.json({ code: 'sent' })
    } catch (e) {
        return Response.json({ code: e.code, seq: e.seq, own: Object.hasOwn(e, 'seq') })
    }
}, { public: true })
";

/// The job id of the tests: a ULID, as the id of each row of `_jobs` is.
const JOB: &str = "01JKBATCHRECXRDS0000000000";

/// The rows of bars B1 and B3, each with 1 MiB of json text.
const ROWS: usize = 20;
/// The least length of a large json text.
const TEXT_BYTES: usize = 1024 * 1024;

fn package() -> PackageName {
    PackageName::parse("notes").unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&package(), NOTES).unwrap()).unwrap();
    schema
}

fn users() -> CollectionName {
    CollectionName::parse("users").unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

/// A json array of `item` repeated, of at least [`TEXT_BYTES`] bytes.
fn large_json(item: &str) -> String {
    let items = TEXT_BYTES.div_ceil(item.len() + 1);
    let mut json = String::with_capacity(items * (item.len() + 1) + 2);
    json.push('[');
    for place in 0..items {
        if place > 0 {
            json.push(',');
        }
        json.push_str(item);
    }
    json.push(']');
    json
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
}

/// The server of `CODE`: the users `leaver` and `heir`, at the default runtime memory (128 MiB for a hook) and 16 MiB
/// for a call on a shared thread.
fn server() -> Server {
    // The cause of a failed offboard step is only in the writer's `offboard_failed` event.
    events::start();
    let timer = TestTimer::held();
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 4 * support::CALL_MEMORY,
        ..PoolSettings::default()
    };
    let pool = Pool::start_with_timer(bundle(&format!("{PRELUDE}{CODE}")), Arc::new(schema()), settings, timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer,
        hook_limits: HookLimits { wall: Duration::from_secs(600), ..HookLimits::default() },
        packages: Some(Arc::new(PackageAccess::single(package()))),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(PRIVATE_DDL))).unwrap().unwrap();
    db.guard_auth(GUARD).unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let leaver = row(&[("id", text(&test_id("leaver"))), ("name", text("Lee")), ("role", text("member"))]);
    let heir = row(&[("id", text(&test_id("heir"))), ("name", text("Hal")), ("role", text("admin"))]);
    let ops = vec![Op::Insert { collection: users(), row: leaver }, Op::Insert { collection: users(), row: heir }];
    db.system_write(ops, |_| Ok(())).unwrap();
    Server { _dir: dir, db, pool }
}

impl Server {
    /// Adds the notes `ids` of the leaver; with `json`, raw SQL then writes it as the `data` of each, so that no parse
    /// of the seed is in the test.
    fn seed(&self, ids: &[String], json: Option<String>) {
        let ops = ids
            .iter()
            .map(|id| Op::Insert { collection: notes(), row: row(&[("id", text(id)), ("owner", text(&test_id("leaver")))]) })
            .collect();
        self.db.system_write(ops, |_| Ok(())).unwrap();
        let Some(json) = json else { return };
        let ids = ids.to_vec();
        self.db
            .with_writer(move |conn| -> rusqlite::Result<()> {
                for id in &ids {
                    conn.execute("UPDATE notes_notes SET data = ?1 WHERE id = ?2", [json.as_str(), id.as_str()])?;
                }
                Ok(())
            })
            .unwrap()
            .unwrap();
    }

    /// Raw SQL writes `title` as the title of the note `id`.
    fn set_title(&self, id: &str, title: String) {
        let id = id.to_string();
        self.db
            .with_writer(move |conn| conn.execute("UPDATE notes_notes SET title = ?1 WHERE id = ?2", [title.as_str(), id.as_str()]))
            .unwrap()
            .unwrap();
    }

    /// The title of the note `id`.
    fn title_of(&self, id: &str) -> Option<String> {
        let id = id.to_string();
        self.db.read_for_tests(move |conn| conn.query_row("SELECT title FROM notes_notes WHERE id = ?1", [id], |row| row.get(0))).unwrap()
    }

    /// A user delete of the leaver with the options `options`, and with the new owner `heir` when `to_heir`.
    fn delete(&self, options: Json, to_heir: bool) -> Result<OffboardReport, WriteError> {
        let session = self.pool.offboard_session().map_err(|_| WriteError::Busy)?;
        let Json::Object(options) = options else { panic!("the options must be an object") };
        let leaver =
            OffboardUser { id: test_id("leaver").into(), name: "Lee".to_string(), email: None, username: None, role: "member".to_string() };
        let to = to_heir.then(|| OffboardTarget { id: test_id("heir").into(), name: "Hal".to_string(), role: "admin".to_string() });
        let parties = OffboardParties { leaver, to, actor: None, options, dry_run: false, self_delete: false };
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

    /// The number of notes whose `column` is `value`.
    fn count_where(&self, column: &'static str, value: &str) -> i64 {
        let value = value.to_string();
        self.db
            .read_for_tests(move |conn| {
                // The column name is one of the static names of the tests, never input.
                let sql = match column {
                    "title" => "SELECT count(*) FROM notes_notes WHERE title = ?1",
                    _ => "SELECT count(*) FROM notes_notes WHERE owner = ?1",
                };
                conn.query_row(sql, [value], |row| row.get(0))
            })
            .unwrap()
    }

    /// The `answer` and `created` of each job key (`_writes` with the empty user), in the order of their commits.
    fn job_keys(&self) -> Vec<(Option<String>, Option<String>)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT answer, created FROM _writes WHERE user = '' ORDER BY seq, key")?;
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
            })
            .unwrap()
    }

    /// The id of the one note whose title is `title`.
    fn id_of(&self, title: &str) -> String {
        let title = title.to_string();
        self.db
            .read_for_tests(move |conn| conn.query_row("SELECT id FROM notes_notes WHERE title = ?1", [title], |row| row.get(0)))
            .unwrap()
    }

    /// One run of the job `name` with `payload` as a run of the job `JOB`, and its result.
    fn run(&self, name: &str, payload: &Json) -> Result<String, CallError> {
        let runtime = tokio_runtime();
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, job, payload) = (self.pool.clone(), name.to_string(), payload.to_string());
        ferrobase_log::spawn_on(runtime.handle(), async move {
            let _ = sender.send(pool.run_job_for_tests(JOB, &job, &payload).await);
        });
        within_guard(&receiver, &format!("the end of a run of {name}"))
    }

    /// The body of the answer of the public route `GET path` as JSON; each other answer fails the test.
    fn route(&self, path: &str) -> Json {
        let matched = match self.pool.find_route("notes", "GET", path) {
            ferrobase_js::RouteLookup::Found(found) => found,
            other => panic!("GET {path} finds no route: {other:?}"),
        };
        let request = ferrobase_js::RouteRequest {
            matched,
            method: "GET".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: None,
            client: None,
            body: None,
            request_id: "request-1".to_string(),
            session_slot: None,
        };
        let limits =
            ferrobase_js::RouteLimits { call: support::HOUR, call_wall: support::HOUR, stream_call: support::HOUR, wait: support::HOUR };
        let pool = self.pool.clone();
        let answer = tokio_runtime().block_on(async move {
            tokio::time::timeout(support::HANG_GUARD, pool.route(request, limits)).await.expect("an answer in HANG_GUARD")
        });
        match answer {
            ferrobase_js::RouteResponse::Head { status: 200, body: ferrobase_js::RouteResponseBody::Bytes(bytes), .. } => {
                serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("GET {path}: the body is not JSON: {error}"))
            }
            ferrobase_js::RouteResponse::Head { status, .. } => panic!("GET {path}: status {status} or a body that is not bytes"),
            ferrobase_js::RouteResponse::Error { status, code, message, .. } => panic!("GET {path}: {status} {code}: {message}"),
        }
    }
}

/// The causes of the failed offboard steps of `notes` so far: the message of a failed delete of bars B1 and B3.
fn offboard_causes() -> Vec<String> {
    events::with_field("event", "offboard_failed")
        .into_iter()
        .filter(|event| event.fields.get("package").is_some_and(|package| package == "notes"))
        .filter_map(|event| event.fields.get("cause").cloned())
        .collect()
}

/// The ids of the rows of bars B1 and B3.
fn large_ids() -> Vec<String> {
    (0..ROWS).map(|n| test_id(&format!("n{n}"))).collect()
}

fn json_of(result: Result<String, CallError>) -> Json {
    let text = result.unwrap_or_else(|error| panic!("the run failed: {error:?}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("the result {text} is not JSON: {error}"))
}

/// Bar B1: in an offboard hook at the default runtime memory, a batch of 20 updates of a small field on 20 rows that
/// each hold 1 MiB of json text passes. With a record of each update in the answer, it ran out of memory at 4.
#[test]
fn a_batch_of_20_updates_beside_large_json_passes_in_an_offboard_hook() {
    let server = server();
    server.seed(&large_ids(), Some(large_json(r#"{"a":1}"#)));
    let report = server.delete(json!({ "case": "title" }), false);
    assert!(report.is_ok(), "the delete commits: {report:?}; causes: {:?}", offboard_causes());
    assert_eq!(server.count_where("title", "x"), i64::try_from(ROWS).unwrap(), "each row has the new title");
}

/// Bar B3: the same hook moves `owner` to the new owner, as `offboardRules` does; the delete with the new owner commits.
#[test]
fn a_batch_moves_the_owner_as_offboard_rules_does() {
    let server = server();
    server.seed(&large_ids(), Some(large_json(r#"{"a":1}"#)));
    let report = server.delete(json!({ "case": "owner" }), true);
    assert!(report.is_ok(), "the delete commits: {report:?}; causes: {:?}", offboard_causes());
    assert_eq!(server.count_where("owner", &test_id("heir")), i64::try_from(ROWS).unwrap(), "each row has the heir");
}

/// `db.batch` gives `undefined` outside and inside a transaction; `create` and `update` give the record as before.
#[test]
fn batch_gives_undefined_and_create_gives_the_record() {
    let server = server();
    assert_eq!(
        server.route("/records"),
        json!({
            "made": ["a", 1, "string"],
            "changed": ["b", 2, true],
            "batched": true,
            "inTx": { "made": ["e", 1], "changed": ["f", 2, true], "batched": true },
        })
    );
    assert_eq!(server.count_where("title", "c"), 1, "the create of the batch is stored");
    assert_eq!(server.count_where("title", "d"), 1, "the update of the batch is stored");
    assert_eq!(server.count_where("title", "g"), 1, "the batch of the transaction is stored");
}

/// The stored answer of a job key of a batch has no rows, and `_writes.created` still has the create of the batch (a
/// run after a divergence finds the rows of the run there). A run again writes nothing new; an update key still stores
/// and gives the record.
#[test]
fn the_stored_answer_of_a_job_batch_key_has_no_rows() {
    let server = server();
    let id = test_id("b1");
    server.seed(std::slice::from_ref(&id), None);
    assert_eq!(server.run("batched", &json!({ "id": id })), Ok("\"undefined\"".to_string()));
    let made = server.id_of("made");
    let keys = server.job_keys();
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert_eq!(keys[0].0.as_deref(), Some("[]"), "the answer of the batch key has no rows");
    let created: Json = serde_json::from_str(keys[0].1.as_deref().expect("the key keeps the creates")).unwrap();
    assert_eq!(created, json!([["notes/notes", made]]));
    let seq = server.db.seq().unwrap();
    assert_eq!(server.run("batched", &json!({ "id": id })), Ok("\"undefined\"".to_string()), "a run again");
    assert_eq!(server.db.seq().unwrap(), seq, "a run again commits nothing");
    assert_eq!(server.count_where("title", "made"), 1, "a run again makes no row");

    let server = self::server();
    server.seed(std::slice::from_ref(&id), None);
    let first = json_of(server.run("updated", &json!({ "id": id })));
    assert_eq!(first, json!([id, "updated", 2]));
    let keys = server.job_keys();
    let answer: Json = serde_json::from_str(keys[0].0.as_deref().expect("an update key stores its answer")).unwrap();
    assert_eq!(answer[0]["title"], "updated", "the answer of an update key has its record: {answer}");
    let seq = server.db.seq().unwrap();
    assert_eq!(json_of(server.run("updated", &json!({ "id": id }))), first, "a run again gets the stored record");
    assert_eq!(server.db.seq().unwrap(), seq, "a run again commits nothing");
}

/// G121 test 1: in a job (16 MiB), an update with `{ record: false }` of a row that holds 1 MiB of `{}` objects, then a
/// create, passes on the first run. With the record, its parse ran the call out of memory.
#[test]
fn a_job_update_with_no_record_beside_large_json_then_a_create_passes() {
    let server = server();
    let id = test_id("big");
    server.seed(std::slice::from_ref(&id), Some(large_json("{}")));
    assert_eq!(server.run("large", &json!({ "id": id })), Ok("\"y\"".to_string()));
    assert_eq!(server.count_where("title", "x"), 1, "the update is stored");
    assert_eq!(server.count_where("title", "y"), 1, "the create is stored");
}

/// `create` and `update` with `{ record: false }` give `undefined`, outside and inside a transaction; the rows are written.
#[test]
fn create_and_update_with_no_record_give_undefined() {
    let server = server();
    assert_eq!(server.route("/no-record"), json!({ "made": true, "changed": true, "inTx": [true, true] }));
    assert_eq!(server.count_where("title", "i"), 1, "the update outside a transaction is stored");
    assert_eq!(server.count_where("title", "k"), 1, "the update in the transaction is stored");
}

/// The stored answer of a job update with `{ record: false }` is `[]`; the key of a create with `{ record: false }` keeps
/// the create in `_writes.created`.
#[test]
fn the_stored_answer_of_a_job_update_with_no_record_is_empty() {
    let server = server();
    let id = test_id("u1");
    server.seed(std::slice::from_ref(&id), None);
    assert_eq!(json_of(server.run("no-record", &json!({ "id": id, "record": false }))), json!(["undefined", "undefined"]));
    let made = server.id_of("nr-made");
    let keys = server.job_keys();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert_eq!(keys[0].0.as_deref(), Some("[]"), "the answer of the update key");
    assert_eq!(keys[1].0.as_deref(), Some("[]"), "the answer of the create key");
    let created: Json = serde_json::from_str(keys[1].1.as_deref().expect("the create key keeps the create")).unwrap();
    assert_eq!(created, json!([["notes/notes", made]]));
}

/// A run again of a key with `{ record: false }` gives no rows and writes nothing, also when the key stores the record
/// of a first run that asked for it (`records` is not in the hash of the key).
#[test]
fn a_run_again_of_a_key_with_no_record_gives_no_rows() {
    let server = server();
    let id = test_id("r1");
    server.seed(std::slice::from_ref(&id), None);
    assert_eq!(json_of(server.run("no-record", &json!({ "id": id, "record": false }))), json!(["undefined", "undefined"]));
    let seq = server.db.seq().unwrap();
    assert_eq!(json_of(server.run("no-record", &json!({ "id": id, "record": false }))), json!(["undefined", "undefined"]));
    assert_eq!(server.db.seq().unwrap(), seq, "a run again commits nothing");
    assert_eq!(server.count_where("title", "nr-made"), 1, "a run again makes no row");

    let server = self::server();
    server.seed(std::slice::from_ref(&id), None);
    assert_eq!(json_of(server.run("no-record", &json!({ "id": id, "record": true }))), json!(["nr", "undefined"]));
    let stored: Json = serde_json::from_str(server.job_keys()[0].0.as_deref().unwrap()).unwrap();
    assert_eq!(stored[0]["title"], "nr", "the first run stored the record: {stored}");
    let seq = server.db.seq().unwrap();
    assert_eq!(json_of(server.run("no-record", &json!({ "id": id, "record": false }))), json!(["undefined", "undefined"]));
    assert_eq!(server.db.seq().unwrap(), seq, "a run again commits nothing");
}

/// The write options are checked: `record` takes a boolean, an unknown key is a `TypeError` that names the key and the
/// options, and `record` on `batch`, `delete` and `db.transaction` (which give no record) is a `TypeError`. Nothing of
/// a refused call is written. A `key` on the prototype of the options is not read.
#[test]
fn the_record_option_is_checked() {
    let server = server();
    let id = test_id("o1");
    server.seed(std::slice::from_ref(&id), None);
    let out = json_of(server.run("options", &json!({ "id": id })));
    let message = |label: &str| out[label].as_str().unwrap_or_else(|| panic!("no result for {label}: {out}")).to_string();
    for label in ["zero", "records", "createRecords", "batch", "delete", "transaction"] {
        assert!(message(label).starts_with("TypeError: "), "{label}: {out}");
    }
    assert!(message("zero").contains("record must be true or false"), "{out}");
    for label in ["records", "createRecords"] {
        assert!(message(label).contains("records is not an option of a write"), "{label}: {out}");
        assert!(message(label).contains("the options are key and record"), "{label}: {out}");
    }
    for label in ["batch", "delete", "transaction"] {
        assert!(message(label).contains("record is not an option here"), "{label}: {out}");
        assert!(message(label).contains("the options are key"), "{label}: {out}");
    }
    assert_eq!(server.count_where("title", "q"), 0, "a refused call writes nothing");
    assert_eq!(message("inherited"), "worked", "a key on the prototype is no key of the write: {out}");
    assert_eq!(server.count_where("title", "inherited"), 1);
    assert!(server.db.get_record(&Authority::Full, &notes(), &RowId::from(id)).unwrap().is_some(), "the refused delete left the row");
}

/// The title that the catch of `catchNotSent` gives to its new row.
const NOT_SENT: &str = "written_not_sent:number";

/// G121 test 2: in a job (16 MiB), an update with the record of a row that holds 1 MiB of `{}` objects commits, and its
/// record does not fit in the call. The job catches `written_not_sent` with a number `seq`, and creates a row.
#[test]
fn a_job_catches_written_not_sent_and_creates_a_row() {
    let server = server();
    let id = test_id("big");
    server.seed(std::slice::from_ref(&id), Some(large_json("{}")));
    assert_eq!(server.run("catch", &json!({ "id": id })), Ok(format!("\"{NOT_SENT}\"")));
    assert_eq!(server.title_of(&id).as_deref(), Some("x"), "the update is stored");
    assert_eq!(server.count_where("title", NOT_SENT), 1, "the create of the catch is stored");
}

/// Ruling R20: a run again of the job gets the same `written_not_sent` from the stored answer of the key, and the create
/// of its catch replays: nothing is written again.
#[test]
fn a_run_again_gets_the_same_written_not_sent() {
    let server = server();
    let id = test_id("big");
    server.seed(std::slice::from_ref(&id), Some(large_json("{}")));
    let first = server.run("catch-again", &json!({ "id": id, "fail": true }));
    assert!(matches!(&first, Err(CallError::Thrown { message, .. }) if message == "again"), "{first:?}");
    let made = server.id_of(NOT_SENT);
    let seq = server.db.seq().unwrap();
    assert_eq!(server.run("catch-again", &json!({ "id": id, "fail": false })), Ok(format!("\"{NOT_SENT}\"")));
    assert_eq!(server.db.seq().unwrap(), seq, "a run again commits nothing");
    let record = server.db.get_record(&Authority::Full, &notes(), &RowId::from(id.clone())).unwrap().expect("the row");
    assert_eq!(record.get("title"), Some(&text("x")));
    assert_eq!(record.get("_version"), Some(&Value::Int(2)), "the update is written once");
    assert_eq!(server.count_where("title", NOT_SENT), 1, "the create of the catch is written once");
    assert_eq!(server.id_of(NOT_SENT), made, "the id of the create comes from the run");
}

/// A route that updates the row with `ctx.admin.db` catches `written_not_sent`; its own property `seq` is the sequence
/// of the commit of the update.
#[test]
fn a_route_catches_written_not_sent_with_the_seq() {
    let server = server();
    let id = test_id("big");
    server.seed(std::slice::from_ref(&id), Some(large_json("{}")));
    let answer = server.route(&format!("/not-sent/{id}"));
    let seq = server.db.seq().unwrap();
    assert_eq!(answer, json!({ "code": "written_not_sent", "seq": seq, "own": true }));
    assert_eq!(server.title_of(&id).as_deref(), Some("x"), "the update is stored");
}

/// Ruling R17: a write reply text longer than half the call memory is not sent: Rust answers `written_not_sent` with
/// no rows. Here the row holds a text of 9 MiB, and the call has 16 MiB.
#[test]
fn a_reply_longer_than_half_the_call_memory_is_not_sent() {
    let server = server();
    let id = test_id("text");
    server.seed(std::slice::from_ref(&id), None);
    server.set_title(&id, "t".repeat(9 * 1024 * 1024));
    assert_not_sent(&server, &id);
}

/// The answer of the job `not-sent-data` on the row `id` is `written_not_sent` with the seq of the commit of its update;
/// the update is stored, and the job goes on with a create. Gives the message of the error.
fn assert_not_sent(server: &Server, id: &str) -> String {
    let answer = json_of(server.run("not-sent-data", &json!({ "id": id })));
    let record = server.db.get_record(&Authority::Full, &notes(), &RowId::from(id.to_string())).unwrap().expect("the row");
    assert_eq!(record.get("_version"), Some(&Value::Int(2)), "the update is stored");
    assert_eq!(answer[0], "written_not_sent", "{answer}");
    assert_eq!(answer[1], json!(server.db.seq().unwrap() - 1), "the seq of the update, before the create: {answer}");
    assert_eq!(server.count_where("title", "after"), 1, "the job goes on");
    answer[2].as_str().expect("a message").to_string()
}

/// Ruling R31: the reply is ASCII only, so one character above U+00FF does not double the JS string of a reply just
/// under the guard (about 7 MiB in a call of 16 MiB). The text is sent; its parse runs out of memory in
/// `parseWritten`, and the job catches the error.
#[test]
fn a_reply_just_under_the_guard_with_one_wide_char_is_not_sent() {
    let server = server();
    let id = test_id("wide");
    server.seed(std::slice::from_ref(&id), None);
    server.set_title(&id, format!("{}€", "t".repeat(7 * 1024 * 1024)));
    assert_not_sent(&server, &id);
}

/// Ruling R31: one Latin-1 character in a reply of about 7.5 MiB makes no copy of the text when the native reads it.
/// As above, the text is sent and the parse path gives the error.
#[test]
fn a_reply_just_under_the_guard_with_one_latin1_char_is_not_sent() {
    let server = server();
    let id = test_id("latin");
    server.seed(std::slice::from_ref(&id), None);
    server.set_title(&id, format!("{}é", "t".repeat(7 * 1024 * 1024 + 512 * 1024)));
    assert_not_sent(&server, &id);
}

/// Ruling R31: the guard measures the escaped text. A title of 7 MiB of ASCII and 200 Ki characters `€` is 7.6 MiB of
/// UTF-8, under half the call memory; escaped, each `€` is 6 bytes, and the text is 8.2 MiB, over it. The guard
/// answers `written_not_sent` (`assert_not_sent` checks the seq and that the job goes on).
#[test]
fn a_reply_over_the_guard_only_when_escaped_is_not_sent() {
    let server = server();
    let id = test_id("escaped");
    server.seed(std::slice::from_ref(&id), None);
    server.set_title(&id, format!("{}{}", "t".repeat(7 * 1024 * 1024), "€".repeat(200 * 1024)));
    assert_not_sent(&server, &id);
}

/// Ruling R43: after a run again diverges, each answer carries `diverged: true`, and the write reply is still ASCII
/// only. A reply of about 7 MiB of ASCII and one `€` is sent; its parse runs out of memory in `parseWritten`, and the
/// job catches `written_not_sent` with the seq of the update.
#[test]
fn a_diverged_run_catches_written_not_sent_for_a_wide_char_reply() {
    let server = server();
    let id = test_id("wide");
    server.seed(std::slice::from_ref(&id), None);
    server.set_title(&id, format!("{}€", "t".repeat(7 * 1024 * 1024)));
    let first = server.run("diverge", &json!({ "id": id, "first": "one", "fail": true }));
    assert!(matches!(&first, Err(CallError::Thrown { message, .. }) if message == "again"), "{first:?}");
    // The create at order 0 has other values in this run: the run diverges there.
    let answer = json_of(server.run("diverge", &json!({ "id": id, "first": "two", "fail": false })));
    assert_eq!(answer, json!(["written_not_sent", server.db.seq().unwrap()]), "the seq of the update, the last commit");
    let record = server.db.get_record(&Authority::Full, &notes(), &RowId::from(id)).unwrap().expect("the row");
    assert_eq!(record.get("_version"), Some(&Value::Int(2)), "the update is stored");
}

/// Ruling R44, through `serve_outside`: after a run again diverges, a read answer has `"diverged":true` and keeps the
/// default form: its text that is not ASCII stays raw UTF-8, not `\uXXXX`.
#[test]
fn a_diverged_read_answer_keeps_its_raw_text() {
    let server = server();
    let id = test_id("read");
    server.seed(std::slice::from_ref(&id), None);
    server.set_title(&id, "é € 😀".to_string());
    let first = server.run("diverge-read", &json!({ "id": id, "first": "one", "fail": true }));
    assert!(matches!(&first, Err(CallError::Thrown { message, .. }) if message == "again"), "{first:?}");
    let answer = json_of(server.run("diverge-read", &json!({ "id": id, "first": "two", "fail": false })));
    let text = answer.as_str().unwrap_or_else(|| panic!("the job gives the answer text: {answer}"));
    assert!(text.contains("é € 😀"), "the read keeps raw UTF-8: {text}");
    let parsed: Json = serde_json::from_str(text).unwrap();
    assert_eq!((&parsed["diverged"], &parsed["record"]["title"]), (&json!(true), &json!("é € 😀")), "{text}");
}

/// The ASCII escape of the reply loses nothing: text with é, € and an emoji reads back equal, in a text field and in a
/// json field, from a create and an update.
#[test]
fn a_record_with_text_that_is_not_ascii_reads_back_equal() {
    let server = server();
    let text = "é € 😀 ü";
    let answer = json_of(server.run("non-ascii", &json!({ "text": text })));
    assert_eq!(answer, json!([text, text, format!("{text}{text}")]));
}

/// Ruling R20 for the guard path: a run again of the job gets the stored answer of the key, which is above the guard;
/// it gets the same error with the same seq, and commits nothing.
#[test]
fn a_run_again_of_a_reply_above_the_guard_gets_the_same_error() {
    let server = server();
    let id = test_id("text");
    server.seed(std::slice::from_ref(&id), None);
    server.set_title(&id, "t".repeat(9 * 1024 * 1024));
    let first = json_of(server.run("not-sent-data", &json!({ "id": id })));
    let seq = server.db.seq().unwrap();
    let again = json_of(server.run("not-sent-data", &json!({ "id": id })));
    assert_eq!(again, first, "the same error and the same seq");
    assert_eq!(server.db.seq().unwrap(), seq, "a run again commits nothing");
    assert_eq!(server.count_where("title", "after"), 1, "the create of the catch replays");
}

/// The guard path and the parse path give the same message.
#[test]
fn the_guard_and_the_parse_give_the_same_message() {
    let server = server();
    let id = test_id("text");
    server.seed(std::slice::from_ref(&id), None);
    server.set_title(&id, "t".repeat(9 * 1024 * 1024));
    let guarded = assert_not_sent(&server, &id);
    // A new server: a second job with the same job id would diverge from the stored keys of the first.
    let server = self::server();
    let big = test_id("big");
    server.seed(std::slice::from_ref(&big), Some(large_json("{}")));
    let parsed = json_of(server.run("parse-message", &json!({ "id": big })));
    assert_eq!(parsed[0], "written_not_sent", "{parsed}");
    assert_eq!(parsed[2], json!(guarded));
}

/// Ruling R16: in a transaction, a write whose record does not fit still ends the call, and the transaction rolls back.
#[test]
fn a_write_in_a_transaction_that_does_not_fit_still_rolls_back() {
    let server = server();
    let id = test_id("big");
    server.seed(std::slice::from_ref(&id), Some(large_json("{}")));
    let ended = server.run("in-tx", &json!({ "id": id }));
    // The `null` form of the memory limit can leave the call with nothing to run (`NeverEnds`), as in
    // `primitives::the_end_of_a_call_rolls_back_its_open_transaction_and_the_writer_goes_on`.
    assert!(matches!(ended, Err(CallError::OutOfMemory | CallError::NeverEnds)), "{ended:?}");
    assert_eq!(server.title_of(&id), None, "the transaction rolled back");
}
