//! The data step of a migration on a pool (ruling 2 of part 3b): `PoolDataSteps` calls the step that the entry of the
//! build registers with the hidden `__registerMigrationStep`, and serves its `sql` on the connection that it is given.
//!
//! Test rules as in `pool.rs`: a held timer, no sleep, no bound on elapsed time. The limit of a step is the test timer.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::PackageName;
use ferrobase_js::{Pool, PoolDataSteps};
use ferrobase_migrate::{DataStep, Direction};
use rusqlite::Connection;
use support::{on_thread, pool_settings, pool_timed, seen, within_guard};

const REGISTER: &str = "import { __registerMigrationStep } from 'ferrobase:server'\n";

fn notes() -> PackageName {
    PackageName::parse("notes").unwrap()
}

/// An in-memory database with the table `t (id, v)` and one row.
fn database() -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE t (id TEXT PRIMARY KEY, v TEXT) STRICT; INSERT INTO t VALUES ('a', 'x');").unwrap();
    conn
}

fn steps(pool: &Arc<Pool>, limit: Duration) -> PoolDataSteps {
    PoolDataSteps { pool: pool.clone(), limit }
}

fn value(conn: &Connection) -> String {
    conn.query_row("SELECT v FROM t WHERE id = 'a'", [], |row| row.get(0)).unwrap()
}

#[test]
fn a_step_runs_its_sql_on_the_connection_and_down_only_when_it_has_one() {
    let body = format!(
        "{REGISTER}__registerMigrationStep('notes/0002_a', async ({{ sql, package: pkg, migration }}) => {{
    await sql`UPDATE t SET v = ${{pkg + '/' + migration}} WHERE id = 'a'`
}}, async ({{ sql }}) => {{ await sql`UPDATE t SET v = 'down' WHERE id = 'a'` }})
__registerMigrationStep('notes/0003_b', () => {{}})
"
    );
    let (pool, _timer) = pool_timed(&body, pool_settings(2));
    let mut steps = steps(&pool, Duration::from_secs(3600));
    let conn = database();
    steps.run(&conn, &notes(), "0002_a", Direction::Up).unwrap();
    assert_eq!(value(&conn), "notes/0002_a");
    steps.run(&conn, &notes(), "0002_a", Direction::Down).unwrap();
    assert_eq!(value(&conn), "down");
    assert!(steps.has_down(&notes(), "0002_a"));
    assert!(!steps.has_down(&notes(), "0003_b"));
    let error = steps.run(&conn, &notes(), "0003_b", Direction::Down).unwrap_err();
    assert!(error.contains("notes/0003_b") && error.contains("down"), "{error}");
    let error = steps.run(&conn, &notes(), "0009_none", Direction::Up).unwrap_err();
    assert!(error.contains("notes/0009_none"), "{error}");
}

/// `mail.send` is `unavailable_here` in a data step (ruling 17), not "mail needs a server".
#[test]
fn a_step_cannot_send_mail() {
    let body = format!(
        "{REGISTER}import {{ mail }} from 'ferrobase:server'
__registerMigrationStep('notes/0002_a', async () => {{ await mail.send({{ to: 'a@b.example', subject: 's', text: 't' }}) }})
"
    );
    let (pool, _timer) = pool_timed(&body, pool_settings(2));
    let mut steps = steps(&pool, Duration::from_secs(3600));
    let error = steps.run(&database(), &notes(), "0002_a", Direction::Up).unwrap_err();
    assert!(error.contains("mail.send does not work here"), "{error}");
}

#[test]
fn a_throw_of_a_step_is_its_message_and_a_step_has_no_record_api() {
    let body = format!(
        "{REGISTER}import {{ db }} from 'ferrobase:server'
__registerMigrationStep('notes/0002_a', async ({{ sql }}) => {{
    await sql`UPDATE t SET v = 'changed' WHERE id = 'a'`
    throw new Error('the step failed here')
}})
__registerMigrationStep('notes/0003_b', async () => {{ await db.get('notes/notes', 'x') }})
__registerMigrationStep('notes/0004_c', () => {{ __registerMigrationStep('notes/0005_d', () => {{}}) }})
"
    );
    let (pool, _timer) = pool_timed(&body, pool_settings(2));
    let mut steps = steps(&pool, Duration::from_secs(3600));
    let conn = database();
    let error = steps.run(&conn, &notes(), "0002_a", Direction::Up).unwrap_err();
    assert!(error.contains("the step failed here"), "{error}");
    let error = steps.run(&conn, &notes(), "0003_b", Direction::Up).unwrap_err();
    assert!(error.contains("a data step has only ctx.sql"), "{error}");
    // The hidden function works while the entry module loads only.
    let error = steps.run(&conn, &notes(), "0004_c", Direction::Up).unwrap_err();
    assert!(error.contains("a registration works only while the entry module loads"), "{error}");
}

#[test]
fn a_sql_statement_that_never_ends_is_stopped_at_the_limit_and_the_step_fails_even_when_it_catches_the_error() {
    // The statement has no end (the bound is out of reach); the progress handler stops it when the test moves the timer.
    let body = format!(
        "{REGISTER}__registerMigrationStep('notes/0002_a', async ({{ sql }}) => {{
    __test.mark('cte')
    try {{
        await sql`WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000000000000) SELECT count(*) AS n FROM c`
    }} catch (error) {{ /* the step goes on, and the limit still fails it */ }}
}})
"
    );
    let (pool, timer) = pool_timed(&body, pool_settings(2));
    let limit = Duration::from_millis(30);
    let runner = steps(&pool, limit);
    let running = on_thread(move || {
        let mut runner = runner;
        runner.run(&database(), &notes(), "0002_a", Direction::Up)
    });
    seen(&pool, "mark:cte");
    timer.advance(limit);
    let error = within_guard(&running, "the end of the statement").unwrap_err();
    assert!(error.contains("--migration-step-limit-ms") && error.contains("30"), "{error}");
}

#[test]
fn a_timer_in_a_step_is_unavailable_here() {
    let body = format!(
        "{REGISTER}__registerMigrationStep('notes/0002_a', async () => {{
    try {{ await new Promise((resolve) => setTimeout(resolve, 0)) }} catch (error) {{ throw new Error(error.code + ': ' + error.message) }}
}})
"
    );
    let (pool, _timer) = pool_timed(&body, pool_settings(2));
    let mut steps = steps(&pool, Duration::from_secs(3600));
    let error = steps.run(&database(), &notes(), "0002_a", Direction::Up).unwrap_err();
    assert!(error.contains("unavailable_here") && error.contains("data step"), "{error}");
}

#[test]
fn a_step_past_its_limit_ends_with_the_limit_on_the_clock_of_the_test() {
    let body = format!("{REGISTER}__registerMigrationStep('notes/0002_a', () => {{ __test.mark('loop'); for (;;) {{}} }})\n");
    let (pool, timer) = pool_timed(&body, pool_settings(2));
    let limit = Duration::from_millis(30);
    let (runner, run_pool) = (steps(&pool, limit), pool.clone());
    let running = on_thread(move || {
        let mut runner = runner;
        let result = runner.run(&database(), &notes(), "0002_a", Direction::Up);
        drop(run_pool);
        result
    });
    seen(&pool, "mark:loop");
    timer.advance(limit);
    pool.wake_limits_for_tests();
    let error = within_guard(&running, "the end of the step").unwrap_err();
    assert!(error.contains("--migration-step-limit-ms") && error.contains("30"), "{error}");
}
