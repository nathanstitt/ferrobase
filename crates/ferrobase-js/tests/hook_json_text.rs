//! G120: a `json` field comes to server hooks as its text and is parsed at its first read.
//!
//! Test rules: no sleep, no poll, no random input. A test with a 20 ms hook limit reads no json value in its hook, so
//! the margin is large; a case that reads is tested by what it stores (ruling R38). The limits count CPU time, so the
//! pool and the database get `SystemTimer`.
use crate::data_support;
use crate::support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookCall, HookDeadline, HookLimits, HookOutcome, HookSession, HookTable, HookTimer,
    Op, Options, Origin, PackageName, Row, RowId, Schema, ServerCode, SystemTimer, TxServer, User, Value, WriteError, Written, test_id,
};
use ferrobase_js::{Jobs, Pool, PoolSettings};
use support::{CALL_MEMORY, alice, bundle, settle};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "data": { "type": "json", "required": false },
                "actions": { "type": "json", "required": false },
                "count": { "type": "int", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "marks": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const LIMIT: Duration = Duration::from_millis(20);
const HALF_MIB: usize = 512 * 1024;
const MIB: usize = 1024 * 1024;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn marks() -> CollectionName {
    CollectionName::parse("notes/marks").unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// `[{},{},...]` of at least `bytes` bytes.
fn objects(bytes: usize) -> String {
    let mut json = String::from("[{}");
    while json.len() < bytes {
        json.push_str(",{}");
    }
    json.push(']');
    json
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
}

/// A server of `code` with the hook limits `limits` for the pool and the database.
fn server(code: &str, limits: HookLimits) -> Server {
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 8 * CALL_MEMORY,
        after_calls: 8,
        guard_limits: limits,
        ..PoolSettings::default()
    };
    let timer: Arc<dyn HookTimer> = Arc::new(SystemTimer);
    let code = format!("import {{ hooks, db }} from 'ferrobase:server'\n{code}");
    let pool = Pool::start_with_timer(bundle(&code), Arc::new(schema()), settings, timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_limits: limits, hook_timer: timer, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Server { _dir: dir, db, pool }
}

impl Server {
    /// Starts the after runner, which runs the `after` runs that the commits stored, on the runtime of the test.
    fn after_runner(&self) -> Arc<Jobs> {
        support::after_runner(&self.pool, &self.db)
    }

    /// A client write, as the sync server makes it: the session, the `old` rows, the guards, then the write.
    fn write(&self, user: &User, op: Op) -> Result<Written, WriteError> {
        let ops = vec![op];
        let mut session = self.pool.session(&ops).map_err(|_| WriteError::Busy)?;
        let origin = Origin::client("hook-json-text-test".to_string(), user.clone());
        if let Some(session) = session.as_mut() {
            let ids: Vec<(CollectionName, RowId)> = ops
                .iter()
                .filter_map(|op| match op {
                    Op::Update { collection, id, .. } | Op::Delete { collection, id } => Some((collection.clone(), id.clone())),
                    Op::Insert { .. } => None,
                })
                .collect();
            let old = if ids.is_empty() { vec![None] } else { self.db.stored_rows(user, &ids).unwrap() };
            self.pool.guard(session.as_mut(), user, &origin, &ops, &old)?;
        }
        self.db.write_keyed_with(&Authority::User(user.clone()), origin, None, ops, session)
    }

    /// The insert of the note `id` with each field of the collection: null for each one that `fields` does not name.
    fn create(&self, id: &str, fields: &[(&str, Value)]) -> Result<Written, WriteError> {
        let mut row: Row = ["title", "data", "actions", "count"].map(|name| (name.to_string(), Value::Null)).into();
        row.extend(fields.iter().map(|(name, value)| ((*name).to_string(), value.clone())));
        row.insert("id".to_string(), text(&test_id(id)));
        self.write(&alice(), Op::Insert { collection: notes(), row })
    }

    /// The text of the `data` column of the row `id`, as SQLite holds it.
    fn stored_data(&self, id: &str) -> String {
        let id = test_id(id);
        self.db.read_for_tests(move |conn| conn.query_row("SELECT data FROM notes_notes WHERE id = ?1", [id], |row| row.get(0))).unwrap()
    }

    fn rename(&self, id: &str, title: &str) -> Result<Written, WriteError> {
        let set: Row = [("title".to_string(), text(title))].into();
        self.write(&alice(), Op::Update { collection: notes(), id: RowId::from(test_id(id)), set })
    }

    /// The row `id` with no hook (a system write), and the text of its `data` column written by raw SQL.
    fn seed(&self, id: &str, data: &str) {
        let row: Row = [("id".to_string(), text(&test_id(id)))].into();
        self.db.system_write(vec![Op::Insert { collection: notes(), row }], |_| Ok(())).unwrap();
        let (id, data) = (test_id(id), data.to_string());
        self.db.with_writer(move |conn| conn.execute("UPDATE notes_notes SET data = ?1 WHERE id = ?2", [data, id])).unwrap().unwrap();
    }

    fn row(&self, id: &str) -> Row {
        self.db.get_record(&Authority::Full, &notes(), &RowId::from(test_id(id))).unwrap().expect("the row")
    }

    fn title(&self, id: &str) -> Value {
        self.row(id)["title"].clone()
    }
}

#[test]
fn a_before_commit_hook_passes_a_rename_beside_512_kb_of_objects_at_20_ms() {
    let server = server("hooks.beforeCommit('notes/notes', () => {})\n", HookLimits { commit: LIMIT, ..HookLimits::default() });
    server.seed("n1", &objects(HALF_MIB));
    server.rename("n1", "renamed").unwrap();
    assert_eq!(server.title("n1"), text("renamed"));
}

#[test]
fn a_guard_passes_an_update_beside_1_mib_of_objects_at_20_ms() {
    let server = server("hooks.guard('notes/notes', 'update', () => {})\n", HookLimits { guard: LIMIT, ..HookLimits::default() });
    server.seed("n1", &objects(MIB));
    server.rename("n1", "renamed").unwrap();
    assert_eq!(server.title("n1"), text("renamed"));
}

#[test]
fn a_json_field_is_parsed_once_and_old_is_its_own_copy() {
    let server = server(
        "hooks.before('notes/notes', 'update', ({ record, old }) => {
    record.title = String(record.data === record.data) + ':' + String(record.data !== old.data)
})
",
        HookLimits::default(),
    );
    server.seed("n1", r#"{"a":[1]}"#);
    server.rename("n1", "renamed").unwrap();
    assert_eq!(server.title("n1"), text("true:true"));
}

#[test]
fn json_bytes_gives_the_size_with_no_read() {
    let server = server(
        "import { jsonBytes } from 'ferrobase:server'
hooks.before('notes/notes', 'update', ({ record, old }) => {
    if (record.title === 'read') record.count = jsonBytes(record, 'data')
    if (record.title === 'set') {
        record.data = { b: 2 }
        record.count = jsonBytes(record, 'data')
        record.title = jsonBytes(old, 'data') + ':' + jsonBytes({ x: [1] }, 'x')
    }
})
",
        HookLimits::default(),
    );
    // Raw SQL keeps the spaces, which `JSON.stringify` of the value would not have.
    let stored = r#"{ "a" : "é" }"#;
    server.seed("n1", stored);
    server.rename("n1", "read").unwrap();
    assert_eq!(server.row("n1")["count"], Value::Int(i64::try_from(stored.len()).unwrap()));
    server.seed("n2", stored);
    server.rename("n2", "set").unwrap();
    assert_eq!(server.row("n2")["count"], Value::Int(7));
    assert_eq!(server.title("n2"), text(&format!("{}:3", stored.len())));
}

#[test]
fn json_bytes_checks_its_arguments() {
    let server = server(
        "import { jsonBytes } from 'ferrobase:server'
const thrown =(run) => { try { run(); return 'none' } catch (error) { return error.constructor.name } }
hooks.before('notes/notes', 'update', ({ record }) => {
    record.title = [thrown(() => jsonBytes(null, 'data')), thrown(() => jsonBytes(record, 1)), jsonBytes(record, 'missing')].join(':')
})
",
        HookLimits::default(),
    );
    server.seed("n1", "[]");
    server.rename("n1", "renamed").unwrap();
    assert_eq!(server.title("n1"), text("TypeError:TypeError:0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_hook_of_a_row_with_512_kb_of_objects_runs() {
    let server = server(
        "hooks.after('notes/notes', 'update', async ({ record }) => {
    await db.create('notes/marks', { title: record.title })
})
",
        HookLimits::default(),
    );
    server.seed("n1", &objects(HALF_MIB));
    server.rename("n1", "renamed").unwrap();
    settle(&server.after_runner()).await;
    let marks = server.db.find_records(&Authority::Full, &marks(), None, &[], None).unwrap();
    assert_eq!(marks.len(), 1);
}

/// The stored payload of an `after` run keeps the text of each json field: while the hook reads none, `jsonBytes` gives
/// the bytes of the stored text, with its spaces.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_hook_gets_the_stored_text_of_a_json_field() {
    let server = server(
        "import { jsonBytes } from 'ferrobase:server'
hooks.after('notes/notes', 'update', async ({ record, old }) => {
    await db.create('notes/marks', { title: jsonBytes(record, 'data') + ':' + jsonBytes(old, 'data') })
})
",
        HookLimits::default(),
    );
    let stored = r#"{ "a" : "é" }"#;
    server.seed("n1", stored);
    server.rename("n1", "renamed").unwrap();
    settle(&server.after_runner()).await;
    assert_eq!(mark_titles(&server), [text(&format!("{0}:{0}", stored.len()))]);
}

