//! The durable `after` runs in the binary (plan g88, Task 3): a commit stores one row of `_jobs` (kind `after`) for each
//! change with an `after` hook, and the after runner of the backend runs it. The seed tests use the fixture
//! `tests/fixtures/seed`; the G88 test (Task 6) uses the fixture `faults` in process, with the auth service. No test
//! sleeps or bounds a time; a process that does not end fails at the hang guard of `exit_output`, and an in-process wait
//! fails at `HANG_GUARD`.
use crate::{common, server_code};

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use common::seed::{db_of, fixture_app, report_of, run, seed_command, stderr_of, table};
use ferrobase_js::{JobSettings, Jobs, Pool, PoolSettings};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::Capturing;

const DEMO_SERVER: &str = "packages/demo/server/index.ts";

/// A fresh seed run of the fixture `app` into `dir`.
fn fresh(app: &Path, dir: &Path) -> std::process::Output {
    run(&mut seed_command(app, dir, "test", &[]))
}

/// Ruling 11 of g88 (the answer to Q9) with ruling 9 of plan 4d: an `after` row that fails at its last attempt fails a
/// fresh seed run, as a failed job does, and the error names the row (`<package>/<collection>:<operation>:<ordinal>`).
/// The drain of the run moves its clock through each retry. Mutation: `failed_jobs` reads only the kind `job` → the run
/// is `done`.
#[test]
fn a_failed_after_row_fails_a_fresh_seed_run() {
    let app = fixture_app();
    let server = "import { hooks } from 'ferrobase:server'\n\
        hooks.after('demo/notes', 'create', () => { throw new Error('after broken') })\n";
    std::fs::write(app.path().join(DEMO_SERVER), server).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let output = fresh(app.path(), dir.path());
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    let error = &stderr[stderr.find("seed_job_failed").unwrap_or_else(|| panic!("no seed_job_failed: {stderr}"))..];
    assert!(error.contains("demo/demo/notes:create:0 (after 5 attempts"), "{error}");
    assert!(error.contains("after broken"), "{error}");
    let failed: Vec<_> = table(&db_of(dir.path()), "_jobs").into_iter().filter(|row| row["kind"] == "after").collect();
    assert!(!failed.is_empty() && failed.iter().all(|row| row["state"] == "failed"), "{failed:?}");
}

/// The twin: an `after` hook that ends well leaves no row, and the run is `done`.
#[test]
fn a_fresh_seed_run_runs_each_after_row_to_its_end() {
    let app = fixture_app();
    let dir = ferrobase_testlog::private_tempdir();
    let report = report_of(&fresh(app.path(), dir.path()));
    assert_eq!(report["state"], "done", "{report}");
    assert!(table(&db_of(dir.path()), "_jobs").is_empty(), "each after row and each job ended");
    assert_eq!(table(&db_of(dir.path()), "demo_logs").len(), 3, "the job of each after run ran");
}

