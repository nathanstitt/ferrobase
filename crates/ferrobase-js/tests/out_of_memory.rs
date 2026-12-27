//! An out-of-memory always ends the call (G125): when the allocator of a runtime refused an allocation, no `try`,
//! `catch` or rejection handler of the call keeps it going, the call ends `out_of_memory`, and no write of it is kept.
//!
//! Each case runs each form of the limit (`FORMS`) inside `try`, in a job, a `before` hook, a route and after a read.
//! The `catch` writes `caught-ran` to the log, so a case also sees that it did not run.
//!
//! Test rules: no assertion on elapsed time, no sleep. The pools run on a held timer: no limit comes by real time.
use crate::data_support;
use crate::support;

use std::sync::Arc;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, NewJob, Op, Options, Origin, RowId, ServerCode, User, Value, WriteError, test_id,
};
use ferrobase_js::{JobSettings, Jobs, Pool, PoolSettings, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RuntimeSettings};
use support::{CALL_MEMORY, Events, HANG_GUARD, HOUR, TestTimer, bundle, collect_events, notes, pool_schema, shared_settings};

/// The forms of the memory limit: many small objects, a large `JSON.parse`, one value above the limit, and the error of
/// that value as the rejection of a promise.
const FORMS: [&str; 4] = ["small", "parse", "large", "error"];