/// The same for a 12 MiB field, whose values are not in the row of the run: the hook gets the stored bytes of `old` and
/// of `record`, and each parses to the whole value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_hook_gets_the_stored_text_of_a_12_mib_json_field() {
    let server = server(
        "import { jsonBytes } from 'ferrobase:server'
hooks.after('notes/notes', 'update', async ({ record, old }) => {
    const bytes = `${jsonBytes(record, 'data')}:${jsonBytes(old, 'data')}`
    const whole = (row) => row.data.a.length === 12 * 1024 * 1024 && row.data.a === 'x'.repeat(row.data.a.length)
    await db.create('notes/marks', { title: `${bytes}:${whole(record)}:${whole(old)}` })
})
",
        HookLimits::default(),
    );
    let stored = format!(r#"{{ "a" : "{}", "n": 1.50 }}"#, "x".repeat(12 * 1024 * 1024));
    server.seed("n1", &stored);
    server.rename("n1", "renamed").unwrap();
    settle(&server.after_runner()).await;
    assert!(server.stored_data("n1") == stored, "the stored text changed");
    assert_eq!(mark_titles(&server), [text(&format!("{0}:{0}:true:true", stored.len()))]);
}

/// Hooks of `code` for both `before` operations that a hook answers.
fn before_both(code: &str) -> String {
    format!("hooks.before('notes/notes', 'create', {code})\nhooks.before('notes/notes', 'update', {code})\n")
}