/// The reproduction of TinyCld G88 (Task 6 of plan g88): 500 users made through the auth path (`ops::user_create`, a
/// system write) while the after runner holds its place, with an `after` hook on the create of a user. Before g88 the
/// in-memory backlog dropped runs (`after_hook_dropped`), and a run that passed its limit was lost (`after_hook_failed`
/// with the outcome `timeout`). Now each commit stores its row. After the release, the first attempt of each of the
/// `SLOW` users with the name `slow` waits at a shut gate, and the test ends its limit (`end_limits_for_tests`: the
/// outcome `timeout`, reason `call`) when each other run has ended. Those runs run again after the retry delay, and in the
/// end each of the 500 runs has its effect. The limits of the pool are held (`FrozenTimer`, `hold_limits_for_tests`): no
/// limit comes by real time, and the only time-outs are the ones that the test makes. So the test does not measure the
/// CPU limit under load (the tests of Tasks 4 and 5 do). Mutations (each red, see the report of Task 6): a run that
/// passes its limit ends `Done` with no retry → 0 rows wait for a retry; the commit stores no after row → 0 waiting rows
/// after the creates.
#[test]
fn five_hundred_user_creates_under_a_held_runner_all_run() {
    const USERS: usize = 500;
    const SLOW: usize = 5;
    with_log(|log| async move {
        use ferrobase_data::{PackageName, Schema};
        let app = server_code::fixture_copy("faults");
        std::fs::write(
            app.path().join("packages/notes/server/index.ts"),
            "import { hooks } from 'ferrobase:server'\n\
             hooks.after('users', 'create', async ({ record, run, db }) => {\n\
             \x20   if (record.name === 'slow' && run.attempt === 1) await __test.wait('g88-slow')\n\
             \x20   await db.create('notes/results', { name: record.id, tag: 'user' })\n\
             })\n",
        )
        .unwrap();
        let bundle = server_code::built_bundle(app.path()).await;
        let schema_json = server_code::compiled_schema(app.path()).await;
        let patch = ferrobase_auth::test_support::SettingsPatch::default().app_package_schema("notes", &schema_json);
        let auth = ferrobase_auth::test_support::TestAuth::start(patch).await;
        let mut schema = Schema::from_compiled(&PackageName::builtin(), ferrobase_sync::test_support::CORE_SCHEMA).unwrap();
        schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), &schema_json).unwrap()).unwrap();
        // More after places than slow runs: the slow runs wait at their gate, and the other runs go on beside them.
        let settings =
            PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 2, after_calls: SLOW + 3, ..PoolSettings::default() };
        let (schema, timer, pool_settings) = (Arc::new(schema), Arc::new(ferrobase_data::FrozenTimer::new()), settings.clone());
        let pool = ferrobase_log::spawn_blocking(move || Pool::start_with_timer(bundle, schema, pool_settings, timer))
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        pool.attach(auth.database().clone());
        pool.hold_limits_for_tests();
        let source: ferrobase_js::JobsPoolSource = {
            let pool = pool.clone();
            Arc::new(move || pool.clone())
        };
        let jobs_settings = JobSettings::for_pool(&settings);
        let after_settings = jobs_settings.for_after_of(&settings);
        let (_jobs, after) = Jobs::start_pair(source, auth.database().clone(), jobs_settings, after_settings).unwrap();
        after.hold_places_for_tests();

        let phc = auth.auth().hasher().hash("the password of each user of the G88 test").await.unwrap();
        let mut ids = BTreeSet::new();
        for n in 0..USERS {
            let slow = n % (USERS / SLOW) == USERS / SLOW / 2;
            let create = ferrobase_auth::ops::UserCreate {
                id: None,
                email: format!("user{n}@example.test"),
                name: slow.then(|| "slow".to_string()),
                username: None,
                role: "member".into(),
                superuser: false,
                password: None,
                password_hash: Some(phc.clone()),
                invite: None,
            };
            let created = ferrobase_auth::ops::user_create(auth.auth(), &ferrobase_auth::Actor::System, create).await;
            ids.insert(created.unwrap_or_else(|error| panic!("user {n}: {error:?}")).user.id);
        }
        // Each create returns after its commit, so its row is there now.
        assert_eq!(after_rows(auth.database(), "waiting"), i64::try_from(USERS).unwrap(), "each create stored its row");
        if tokio::time::timeout(HANG_GUARD, after.held_places_for_tests(1)).await.is_err() {
            panic!("the after runner took no place in {HANG_GUARD:?}");
        }

        after.release_places_for_tests();
        // Each other run ends, and each slow run waits at its gate: then only the slow runs have a limit to end.
        let others = u64::try_from(USERS - SLOW).unwrap();
        if tokio::time::timeout(HANG_GUARD, after.ended_for_tests(others)).await.is_err() {
            panic!("the {others} other runs did not end in {HANG_GUARD:?}");
        }
        let waiting = pool.clone();
        ferrobase_log::spawn_blocking(move || waiting.wait_for_requests_for_tests("wait:g88-slow", SLOW)).await.unwrap();
        pool.end_limits_for_tests();
        tokio::time::timeout(HANG_GUARD, after.idle()).await.expect("the after runs did not settle");
        assert_eq!(results(auth.database()).len(), USERS - SLOW, "the slow runs passed their limit");
        assert_eq!(after_rows(auth.database(), "waiting"), i64::try_from(SLOW).unwrap(), "each slow run waits for its retry");
        assert_eq!(after.after_failures(), (0, u64::try_from(SLOW).unwrap()));

        auth.clock().advance(after_settings.retry_base);
        tokio::time::timeout(HANG_GUARD, after.idle()).await.expect("the retries did not settle");
        assert_eq!(results(auth.database()), ids, "each of the 500 runs has its effect");
        assert_eq!(after_rows(auth.database(), "waiting") + after_rows(auth.database(), "failed"), 0);
        assert_eq!(after.after_failures(), (0, u64::try_from(SLOW).unwrap()), "only the first attempt of a slow run failed");
        let again = log.named("after_hook_attempt_failed");
        assert_eq!(again.len(), SLOW, "{again:?}");
        assert!(again.iter().all(|event| event.field("outcome") == Some("timeout")), "{again:?}");
        // `after_hook_dropped` and `after_hook_lost` are the events of the old backlog: they must not come back.
        for event in ["after_hook_failed", "after_hook_gone", "after_hook_backlog", "after_hook_dropped", "after_hook_lost"] {
            assert!(log.named(event).is_empty(), "{event}: {:?}", log.named(event));
        }
    });
}

