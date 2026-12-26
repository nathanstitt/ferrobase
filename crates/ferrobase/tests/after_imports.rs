//! The fingerprints of `after` hooks whose function is a name of an import (fix round 2 of Task 3 of plan g88), through
//! the build of the server code and a sync server: the build hashes the text of the declaration in the imported file,
//! so a pending row runs on its own function after a restart, also when the hooks change places, and it ends gone when
//! the body of its function changes. The app is a copy of the fixture `faults` whose server code the test writes. In
//! fix round 3 a handler also comes from the peer package `lib`, through its bare entry and through a subpath, which
//! the build resolves with the map of the packages, as the bundle does.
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
    start_app(app, bundle).await
}

/// The handler of the peer package `lib`, on its server file `server/handlers.ts`, with `name` in its body.
fn peer_handler(name: &str) -> String {
    format!(
        "export async function handle({{ record, db }}) {{\n    await db.create('notes/results', {{ name: '{name}', tag: record.title }})\n}}\n"
    )
}

/// The entry module of `notes` that registers `handle`, imported from `specifier` (an entry of the peer `lib`).
fn peer_entry(specifier: &str) -> String {
    format!(
        "import {{ hooks }} from 'ferrobase:server'\nimport {{ handle }} from '{specifier}'\nhooks.after('notes/notes', 'create', handle)\n"
    )
}

/// The map of the imports between the packages of `app`: `notes` requires the peer `lib` (npm name `@t/lib`), whose `.`
/// entry and `./server/*` entries are its server files. `lib` has no entry module of its own.
fn peer_map(app: &Path) -> ferrobase_build::PackageImports {
    let package = |name: &str, npm: Option<&str>, exports: serde_json::Value, required: &[&str]| ferrobase_build::ImportingPackage {
        name: name.to_string(),
        npm: npm.map(str::to_string),
        dir: app.join("packages").join(name).canonicalize().unwrap(),
        schema: None,
        exports: ferrobase_build::parse_exports(&exports).unwrap(),
        required_peers: required.iter().map(|peer| (*peer).to_string()).collect(),
        optional_peers: Vec::new(),
        peer_sources: std::collections::BTreeMap::new(),
        client_only: Vec::new(),
    };
    let lib = package("lib", Some("@t/lib"), json!({".": "./server/handlers.ts", "./server/*": "./server/*"}), &[]);
    let notes = package("notes", None, json!({}), &["lib"]);
    ferrobase_build::PackageImports::new(vec![lib, notes], std::collections::BTreeMap::new(), Vec::new()).unwrap()
}

/// Writes the server code of the peer test: the entry module of `notes` and the handler file of `lib`.
fn write_peer(app: &Path, entry_code: &str, handler_code: &str) {
    std::fs::write(app.join("packages/notes/server/index.ts"), entry_code).unwrap();
    let lib = app.join("packages/lib/server");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("handlers.ts"), handler_code).unwrap();
}

/// Starts a sync server on a copy of the fixture `faults` whose `notes` imports its handler from the peer `lib`.
async fn start_peer(entry_code: &str, handler_code: &str) -> Built {
    let app = server_code::fixture_copy("faults");
    write_peer(app.path(), entry_code, handler_code);
    let bundle = server_code::package_server::built_bundle_with_imports(app.path(), &peer_map(app.path())).await;
    start_app(app, bundle).await
}

