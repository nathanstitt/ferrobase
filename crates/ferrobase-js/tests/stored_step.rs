//! The stored `down` of a data step (plan 4c, ruling 11): `Pool::run_stored_step` runs the module text of a step in one new
//! runtime, with no file of the app, against the connection of the migration.
//!
//! Test rules as in `pool.rs`: a held timer, no sleep, no bound on elapsed time.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::PackageName;
use ferrobase_js::{Pool, PoolDataSteps};
use ferrobase_migrate::DataStep;
use rusqlite::Connection;
use support::{TestTimer, bundle, pool_schema, pool_settings};

const KEY: &str = "demo/0002_tags";

const MODULE: &str = "import { __registerMigrationStep } from 'ferrobase:server/demo'
__registerMigrationStep('demo/0002_tags', async () => {}, async ({ sql }) => { await sql`DELETE FROM demo_tags` })
";

const THROWING: &str = "import { __registerMigrationStep } from 'ferrobase:server/demo'
__registerMigrationStep('demo/0002_tags', async () => {}, async () => { throw new Error('the down failed here') })
";

fn demo() -> PackageName {
    PackageName::parse("demo").unwrap()
}

/// An in-memory database with the table `demo_tags` and two rows.
fn database() -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE demo_tags (id TEXT PRIMARY KEY) STRICT; INSERT INTO demo_tags VALUES ('a'), ('b');").unwrap();
    conn
}

fn count(conn: &Connection) -> i64 {
    conn.query_row("SELECT count(*) FROM demo_tags", [], |row| row.get(0)).unwrap()
}

/// A pool of the bundle `bundle`, on a held timer.
fn pool_of(bundle: ferrobase_js::Bundle) -> Arc<Pool> {
    let timer = TestTimer::held();
    match Pool::start_with_timer(bundle, Arc::new(pool_schema()), pool_settings(2), timer) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    }
}

/// A pool of an empty bundle, as the pool of a start whose app has no server code.
fn empty_pool() -> Arc<Pool> {
    pool_of(bundle(""))
}

const LIMIT: Duration = Duration::from_secs(3600);

/// SM2: the `down` of a module runs on the connection, and the rows are gone.
#[test]
fn a_down_step_runs_from_its_module() {
    let pool = empty_pool();
    let conn = database();
    assert_eq!(count(&conn), 2);
    pool.run_stored_step(&conn, &demo(), KEY, MODULE, LIMIT).unwrap();
    assert_eq!(count(&conn), 0, "the down of the module deleted the rows");
}

/// A `down` that throws is `Err` with the text of the throw, and a module that is no module is `Err` too.
#[test]
fn a_throw_or_a_bad_module_is_an_error() {
    let pool = empty_pool();
    let conn = database();
    let error = pool.run_stored_step(&conn, &demo(), KEY, THROWING, LIMIT).unwrap_err();
    assert!(error.contains("the down failed here"), "{error}");
    assert_eq!(count(&conn), 2, "a throw changes no row");
    let error = pool.run_stored_step(&conn, &demo(), KEY, "this is not ( a module", LIMIT).unwrap_err();
    assert!(!error.is_empty());
    // A module that registers another step has no `down` for this key.
    let other = MODULE.replace("demo/0002_tags", "demo/0009_other");
    let error = pool.run_stored_step(&conn, &demo(), KEY, &other, LIMIT).unwrap_err();
    assert!(error.contains(KEY), "{error}");
    assert_eq!(count(&conn), 2);
}

/// A module with no `down` fails: it has nothing to run.
#[test]
fn a_module_with_no_down_is_an_error() {
    let pool = empty_pool();
    let conn = database();
    let module = MODULE.replace(", async ({ sql }) => { await sql`DELETE FROM demo_tags` }", "");
    let error = pool.run_stored_step(&conn, &demo(), KEY, &module, LIMIT).unwrap_err();
    assert!(error.contains("down"), "{error}");
    assert_eq!(count(&conn), 2);
}

/// The module of a key is the one of the bundle that the pool started from, and no other key has one.
#[test]
fn the_pool_keeps_the_step_modules_of_its_bundle() {
    let mut with = bundle("");
    with.step_modules.insert(KEY.to_string(), MODULE.to_string());
    let pool = pool_of(with);
    assert_eq!(pool.step_module(KEY).as_deref(), Some(MODULE));
    assert_eq!(pool.step_module("demo/0003_other").as_deref(), None);
    assert_eq!(empty_pool().step_module(KEY).as_deref(), None);
}