/// The email address of the user that the G144 tests delete: a delete of a user removes it from the `users` row.
const EMAIL: &str = "a@example.com";

/// G144: the failed `after` run of a user delete keeps no record. The row keeps its package, name, attempts and error.
/// Mutation: no redaction at the end → the payload or a row of its values holds the address.
#[test]
fn a_failed_after_row_keeps_no_record() {
    let hook = "hooks.after('users', 'update', ({ old }) => {\n\
                \x20   if (old.email !== 'a@example.com') return\n\
                \x20   throw new Error('the hook throws')\n\
                })\n";
    after_a_user_delete(hook, |database, after| async move {
        tokio::time::timeout(HANG_GUARD, after.idle()).await.expect("the after runs did not settle");
        assert_eq!(after_rows(&database, "failed"), 1);
        let (row, values): ((String, String, i64, String, String), Vec<String>) = database
            .read_for_tests(|conn| {
                let sql = "SELECT package, name, attempts, error, payload FROM _jobs WHERE kind = 'after'";
                let row = conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
                let values = conn
                    .prepare("SELECT text FROM _jobs_after_values")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok((row, values))
            })
            .unwrap();
        let (package, name, attempts, error, payload) = row;
        assert!(!payload.contains(EMAIL) && values.iter().all(|text| !text.contains(EMAIL)), "{payload} {values:?}");
        assert_eq!((package.as_str(), name.as_str(), attempts), ("notes", "users:update:0", 2));
        assert!(error.contains("the hook throws"), "{error}");
    });
}

/// The twin: a row that waits for its retry keeps its context, so the next attempt gets the old row.
#[test]
fn a_waiting_after_row_keeps_its_context() {
    let hook = "hooks.after('users', 'update', async ({ record, old, run, db }) => {\n\
                \x20   if (run.attempt === 1) throw new Error('again')\n\
                \x20   await db.create('notes/results', { name: old.email, tag: 'user' })\n\
                })\n";
    after_a_user_delete(hook, |database, after| async move {
        tokio::time::timeout(HANG_GUARD, after.idle()).await.expect("the after runs did not settle");
        assert_eq!(results(&database), BTreeSet::from([EMAIL.to_string()]));
    });
}