fn json(text: &str) -> Value {
    Value::Json(serde_json::from_str(text).unwrap())
}

#[test]
fn an_empty_before_hook_passes_a_create_and_a_rename_of_512_kb_of_objects_at_20_ms() {
    let server = server(&before_both("() => {}"), HookLimits { record: LIMIT, ..HookLimits::default() });
    let data = objects(HALF_MIB);
    server.create("n1", &[("data", json(&data))]).unwrap();
    server.seed("n2", &data);
    server.rename("n2", "renamed").unwrap();
    assert_eq!(server.title("n2"), text("renamed"));
    assert!(server.stored_data("n2") == data, "the stored text changed");
}

#[test]
fn an_empty_before_hook_keeps_the_stored_json_text() {
    let server = server(&before_both("() => {}"), HookLimits::default());
    let stored = r#"{ "a" : [ 1 , 2 ], "n": 12345678901234567890 }"#;
    server.seed("n1", stored);
    server.rename("n1", "renamed").unwrap();
    assert_eq!(server.stored_data("n1"), stored);
}

#[test]
fn a_change_inside_a_json_value_is_stored() {
    let server = server(&before_both("({ record }) => { record.data.items.push(3) }"), HookLimits::default());
    server.seed("n1", r#"{"items":[1,2]}"#);
    server.rename("n1", "renamed").unwrap();
    assert_eq!(server.row("n1")["data"], json(r#"{"items":[1,2,3]}"#));
    server.create("n2", &[("data", json(r#"{"items":[1,2]}"#))]).unwrap();
    assert_eq!(server.row("n2")["data"], json(r#"{"items":[1,2,3]}"#));
}

#[test]
fn a_read_json_field_that_did_not_change_is_stored_as_before() {
    let server = server(&before_both("({ record }) => { record.count = record.data.items.length }"), HookLimits::default());
    // The spaces and `1.50` tell a kept text from a written one.
    let stored = r#"{ "items" : [1.50, 2] }"#;
    server.seed("n1", stored);
    server.rename("n1", "renamed").unwrap();
    assert_eq!(server.row("n1")["count"], Value::Int(2));
    assert_eq!(server.row("n1")["data"], json(r#"{"items":[1.5,2]}"#));
}

#[test]
fn the_answer_keeps_set_delete_and_add_of_a_field() {
    let server = server(
        "hooks.before('notes/notes', 'update', ({ record }) => {
    if (record.title === 'set') record.data = { b: 1 }
    if (record.title === 'add') record.count = 5
    if (record.title === 'freeze') {
        record.data
        Object.freeze(record)
    }
    if (record.title === 'define') Object.defineProperty(record, 'data', { value: [1], enumerable: true })
})
hooks.before('notes/notes', 'create', ({ record }) => {
    if (record.count === 1) delete record.title
})
",
        HookLimits::default(),
    );
    let seed = r#"{"a":1}"#;
    for (id, title, data, count) in [
        ("n1", "set", r#"{"b":1}"#, Value::Null),
        ("n2", "add", seed, Value::Int(5)),
        ("n3", "freeze", seed, Value::Null),
        ("n4", "define", "[1]", Value::Null),
    ] {
        server.seed(id, seed);
        server.rename(id, title).unwrap();
        assert_eq!(server.row(id)["data"], json(data), "{title}");
        assert_eq!(server.row(id)["count"], count, "{title}");
        assert_eq!(server.title(id), text(title));
    }

    // A deleted field is missing from the row that the type check sees.
    let deleted = server.create("n5", &[("title", text("t")), ("count", Value::Int(1))]);
    let Err(WriteError::InvalidRow { field, .. }) = deleted else { panic!("the create passed: {deleted:?}") };
    assert_eq!(field.as_deref(), Some("title"));
}

#[test]
fn a_replaced_record_is_stored_whole() {
    let server =
        server("hooks.before('notes/notes', 'update', (ctx) => { ctx.record = { ...ctx.record, title: 'x' } })\n", HookLimits::default());
    server.seed("n1", r#"{"a":[1]}"#);
    server.rename("n1", "renamed").unwrap();
    assert_eq!(server.title("n1"), text("x"));
    assert_eq!(server.row("n1")["data"], json(r#"{"a":[1]}"#));
}

#[test]
fn two_before_hooks_see_the_record_as_the_first_left_it() {
    let server = server(
        "hooks.before('notes/notes', 'update', ({ record }) => { record.data.items.push(3) })
hooks.before('notes/notes', 'update', ({ record }) => { record.count = record.data.items.length })
",
        HookLimits::default(),
    );
    server.seed("n1", r#"{"items":[1,2]}"#);
    server.rename("n1", "renamed").unwrap();
    assert_eq!(server.row("n1")["count"], Value::Int(3));
}

/// 9,000 actions of an automation rule, as TinyCld stores them.
fn actions() -> String {
    let actions = vec![r#"{"op":"set","field":"status","value":"done"}"#; 9000];
    format!("[{}]", actions.join(","))
}

/// The number of entries of the stored `actions` of the row `id`.
fn action_count(server: &Server, id: &str) -> usize {
    let Value::StoredJson(stored) = &server.row(id)["actions"] else { panic!("no stored actions") };
    stored.value().unwrap().as_array().map_or(0, Vec::len)
}

#[test]
fn a_before_hook_passes_a_rename_and_a_create_of_9000_small_actions_at_20_ms() {
    let server = server(&before_both("() => {}"), HookLimits { record: LIMIT, ..HookLimits::default() });
    server.create("n1", &[("actions", json(&actions()))]).unwrap();
    assert_eq!(action_count(&server, "n1"), 9000);
    server.seed("n2", "null");
    let (id, seeded) = (test_id("n2"), actions());
    server.db.with_writer(move |conn| conn.execute("UPDATE notes_notes SET actions = ?1 WHERE id = ?2", [seeded, id])).unwrap().unwrap();
    server.rename("n2", "renamed").unwrap();
    assert_eq!(action_count(&server, "n2"), 9000);
}

/// A session that adds up the CPU time of its hook calls.
struct Counted {
    session: Box<dyn HookSession>,
    cpu: Arc<Mutex<Duration>>,
}

impl HookSession for Counted {
    fn table(&self) -> &HookTable {
        self.session.table()
    }

    fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: HookDeadline) -> HookOutcome {
        let outcome = self.session.call(call, tx, deadline);
        *self.cpu.lock().unwrap() += outcome.cpu;
        outcome
    }
}

/// The peak resident size of the process (`VmHWM`), where the system gives it (Linux).
fn peak_resident() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status.lines().find(|line| line.starts_with("VmHWM:")).map_or_else(String::new, str::to_string)
}

/// Measures only, with no time bar (ruling R38): the CPU time of an empty `before` hook, the wall time of an empty
/// `after` hook and the peak resident size, for a save of a record with a 128 KiB definition of 16,000 small parts. Run
/// it alone with `--nocapture` for the numbers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_of_16000_small_parts_with_empty_hooks_is_measured() {
    const SAVES: u32 = 5;
    let server = server(
        "hooks.before('notes/notes', 'create', () => {})
hooks.after('notes/notes', 'create', () => {})
",
        HookLimits { record: Duration::from_secs(4), ..HookLimits::default() },
    );
    let parts = format!("[{}]", vec![r#"{"a":1}"#; 16_000].join(","));
    let cpu = Arc::new(Mutex::new(Duration::ZERO));
    let mut after = Duration::ZERO;
    let runner = server.after_runner();
    let start = peak_resident();
    for save in 0..SAVES {
        let row: Row = [
            ("id".to_string(), text(&test_id(&format!("n{save}")))),
            ("title".to_string(), Value::Null),
            ("data".to_string(), json(&parts)),
            ("actions".to_string(), Value::Null),
            ("count".to_string(), Value::Null),
        ]
        .into();
        let ops = vec![Op::Insert { collection: notes(), row }];
        let session = server.pool.session(&ops).unwrap().expect("a session for the before hook");
        let session: Box<dyn HookSession> = Box::new(Counted { session, cpu: cpu.clone() });
        let origin = Origin::client("hook-json-text-test".to_string(), alice());
        server.db.write_keyed_with(&Authority::User(alice()), origin, None, ops, Some(session)).unwrap();
        let written = Instant::now();
        settle(&runner).await;
        after += written.elapsed();
    }
    let before = *cpu.lock().unwrap() / SAVES;
    eprintln!("16000 parts: before hook CPU {before:?}, after run wall {:?}, {start} -> {}", after / SAVES, peak_resident());
    assert_eq!(server.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap().len(), SAVES as usize);
}

#[test]
fn a_cycle_that_a_hook_makes_in_a_json_value_is_refused() {
    let server = server(&before_both("({ record }) => { record.data.self = record.data }"), HookLimits::default());
    server.seed("n1", "{}");
    let refused = server.rename("n1", "renamed");
    let Err(WriteError::InvalidRow { field, .. }) = refused else { panic!("the write passed: {refused:?}") };
    assert_eq!(field.as_deref(), Some("data"));
}

#[test]
fn a_reading_hook_of_9000_small_actions_counts_them() {
    let limits = HookLimits::default();
    let server = server(&before_both("({ record }) => { record.count = record.actions.length }"), limits);
    let row: Row = [
        ("id".to_string(), text(&test_id("n1"))),
        ("title".to_string(), Value::Null),
        ("data".to_string(), Value::Null),
        ("actions".to_string(), json(&actions())),
        ("count".to_string(), Value::Null),
    ]
    .into();
    let ops = vec![Op::Insert { collection: notes(), row }];
    let cpu = Arc::new(Mutex::new(Duration::ZERO));
    let session = server.pool.session(&ops).unwrap().expect("a session for the before hook");
    let session: Box<dyn HookSession> = Box::new(Counted { session, cpu: cpu.clone() });
    let origin = Origin::client("hook-json-text-test".to_string(), alice());
    let written = server.db.write_keyed_with(&Authority::User(alice()), origin, None, ops, Some(session));
    let (cpu, limit) = (*cpu.lock().unwrap(), limits.record);
    let used = format!("used {cpu:?} of {limit:?}, margin {:?}", limit.saturating_sub(cpu));
    eprintln!("{used}");
    assert!(written.is_ok(), "{used}: {written:?}");
    assert_eq!(server.row("n1")["count"], Value::Int(9000), "{used}");
}

/// The update of the `data` of the note `id` from `{"a":[1]}` to `{"a":[2]}`.
fn change_data(server: &Server, id: &str) -> Result<Written, WriteError> {
    server.seed(id, r#"{"a":[1]}"#);
    let set: Row = [("data".to_string(), json(r#"{"a":[2]}"#))].into();
    server.write(&alice(), Op::Update { collection: notes(), id: RowId::from(test_id(id)), set })
}

/// The titles of the marks.
fn mark_titles(server: &Server) -> Vec<Value> {
    let marks = server.db.find_records(&Authority::Full, &marks(), None, &[], None).unwrap();
    marks.iter().map(|mark| mark["title"].clone()).collect()
}

#[test]
fn a_guard_reads_the_json_of_values_and_old() {
    let server = server(
        "import { reject } from 'ferrobase:server'
hooks.guard('notes/notes', 'update', ({ values, old }) => {
    throw reject('seen', values.data.a[0] + ':' + old.data.a[0])
})
",
        HookLimits::default(),
    );
    let refused = change_data(&server, "n1");
    let Err(WriteError::Rejected { reason, message, .. }) = refused else { panic!("the write passed: {refused:?}") };
    assert_eq!((reason.as_str(), message.as_str()), ("seen", "2:1"));
}

#[test]
fn a_before_commit_hook_reads_the_json_of_record_and_old() {
    let server = server(
        "hooks.beforeCommit('notes/notes', async ({ changes, db }) => {
    for (const { operation, record, old } of changes) {
        if (operation === 'update') await db.create('notes/marks', { title: record.data.a[0] + ':' + old.data.a[0] })
    }
})
",
        HookLimits::default(),
    );
    change_data(&server, "n1").unwrap();
    assert_eq!(mark_titles(&server), [text("2:1")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_hook_reads_the_json_of_record_and_old() {
    let server = server(
        "hooks.after('notes/notes', 'update', async ({ record, old }) => {
    await db.create('notes/marks', { title: record.data.a[0] + ':' + old.data.a[0] })
})
",
        HookLimits::default(),
    );
    change_data(&server, "n1").unwrap();
    settle(&server.after_runner()).await;
    assert_eq!(mark_titles(&server), [text("2:1")]);
}