/// Starts a sync server on the app `app` with its server code `bundle`.
async fn start_app(app: tempfile::TempDir, bundle: ferrobase_js::Bundle) -> Built {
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

/// The bare entry and a subpath of the peer `lib` that holds its handler.
const PEER_ENTRIES: [&str; 2] = ["@t/lib", "@t/lib/server/handlers"];

/// Edits the handler of the peer of the app of `built`, builds it with the map of the peer, restarts the server with the
/// new build, and waits until the after runner is idle.
async fn rebuild_peer_and_restart(built: Built, entry_code: &str, handler_code: &str) -> Built {
    write_peer(built.app.path(), entry_code, handler_code);
    let bundle = server_code::package_server::built_bundle_with_imports(built.app.path(), &peer_map(built.app.path())).await;
    let built = built.restart_with(bundle).await;
    settled(&built).await;
    built
}

/// Controller ruling of fix round 3: a handler that `notes` imports from its peer `lib`, through the bare entry and
/// through a subpath, has the hash of its declaration, so it runs, and its pending row runs after a restart. Red before
/// the fix: the default resolver does not know `@t/lib`, and the build stops.
#[test]
fn a_peer_handler_runs_and_its_pending_row_survives_a_restart() {
    for specifier in PEER_ENTRIES {
        run(|log| async move {
            let built = start_peer(&peer_entry(specifier), &peer_handler("peer")).await;
            write_with_the_runs_held(&built).await;
            let built = built.restart().await;
            settled(&built).await;
            assert_eq!(results(&built), BTreeSet::from([pair("peer")]), "{specifier}");
            assert_eq!(after_rows(&built), 0, "{specifier}");
            assert!(log.named("after_hook_gone").is_empty(), "{specifier}: {:?}", log.named("after_hook_gone"));
        });
    }
}

/// Controller ruling of fix round 3: an edit of the body of the peer's handler gives another hash, so its pending row
/// ends `done` with `after_hook_gone`. The entry module of `notes` is the same. Mutation: a hash of the version of the
/// peer → the same hash, and the new body runs the row.
#[test]
fn an_edit_of_a_peer_handler_ends_its_pending_row_as_gone() {
    for specifier in PEER_ENTRIES {
        run(|log| async move {
            let code = peer_entry(specifier);
            let built = start_peer(&code, &peer_handler("peer")).await;
            write_with_the_runs_held(&built).await;
            let built = rebuild_peer_and_restart(built, &code, &peer_handler("edited")).await;
            assert!(results(&built).is_empty(), "{specifier}: {:?}", results(&built));
            assert_eq!(after_rows(&built), 0, "{specifier}: the gone run is done");
            assert_eq!(log.named("after_hook_gone").len(), 1, "{specifier}: {:?}", log.named("after_hook_gone"));
        });
    }
}

/// A module of `notes` that registers `(ctx) => handler(ctx)` on the create of a note, with `handler` the export
/// `export` of `./handlers`.
fn wrapper_module(export: &str) -> String {
    format!(
        "import {{ hooks }} from 'ferrobase:server'\nimport {{ {export} as handler }} from './handlers'\n\
         hooks.after('notes/notes', 'create', (ctx) => handler(ctx))\n"
    )
}

/// Builds a copy of the fixture `faults` whose `notes` server files are `files` (each `(path, text)`, relative to
/// `packages/notes/server`), and loads the bundle in a pool: `Err` with the text of the refusal of the load.
async fn load(files: &[(&str, &str)]) -> Result<(), String> {
    use ferrobase_data::{PackageName, Schema};
    let app = server_code::fixture_copy("faults");
    let server = app.path().join("packages/notes/server");
    for (path, text) in files {
        std::fs::write(server.join(path), text).unwrap();
    }
    let bundle = server_code::built_bundle(app.path()).await;
    let schema_json = server_code::compiled_schema(app.path()).await;
    let mut schema = Schema::from_compiled(&PackageName::builtin(), ferrobase_sync::test_support::CORE_SCHEMA).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), &schema_json).unwrap()).unwrap();
    let pool = PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() };
    let timer = Arc::new(ferrobase_data::FrozenTimer::new());
    // The pool ends on the blocking thread too: its drop waits for its threads.
    ferrobase_log::spawn_blocking(move || {
        ferrobase_js::Pool::start_with_timer(bundle, Arc::new(schema), pool, timer).map(drop).map_err(|error| error.to_string())
    })
    .await
    .unwrap()
}

/// Item m5 of the branch review (controller ruling): the fingerprint of an inline function holds the path of its module.
/// So two modules of one package that register the same wrapper text, each on its own imported handler, load. Red
/// before the fix: `after_hook_duplicate`, as the two have one hash.
#[test]
fn the_same_wrapper_text_in_two_modules_loads() {
    run(|_log| async move {
        let entry = "import { hooks } from 'ferrobase:server'\nimport './a'\nimport './b'\nvoid hooks\n";
        let (first, second, code) = (wrapper_module("first"), wrapper_module("second"), handlers("first"));
        let files = [("index.ts", entry), ("a.ts", first.as_str()), ("b.ts", second.as_str()), ("handlers.ts", code.as_str())];
        if let Err(error) = load(&files).await {
            panic!("the load refused two modules with one wrapper text: {error}");
        }
    });
}

/// The twin of `the_same_wrapper_text_in_two_modules_loads`: the same wrapper text two times in one module, on one
/// collection and operation, is a duplicate, and the load stops with `after_hook_duplicate`.
#[test]
fn the_same_wrapper_text_two_times_in_one_module_stops_the_load() {
    run(|_log| async move {
        let entry = "import { hooks } from 'ferrobase:server'\nimport { first, second } from './handlers'\n\
                     hooks.after('notes/notes', 'create', (ctx) => first(ctx))\n\
                     hooks.after('notes/notes', 'create', (ctx) => first(ctx))\nvoid second\n";
        let code = handlers("first");
        let files = [("index.ts", entry), ("handlers.ts", code.as_str())];
        let error = load(&files).await.expect_err("the load took a duplicate");
        assert!(error.contains("after_hook_duplicate"), "{error}");
    });
}