fn code() -> String {
    let owner = test_id("alice");
    let seed = test_id("seed");
    format!(
        "import {{ routes, jobs, hooks, db }} from 'ferrobase:server'
const forms = {{
    small: () => {{ const a = []; for (;;) a.push({{ i: a.length }}) }},
    parse: () => JSON.parse('[' + '{{}},'.repeat(1 << 20) + '0]').length,
    large: () => 'x'.repeat(20 << 20).length,
    error: async () => {{ await null; return 'x'.repeat(20 << 20).length }},
}}
const attempt = async (form, read) => {{
    try {{
        await read?.()
        await forms[form]()
        return 'done'
    }} catch {{
        console.log('caught-ran')
        return 'caught'
    }}
}}
const row = {{ owner: '{owner}', private: false, title: 'kept' }}
const writes = (form, read) => (tx) => tx.create('notes/notes', row).then(() => attempt(form, read && (() => read(tx))))
hooks.before('notes/notes', 'create', async ({{ record }}) => {{ if (record.title in forms) await attempt(record.title) }})
for (const form in forms) {{
    jobs.define('job-' + form, () => db.transaction(writes(form)), {{ attempts: 1 }})
    jobs.define('read-' + form, () => db.transaction(writes(form, (tx) => tx.get('notes/notes', '{seed}'))), {{ attempts: 1 }})
}}
routes.post('/oom/:form', async (request, ctx) => {{
    return new Response(await ctx.admin.db.transaction(writes(ctx.params.form)))
}}, {{ public: true }})
jobs.define(
    'pages',
    () =>
        db.transaction(async (tx) => {{
            await tx.create('notes/notes', row)
            const pages = []
            try {{
                for (let run = 0; run < 300; run++) pages.push(await tx.find('notes/notes', {{ where: {{ title: {{ _neq: 'kept' }} }} }}))
                return pages.length
            }} catch {{
                console.log('caught-ran')
                return 'caught'
            }}
        }}),
    {{ attempts: 1 }}
)
"
    )
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    events: Events,
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn server(call_memory: usize, seeded: &[(String, String)]) -> Server {
    server_of(&code(), call_memory, seeded)
}

fn server_of(code: &str, call_memory: usize, seeded: &[(String, String)]) -> Server {
    let events = collect_events();
    let timer = TestTimer::held();
    let settings = PoolSettings {
        shared_call_memory_bytes: call_memory,
        shared_thread_memory_bytes: 4 * call_memory,
        runtime: RuntimeSettings { memory_bytes: CALL_MEMORY, ..RuntimeSettings::default() },
        ..shared_settings(1, 4)
    };
    let pool = Pool::start_with_timer(bundle(code), Arc::new(pool_schema()), settings.clone(), timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), pool_schema(), options).unwrap();
    let ddl = data_support::ddl(&pool_schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    // The seed rows go in before the pool is attached, so they run no hook.
    for (id, title) in seeded {
        let row = [
            ("id".to_string(), Value::Text(id.clone())),
            ("owner".to_string(), Value::Text(test_id("alice"))),
            ("private".to_string(), Value::Bool(false)),
            ("title".to_string(), Value::Text(title.clone())),
        ]
        .into();
        let ops = vec![Op::Insert { collection: notes(), row }];
        db.write_keyed_with(&Authority::Full, Origin::new("seed".to_string(), None), None, ops, None).unwrap();
    }
    let db = Arc::new(db);
    pool.attach(db.clone());
    let job_settings = JobSettings::for_pool(&settings);
    let after_settings = job_settings.for_after_of(pool.settings());
    let source: ferrobase_js::JobsPoolSource = {
        let pool = pool.clone();
        Arc::new(move || pool.clone())
    };
    let (jobs, _after) = Jobs::start_pair(source, db.clone(), job_settings, after_settings).unwrap();
    Server { _dir: dir, db, pool, jobs, events }
}

impl Server {
    /// The count of the rows with the title `kept`, which each case writes before the limit.
    fn kept(&self) -> usize {
        let notes: CollectionName = notes();
        self.db
            .find_records(&Authority::Full, &notes, None, &[], None)
            .unwrap()
            .into_iter()
            .filter(|row| row.get("title") == Some(&Value::Text("kept".to_string())))
            .count()
    }

    /// Runs the job `name` once and gives its end: `done`, or the state and the error of its row.
    async fn run_job(&self, name: &str) -> String {
        let job = NewJob { package: "notes".to_string(), name: name.to_string(), payload: "null".to_string(), key: None, delay_ms: 0 };
        let id = self.db.enqueue_job(&Origin::new("oom".to_string(), None), job, None).unwrap();
        if tokio::time::timeout(HANG_GUARD, self.jobs.idle()).await.is_err() {
            panic!("the job {name} did not end in {HANG_GUARD:?}");
        }
        let row: Option<(String, Option<String>)> = self
            .db
            .read_for_tests(move |conn| {
                let mut statement = conn.prepare("SELECT state, error FROM _jobs WHERE id = ?1")?;
                statement.query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?.next().transpose()
            })
            .unwrap();
        match row {
            None => "done".to_string(),
            Some((state, error)) => format!("{state} {}", error.unwrap_or_default()),
        }
    }

    /// The end of a case: how it ended, the rows that it kept, and whether its `catch` ran.
    fn outcome(&self, form: &str, end: String) -> (String, String, usize, bool) {
        (form.to_string(), end, self.kept(), !self.events.named("caught-ran").is_empty())
    }
}

/// Each case ended with `end`, kept no write, and ran no `catch`.
fn all(end: &str) -> Vec<(String, String, usize, bool)> {
    FORMS.iter().map(|form| ((*form).to_string(), end.to_string(), 0, false)).collect()
}

/// The job `prefix-form` of each form.
async fn run_jobs(prefix: &str) -> Vec<(String, String, usize, bool)> {
    let server = server(CALL_MEMORY, &[(test_id("seed"), "seed".to_string())]);
    let mut outcomes = Vec::new();
    for form in FORMS {
        let end = server.run_job(&format!("{prefix}-{form}")).await;
        outcomes.push(server.outcome(form, end));
    }
    outcomes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oom_in_a_job_fails_the_job() {
    assert_eq!(run_jobs("job").await, all("failed out_of_memory"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oom_after_a_read_fails_the_job() {
    assert_eq!(run_jobs("read").await, all("failed out_of_memory"));
}

/// The shape that TinyCld measured: 300 reads, each of 75 results of 500 characters, all kept, inside `try`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oom_in_a_read_result_inside_try_ends_the_call() {
    let title = "t".repeat(500);
    let seeded: Vec<(String, String)> = (0..75).map(|index| (test_id(&format!("p{index}")), title.clone())).collect();
    let server = server(CALL_MEMORY / 2, &seeded);
    let end = server.run_job("pages").await;
    assert_eq!(server.outcome("pages", end), ("pages".to_string(), "failed out_of_memory".to_string(), 0, false));
}

/// The garbage of a call that awaits reads (G149): the load holds 12 MiB, so QuickJS runs its own GC only near 18 MiB,
/// far past the limit of a call memory of 4 MiB. After each read the call makes 256 KiB of cycles, which only the GC
/// frees. Its JS calls no `JSON` function: the request and the answer of each read are the safe points of the GC.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_garbage_of_a_call_that_awaits_reads_is_collected() {
    let seed = test_id("seed");
    let code = format!(
        "import {{ jobs, db }} from 'ferrobase:server'
const base = 'b'.repeat(12 << 20)
const shapes = []
for (let i = 0; i < 1000; i++) shapes.push({{ i }})
jobs.define(
    'reads',
    () =>
        db.transaction(async (tx) => {{
            for (let read = 0; read < 64; read++) {{
                await tx.get('notes/notes', '{seed}')
                for (let i = 0; i < 128; i++) {{
                    const cycle = {{ text: 'g'.repeat(2048 + (i % 8)) }}
                    cycle.self = cycle
                }}
            }}
            return base.length + shapes.length
        }}),
    {{ attempts: 1 }}
)
"
    );
    let server = server_of(&code, 4 * 1024 * 1024, &[(seed, "seed".to_string())]);
    assert_eq!(server.run_job("reads").await, "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oom_in_a_hook_fails_the_write() {
    let server = server(CALL_MEMORY, &[]);
    let mut outcomes = Vec::new();
    for form in FORMS {
        let row = [
            ("id".to_string(), Value::Text(test_id(form))),
            ("owner".to_string(), Value::Text(test_id("alice"))),
            ("private".to_string(), Value::Bool(false)),
            ("title".to_string(), Value::Text(form.to_string())),
        ]
        .into();
        let ops = vec![Op::Insert { collection: notes(), row }];
        let user = alice();
        let mut session = server.pool.session(&ops).unwrap_or_else(|_| panic!("no session"));
        let origin = Origin::client("oom".to_string(), user.clone());
        if let Some(session) = session.as_mut() {
            server.pool.guard(session.as_mut(), &user, &origin, &ops, &[None]).unwrap();
        }
        let written = server.db.write_keyed_with(&Authority::User(user), origin, None, ops, session);
        let end = match written {
            Ok(_) => "written".to_string(),
            // The write error of the memory limit of a hook.
            Err(WriteError::ServerError(cause)) => cause,
            Err(error) => format!("{error:?}"),
        };
        let kept = usize::from(server.db.get_record(&Authority::Full, &notes(), &RowId::from(test_id(form))).unwrap().is_some());
        outcomes.push((form.to_string(), end, kept, !server.events.named("caught-ran").is_empty()));
    }
    assert_eq!(outcomes, all("out of memory"));
    assert_eq!(server.pool.counts().write_recreations, FORMS.len() as u64, "a write runtime stayed after its refusal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oom_in_a_route_answers_out_of_memory() {
    let server = server(CALL_MEMORY, &[]);
    let mut outcomes = Vec::new();
    for form in FORMS {
        let path = format!("/oom/{form}");
        let matched = match server.pool.find_route("notes", "POST", &path) {
            RouteLookup::Found(found) => found,
            other => panic!("POST {path} finds no route: {other:?}"),
        };
        let request = RouteRequest {
            matched,
            method: "POST".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: None,
            client: None,
            body: None,
            request_id: format!("oom-{form}"),
            session_slot: None,
        };
        let limits = RouteLimits { call: HOUR, call_wall: HOUR, stream_call: HOUR, wait: HOUR };
        let answer = tokio::time::timeout(HANG_GUARD, server.pool.route(request, limits)).await;
        let end = match answer.unwrap_or_else(|_| panic!("the route did not answer in {HANG_GUARD:?}")) {
            RouteResponse::Head { status, .. } => format!("status {status}"),
            RouteResponse::Error { status, code, message, .. } => format!("{status} {code}: {message}"),
        };
        outcomes.push(server.outcome(form, end));
    }
    // A client gets the code of the memory end and a fixed message, with no detail; the log names the route.
    assert_eq!(outcomes, all("500 out_of_memory: the call ran out of memory"));
    let failed = server.events.named("route_failed");
    let named = failed.iter().filter(|event| format!("{event:?}").contains("ran out of memory")).count();
    assert_eq!(named, FORMS.len(), "{failed:?}");
}