/// Starts the fixture `faults` with the server code `hook` and an after runner of 2 attempts with no retry delay, makes
/// the user [`EMAIL`] (the hook is on the updates of `users`, so the create stores no run), deletes it, and runs
/// `check`.
fn after_a_user_delete<Check, Fut>(hook: &'static str, check: Check)
where
    Check: FnOnce(Arc<ferrobase_data::Database>, Arc<Jobs>) -> Fut,
    Fut: Future<Output = ()>,
{
    with_log(|_log| async move {
        use ferrobase_data::{PackageName, Schema};
        let app = server_code::fixture_copy("faults");
        std::fs::write(app.path().join("packages/notes/server/index.ts"), format!("import {{ hooks }} from 'ferrobase:server'\n{hook}"))
            .unwrap();
        let bundle = server_code::built_bundle(app.path()).await;
        let schema_json = server_code::compiled_schema(app.path()).await;
        let patch = ferrobase_auth::test_support::SettingsPatch::default().app_package_schema("notes", &schema_json);
        let auth = ferrobase_auth::test_support::TestAuth::start(patch).await;
        let mut schema = Schema::from_compiled(&PackageName::builtin(), ferrobase_sync::test_support::CORE_SCHEMA).unwrap();
        schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), &schema_json).unwrap()).unwrap();
        let settings = PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() };
        let (schema, pool_settings) = (Arc::new(schema), settings.clone());
        let pool = ferrobase_log::spawn_blocking(move || Pool::start(bundle, schema, pool_settings))
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        pool.attach(auth.database().clone());
        pool.hold_limits_for_tests();
        let source: ferrobase_js::JobsPoolSource = {
            let pool = pool.clone();
            Arc::new(move || pool.clone())
        };
        let jobs_settings = JobSettings::for_pool(&settings);
        let after_settings = JobSettings { attempts: 2, retry_base: std::time::Duration::ZERO, ..jobs_settings.for_after_of(&settings) };
        let (_jobs, after) = Jobs::start_pair(source, auth.database().clone(), jobs_settings, after_settings).unwrap();

        let phc = auth.auth().hasher().hash("the password of the user of the G144 tests").await.unwrap();
        let create = ferrobase_auth::ops::UserCreate {
            id: None,
            email: EMAIL.to_string(),
            name: None,
            username: None,
            role: "member".into(),
            superuser: false,
            password: None,
            password_hash: Some(phc),
            invite: None,
        };
        let user = ferrobase_auth::ops::user_create(auth.auth(), &ferrobase_auth::Actor::System, create).await.unwrap().user.id;
        let deleting = auth.auth().clone();
        ferrobase_log::spawn_blocking(move || ferrobase_auth::ops::user_delete(&deleting, &ferrobase_auth::Actor::System, &user))
            .await
            .unwrap()
            .unwrap();
        check(auth.database().clone(), after).await;
    });
}

/// Runs `test` on a tokio runtime whose threads send their events to the capture that the test gets (as `faults::run`).
fn with_log<Fut: Future<Output = ()>>(test: impl FnOnce(Arc<Capturing>) -> Fut) {
    let events = Arc::new(Capturing::start());
    let dispatch = events.dispatch().clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // The guard lives as long as the thread: each thread of the runtime keeps this dispatcher.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
        .unwrap();
    runtime.block_on(test(Arc::clone(&events)));
    drop(runtime);
    drop(events);
}

/// The number of rows of `_jobs` of the kind `after` in the state `state`.
fn after_rows(database: &ferrobase_data::Database, state: &str) -> i64 {
    let state = state.to_string();
    database
        .read_for_tests(move |conn| {
            conn.query_row("SELECT count(*) FROM _jobs WHERE kind = 'after' AND state = ?1", [state], |row| row.get(0))
        })
        .unwrap()
}

/// The `name` of each row of `notes/results` with the tag `user`.
fn results(database: &ferrobase_data::Database) -> BTreeSet<String> {
    database
        .read_for_tests(|conn| {
            conn.prepare("SELECT name FROM notes_results WHERE tag = 'user'")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<BTreeSet<String>>>()
        })
        .unwrap()
}