/// The data step of a pool gives the stored module of a step and runs it: the bridge of the first stage is gone.
#[test]
fn the_data_steps_of_a_pool_give_and_run_the_stored_module() {
    let stored = "import { __registerMigrationStep } from 'ferrobase:server/notes'
__registerMigrationStep('notes/0002_tags', async () => {}, async ({ sql }) => { await sql`DELETE FROM demo_tags` })
";
    let live = format!("{stored}__registerMigrationStep('notes/0003_up_only', async () => {{}})\n");
    let mut with = bundle(&live);
    with.step_modules.insert("notes/0002_tags".to_string(), stored.to_string());
    let pool = pool_of(with);
    let mut steps = PoolDataSteps { pool, limit: LIMIT };
    let notes = PackageName::parse("notes").unwrap();
    let Some(code) = steps.down_code(&notes, "0002_tags") else { panic!("a step with a down has a stored module") };
    assert!(!code.is_empty(), "the stored down code of a data step must not be empty");
    assert_eq!(code, stored);
    assert_eq!(steps.down_code(&notes, "0003_up_only"), None, "a step with no down has no module");
    let conn = database();
    steps.run_stored(&conn, &notes, "0002_tags", &code).unwrap();
    assert_eq!(count(&conn), 0);
}

/// A module that registers a job beside its step, as an inlined helper would: it loads and its `down` runs.
#[test]
fn a_stored_module_that_registers_a_job_loads_and_runs() {
    let module = format!("import {{ jobs }} from 'ferrobase:server/demo'\njobs.define('helper-job', async () => {{}})\n{MODULE}");
    let pool = empty_pool();
    let conn = database();
    pool.run_stored_step(&conn, &demo(), KEY, &module, LIMIT).unwrap();
    assert_eq!(count(&conn), 0);
}

/// A `down` that writes a table of an installed package that is no peer of its own is refused from the ledger, as it is
/// from the file: the module gets the access of the pool, not an access with no other package.
#[test]
fn a_stored_down_cannot_write_the_table_of_a_package_that_is_no_peer() {
    let notes = PackageName::parse("notes").unwrap();
    let access =
        ferrobase_data::PackageAccess::new([(demo(), ferrobase_data::Peers::default()), (notes, ferrobase_data::Peers::default())].into());
    let mut empty = ferrobase_js::Bundle::empty();
    empty.access = access;
    let pool = pool_of(empty);
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE notes_items (id TEXT PRIMARY KEY) STRICT; INSERT INTO notes_items VALUES ('a');").unwrap();
    let module = MODULE.replace("DELETE FROM demo_tags", "DELETE FROM notes_items");
    let error = pool.run_stored_step(&conn, &demo(), KEY, &module, LIMIT).unwrap_err();
    assert!(error.contains("sql_not_a_peer") || error.contains("peer"), "{error}");
    let left: i64 = conn.query_row("SELECT count(*) FROM notes_items", [], |row| row.get(0)).unwrap();
    assert_eq!(left, 1);
}

/// A `down` that writes a table of a peer package runs from the ledger as it runs from the file: the module gets the access
/// of the pool, with the peers of its package.
#[test]
fn a_stored_down_gets_the_peers_of_its_package() {
    let notes = PackageName::parse("notes").unwrap();
    let peers = ferrobase_data::Peers { required: [notes.clone()].into(), ..Default::default() };
    let access = ferrobase_data::PackageAccess::new([(demo(), peers), (notes, ferrobase_data::Peers::default())].into());
    let mut empty = ferrobase_js::Bundle::empty();
    empty.access = access;
    let pool = pool_of(empty);
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE notes_items (id TEXT PRIMARY KEY) STRICT; INSERT INTO notes_items VALUES ('a');").unwrap();
    let module = MODULE.replace("DELETE FROM demo_tags", "DELETE FROM notes_items");
    pool.run_stored_step(&conn, &demo(), KEY, &module, LIMIT).unwrap();
    let left: i64 = conn.query_row("SELECT count(*) FROM notes_items", [], |row| row.get(0)).unwrap();
    assert_eq!(left, 0, "the down deleted the rows of the peer table");
}
