//! The fingerprints of `after` hooks whose function is a name of an import (fix round 2 of Task 3 of plan g88), through
//! the build of the server code and a sync server: the build hashes the text of the declaration in the imported file,
//! so a pending row runs on its own function after a restart, also when the hooks change places, and it ends gone when
//! the body of its function changes. The app is a copy of the fixture `faults` whose server code the test writes.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. A test ends on `Jobs::idle()` of the after
//! runner or on a hold of the runner (`hold_claims_for_tests`); `HANG_GUARD` is a failure path only.
use crate::server_code;

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use ferrobase_data::{Authority, CollectionName, Value};
use ferrobase_js::{JobSettings, PoolSettings};
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use ferrobase_testlog::Capturing;
use serde_json::json;
use server_code::Built;

/// Runs `test` on a tokio runtime whose threads send their events to the capture that the test gets (as `faults::run`).
fn run<Fut: Future<Output = ()>>(test: impl FnOnce(Arc<Capturing>) -> Fut) {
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

/// The handlers of the tests: each writes a result row with its name and the title of the note.
fn handlers(first_name: &str) -> String {
    format!(
        "export async function first({{ record, db }}) {{\n    await db.create('notes/results', {{ name: '{first_name}', tag: record.title }})\n}}\n\
         export const second = async ({{ record, db }}) => {{\n    await db.create('notes/results', {{ name: 'second', tag: record.title }})\n}}\n\
         export async function third({{ record, db }}) {{\n    await db.create('notes/results', {{ name: 'third', tag: record.title }})\n}}\n"
    )
}

/// The entry module that registers the handlers `names` of `./handlers`, in that order, on the create of a note.
fn entry(names: &[&str]) -> String {
    let registrations: String = names.iter().map(|name| format!("hooks.after('notes/notes', 'create', {name})\n")).collect();
    format!("import {{ hooks }} from 'ferrobase:server'\nimport {{ first, second, third }} from './handlers'\n{registrations}")
}

/// Writes the server code of `app`: the entry module and the handlers.
fn write_server(app: &Path, entry_code: &str, handlers_code: &str) {
    let server = app.join("packages/notes/server");
    std::fs::write(server.join("index.ts"), entry_code).unwrap();
    std::fs::write(server.join("handlers.ts"), handlers_code).unwrap();
}

/// Starts a sync server on a copy of the fixture `faults` with the server code `entry_code` and `handlers_code`.
async fn start(entry_code: &str, handlers_code: &str) -> Built {
    let app = server_code::fixture_copy("faults");
    write_server(app.path(), entry_code, handlers_code);
    let bundle = server_code::built_bundle(app.path()).await;
    let schema = server_code::compiled_schema(app.path()).await;
    let pool = PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() };
    let jobs = JobSettings::for_pool(&pool);
    server_code::start_built_with(app, &schema, bundle, pool, jobs).await
}

/// Writes the note `n1` while the claims of the after runner are held, and waits until the runner holds a claim.
async fn write_with_the_runs_held(built: &Built) {
    built.after.hold_claims_for_tests();
    let mut alice = Client::connect(built.server.port, &test_id("alice")).await;
    let written =
        alice.write("w1", json!([{ "op": "insert", "collection": "notes/notes", "row": { "id": test_id("n1"), "title": "one" } }])).await;
    assert_eq!(written["ok"], true, "{written}");
    if tokio::time::timeout(HANG_GUARD, built.after.held_claims_for_tests(1)).await.is_err() {
        panic!("the after runner made no claim in {HANG_GUARD:?}");
    }
}

/// Edits the server code of the app of `built`, builds it, restarts the server with the new build, and waits until the
/// after runner is idle.
async fn rebuild_and_restart(built: Built, entry_code: &str, handlers_code: &str) -> Built {
    write_server(built.app.path(), entry_code, handlers_code);
    let bundle = server_code::built_bundle(built.app.path()).await;
    let built = built.restart_with(bundle).await;
    settled(&built).await;
    built
}

async fn settled(built: &Built) {
    tokio::time::timeout(HANG_GUARD, built.after.idle()).await.expect("the after hooks did not settle");
}

/// The (name, tag) of each result row.
fn results(built: &Built) -> BTreeSet<(String, String)> {
    let collection = CollectionName::parse("notes/results").unwrap();
    let text = |row: &ferrobase_data::Row, field: &str| match row.get(field) {
        Some(Value::Text(text)) => text.clone(),
        other => format!("{other:?}"),
    };
    built
        .server
        .database
        .find_records(&Authority::Full, &collection, None, &[], None)
        .unwrap()
        .iter()
        .map(|row| (text(row, "name"), text(row, "tag")))
        .collect()
}

/// The number of rows of `_jobs` of the kind `after`.
fn after_rows(built: &Built) -> i64 {
    built
        .server
        .database
        .read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _jobs WHERE kind = 'after'", [], |row| row.get(0)))
        .unwrap()
}

fn pair(name: &str) -> (String, String) {
    (name.to_string(), "one".to_string())
}

/// Controller ruling of fix round 2: an imported handler has the hash of its declaration, so it runs, and its pending
/// row runs after a restart.
#[test]
fn an_imported_handler_runs_and_its_pending_row_survives_a_restart() {
    run(|log| async move {
        let built = start(&entry(&["first"]), &handlers("first")).await;
        write_with_the_runs_held(&built).await;
        let built = built.restart().await;
        settled(&built).await;
        assert_eq!(results(&built), BTreeSet::from([pair("first")]));
        assert_eq!(after_rows(&built), 0);
        assert!(log.named("after_hook_gone").is_empty(), "{:?}", log.named("after_hook_gone"));
    });
}

/// Controller ruling of fix round 2: two imported handlers change places under a new one at the restart. Each pending
/// row runs its own handler, and the new handler runs none. Under a match by the place of the call alone, the row of
/// `first` would run `third`.
#[test]
fn a_swap_of_two_imported_handlers_runs_each_row_on_its_own_handler() {
    run(|log| async move {
        let built = start(&entry(&["first", "second"]), &handlers("first")).await;
        write_with_the_runs_held(&built).await;
        let built = rebuild_and_restart(built, &entry(&["third", "second", "first"]), &handlers("first")).await;
        assert_eq!(results(&built), BTreeSet::from([pair("first"), pair("second")]));
        assert!(log.named("after_hook_gone").is_empty(), "{:?}", log.named("after_hook_gone"));
    });
}

/// Controller ruling of fix round 2: an edit of the body of an imported handler, in its own file, gives another hash, so
/// its pending row ends `done` with `after_hook_gone`, and the new body does not run it. The entry module is the same.
#[test]
fn an_edit_of_an_imported_app_handler_ends_its_pending_row_as_gone() {
    run(|log| async move {
        let code = entry(&["first"]);
        let built = start(&code, &handlers("first")).await;
        write_with_the_runs_held(&built).await;
        let built = rebuild_and_restart(built, &code, &handlers("edited")).await;
        assert!(results(&built).is_empty(), "{:?}", results(&built));
        assert_eq!(after_rows(&built), 0, "the gone run is done");
        assert_eq!(log.named("after_hook_gone").len(), 1, "{:?}", log.named("after_hook_gone"));
    });
}

/// Controller ruling of fix round 2: a helper that registers its parameter stops the build, with the file, the line and
/// the column of the argument and the form that always works.
#[test]
fn a_helper_that_registers_its_parameter_fails_the_build() {
    run(|_| async {
        let app = server_code::fixture_copy("faults");
        let helper = "import { hooks } from 'ferrobase:server'\nfunction register(run) {\n    hooks.after('notes/notes', 'create', run)\n}\n\
                      register(async () => {})\n";
        std::fs::write(app.path().join("packages/notes/server/index.ts"), helper).unwrap();
        let dir = app.path().join("packages/notes");
        let inputs = [ferrobase_build::ServerPackageInput {
            name: "notes",
            dir: &dir,
            entry: Some("server/index.ts"),
            version: "1.0.0",
            fields_module: None,
            seed: None,
        }];
        let built = ferrobase_build::build_server_bundle_with_files(app.path(), &inputs, "app").await.0;
        let Err(error) = built else { panic!("the build did not stop") };
        let text = error.to_string();
        assert!(text.contains("after_hook_function: packages/notes/server/index.ts:3:42:"), "{text}");
        assert!(text.contains("write hooks.after(collection, operation, (ctx) => handler(ctx))"), "{text}");
    });
}
