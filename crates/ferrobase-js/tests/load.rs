//! One runtime: the load of a server bundle, the module `ferrobase:server`, the globals of part 3a and the
//! registration table (docs/specs/2026-12-06-js-runtime-3-design.md, sections 6.1, 6.7, 7.2, 7.4, 12.2 and 15).
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ferrobase_data::{CollectionName, HookTimer, Operation, PackageName, Schema};
use ferrobase_js::{Bundle, LoadError, MAX_REGISTRATIONS, RawRegistration, Registrations, RuntimeSettings, RuntimeThread};
use ferrobase_testlog::Event;

use crate::support::test_path;

/// The compiled schema of the package `notes` (`ferrobase_sync::test_support::notes_harness::SCHEMA`, copied:
/// `ferrobase-js` does not depend on `ferrobase-sync`).
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "authors": {
            "fields": {
                "name": { "type": "text", "required": false },
                "user": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "text", "required": false, "read": { "user": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "user": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "author": { "type": "relation", "target": "authors", "onDelete": "cascade", "required": true },
                "parent": { "type": "relation", "target": "notes", "onDelete": "setNull", "required": false },
                "label": { "type": "relation", "target": "labels", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["author"], "unique": false }, { "fields": ["parent"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "comments": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "body": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }, { "fields": ["author"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": {}, "delete": {} }
        },
        "labels": {
            "fields": { "project": { "type": "text", "required": true }, "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "tasks": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": true },
                "project": { "type": "text", "required": true },
                "title": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn access() -> ferrobase_data::PackageAccess {
    ferrobase_data::PackageAccess::single(PackageName::parse("notes").unwrap())
}

fn bundle(code: &str) -> Bundle {
    crate::support::single(ferrobase_data::PackageName::parse("notes").unwrap(), code, None, "test-build")
}

fn start_with(code: &str, settings: &RuntimeSettings) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
    RuntimeThread::start(&bundle(code), settings)
}

/// The settings of a test that does not test the time limit: a load limit of one hour, so that a busy machine does
/// not change the result. A test of the time limit gives its own small limit and code that never ends.
fn untimed() -> RuntimeSettings {
    RuntimeSettings { load_limit: Duration::from_secs(3600), ..RuntimeSettings::default() }
}

fn start(code: &str) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
    start_with(code, &untimed())
}

/// The error of a load of the package `notes` without its `Package` wrapper: the tests of this file load one package, and
/// the wrapper must be there, with the package `notes`. Only a time limit, the memory limit, a fault of the glue and the cap of
/// registrations come with no wrapper.
fn in_package(error: LoadError) -> LoadError {
    match error {
        LoadError::Package { package, error } => {
            assert_eq!(package.as_str(), "notes");
            *error
        }
        LoadError::Timeout(_) | LoadError::MemoryLimit { .. } | LoadError::Glue(_) | LoadError::Registration { .. } => error,
        other => panic!("the load error of a package has no Package wrapper: {other:?}"),
    }
}

fn load_error_with(code: &str, settings: &RuntimeSettings) -> LoadError {
    match start_with(code, settings) {
        Ok((_, raw)) => panic!("the load must fail; it gave {raw:?}"),
        Err(error) => in_package(error),
    }
}

fn load_error(code: &str) -> LoadError {
    load_error_with(code, &untimed())
}

/// The result of `Registrations::check` for a bundle that loads.
fn check(code: &str) -> Result<Registrations, LoadError> {
    let (_runtime, raw) = start(code).unwrap();
    Registrations::check(raw, &schema(), &access())
}

/// The registration error of a bundle that loads: its message and its position.
fn refused(code: &str) -> (String, String) {
    match check(code) {
        Ok(table) => panic!("the table must be refused; it is {table:?}"),
        Err(LoadError::Registration { message, position, .. }) => (message, position),
        Err(other) => panic!("the error must be a registration error; it is {other:?}"),
    }
}

/// A runtime that loaded `code`, for `eval_for_tests`.
fn runtime(code: &str) -> RuntimeThread {
    start(code).unwrap().0
}

/// The text of the error that `eval_for_tests` gave, or of its value.
fn eval(runtime: &RuntimeThread, script: &str) -> String {
    match runtime.eval_for_tests(script) {
        Ok(value) => value,
        Err(error) => panic!("the script {script:?} failed: {error}"),
    }
}

const GOOD: &str = r"
import { hooks, jobs } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', () => {})
hooks.before('notes/notes', 'create', () => {})
hooks.before('notes/notes', 'create', () => {})
hooks.beforeCommit('notes/notes', () => {})
hooks.after('notes/notes', 'update', () => {})
jobs.define('send-notice', () => {}, { attempts: 3 })
";

#[test]
fn a_good_bundle_gives_its_table_in_registration_order() {
    let (_runtime, raw) = start(GOOD).unwrap();
    let table = Registrations::check(raw, &schema(), &access()).unwrap();
    assert_eq!(table.all.len(), 6);
    let notes = CollectionName::parse("notes/notes").unwrap();
    assert_eq!(table.hooks.before[&(notes.clone(), Operation::Create)], vec![1, 2]);
    assert_eq!(table.hooks.guard[&(notes.clone(), Operation::Create)], vec![0]);
    assert_eq!(table.hooks.before_commit, vec![(3, notes.clone())]);
    assert_eq!(table.hooks.after[&(notes, Operation::Update)], vec![4]);
    assert_eq!(table.job_of(&PackageName::parse("notes").unwrap(), "send-notice"), Some(5));
    assert_eq!(table.all[5].attempts, Some(3));
    assert!(table.all[1].position.starts_with("server/notes.js:4:"), "{}", table.all[1].position);
    let indexes: Vec<usize> = table.all.iter().map(|registration| registration.index).collect();
    assert_eq!(indexes, [0, 1, 2, 3, 4, 5]);
}

#[test]
fn two_loads_of_one_bundle_give_the_same_raw_table() {
    let (_first, first) = start(GOOD).unwrap();
    let (_second, second) = start(GOOD).unwrap();
    assert_eq!(first.len(), 6);
    assert_eq!(first, second);
}

#[test]
fn a_bundle_that_registers_by_a_random_value_gives_another_raw_table_on_each_load() {
    // Spec 7.2: `registration_differs` is for this bundle. Task 12 compares the tables of the runtimes of a pool.
    let random = "import { jobs } from 'ferrobase:server'\njobs.define(crypto.randomUUID(), () => {})\n";
    let (_first, first) = start(random).unwrap();
    let (_second, second) = start(random).unwrap();
    assert_eq!((first.len(), second.len()), (1, 1));
    assert_ne!(first, second);
    assert_eq!(LoadError::RegistrationDiffers.code(), "registration_differs");
}

#[test]
fn a_hook_can_be_an_async_function_for_each_kind() {
    let table = check(
        "import { hooks, jobs } from 'ferrobase:server'\n\
         hooks.guard('notes/notes', 'delete', async () => {})\n\
         hooks.before('notes/notes', 'update', async () => {})\n\
         hooks.beforeCommit('notes/notes', async () => {})\n\
         hooks.after('notes/notes', 'delete', async () => {})\n\
         jobs.define('step', async () => {})\n",
    )
    .unwrap();
    assert_eq!(table.all.len(), 5);
    assert_eq!(table.all[4].attempts, None);
}

#[test]
fn a_registration_in_a_promise_callback_of_the_load_counts_in_its_order() {
    let table = check(
        "import { hooks } from 'ferrobase:server'\n\
         Promise.resolve().then(() => hooks.before('notes/notes', 'create', () => {}))\n\
         hooks.guard('notes/notes', 'create', () => {})\n",
    )
    .unwrap();
    let notes = CollectionName::parse("notes/notes").unwrap();
    assert_eq!(table.hooks.guard[&(notes.clone(), Operation::Create)], vec![0]);
    assert_eq!(table.hooks.before[&(notes, Operation::Create)], vec![1]);
}

#[test]
fn a_throw_at_load_fails_with_its_message() {
    let error =
        load_error("import { hooks } from 'ferrobase:server'\nconst ready = false\nif (!ready) throw new Error('the config is missing')\n");
    let LoadError::Bundle(message) = &error else { panic!("{error:?}") };
    assert!(message.contains("the config is missing"), "{message}");
    // The stack, with the position in the bundle as QuickJS gives it (plan 2 maps it to the TypeScript source).
    assert!(message.contains("server/notes.js:3:"), "{message}");
    assert_eq!(error.code(), "bundle");
    let host = std::env::current_dir().unwrap();
    assert!(!message.contains(host.to_str().unwrap()), "{message}");
}

#[test]
fn a_thrown_value_that_is_not_an_error_and_a_long_message_are_bounded() {
    let error = load_error("throw 'x'.repeat(1 << 20)\n");
    let LoadError::Bundle(message) = &error else { panic!("{error:?}") };
    assert!(message.starts_with("xxx"), "{}", &message[..20]);
    assert!(message.len() <= 8 * 1024, "{}", message.len());
}

#[test]
fn a_syntax_error_in_the_bundle_names_its_position() {
    let error = load_error("const a = 1\nconst a = 2\n");
    let LoadError::Bundle(message) = &error else { panic!("{error:?}") };
    assert!(message.contains("SyntaxError"), "{message}");
    assert!(message.contains("server/notes.js:2:"), "{message}");
}

#[test]
fn a_load_that_never_ends_fails_at_the_load_limit() {
    let settings = RuntimeSettings { load_limit: Duration::from_millis(50), ..RuntimeSettings::default() };
    let error = load_error_with("for (;;) {}\n", &settings);
    assert!(matches!(error, LoadError::Timeout(limit) if limit == Duration::from_millis(50)), "{error:?}");
    assert_eq!(error.code(), "timeout");
}

#[test]
fn a_loop_of_promise_callbacks_that_never_ends_fails_at_the_load_limit() {
    let settings = RuntimeSettings { load_limit: Duration::from_millis(50), ..RuntimeSettings::default() };
    // `again` returns nothing: a returned promise would make a chain that holds each promise, and the memory limit would
    // then end the load before the time limit.
    let error = load_error_with("const again = () => { Promise.resolve().then(again) }\nagain()\n", &settings);
    assert!(matches!(error, LoadError::Timeout(_)), "{error:?}");
}

#[test]
fn a_top_level_await_passes_and_a_pending_one_fails_at_once() {
    let table = check(
        "import { hooks } from 'ferrobase:server'\n\
         const name = await Promise.resolve('notes/notes')\n\
         hooks.before(name, 'create', () => {})\n",
    )
    .unwrap();
    assert_eq!(table.all.len(), 1);
    // A limit of one hour: the test returns, so the failure did not wait for the limit.
    let settings = RuntimeSettings { load_limit: Duration::from_secs(3600), ..RuntimeSettings::default() };
    let error = load_error_with("await new Promise(() => {})\n", &settings);
    assert!(
        matches!(&error, LoadError::Bundle(message) if message == "the entry module awaits a promise that nothing resolves"),
        "{error:?}"
    );
}

#[test]
fn a_rejected_top_level_await_fails_with_its_reason() {
    let error = load_error("await Promise.reject(new TypeError('no answer'))\n");
    assert!(matches!(&error, LoadError::Bundle(message) if message.contains("TypeError: no answer")), "{error:?}");
}

#[test]
fn memory_growth_at_load_gives_the_memory_error() {
    let settings = RuntimeSettings { loaded_memory_max_bytes: 32 * 1024 * 1024, ..untimed() };
    // The bounded cases first: with no memory limit, the first of them loads and the test fails before an endless one.
    for code in [
        "const buffer = new ArrayBuffer(2 ** 30)\n",
        "const text = 'x'.repeat(2 ** 29)\n",
        "let a = [1]\nfor (;;) a = a.concat(a)\n",
        "const held = []\nfor (;;) held.push(new Uint8Array(1 << 20))\n",
    ] {
        let error = load_error_with(code, &settings);
        assert!(matches!(error, LoadError::MemoryLimit { bytes } if bytes == 32 * 1024 * 1024), "{code}: {error:?}");
        assert_eq!(error.code(), "out_of_memory");
    }
}

/// The script that made QuickJS drop a promise job at the memory limit, at the top level of the entry module, with and
/// without the `resolve()` that queues the job. Its `catch` cannot keep the load going (G125): the load fails with the
/// memory error in both cases, not as a module that never loads.
#[test]
fn a_promise_job_dropped_at_the_memory_limit_fails_the_load_with_the_memory_error() {
    let settings = RuntimeSettings { loaded_memory_max_bytes: 16 * 1024 * 1024, ..untimed() };
    for resolve in [false, true] {
        let error = load_error_with(&crate::support::dropped_job(resolve), &settings);
        assert!(matches!(error, LoadError::MemoryLimit { bytes } if bytes == 16 * 1024 * 1024), "{resolve}: {error:?}");
    }
}

/// Runs `name` of this test binary in a child process with `FERROBASE_CHILD` set, and returns its output.
/// A child that aborts fails the parent's assertion; it does not take the test binary down.
fn in_child(name: &str) -> std::process::Output {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test_path(module_path!(), name), "--nocapture", "--test-threads", "1"])
        .env("FERROBASE_CHILD", "1")
        .output()
        .unwrap()
}

#[test]
fn unbounded_recursion_at_load_is_a_clean_error_not_an_abort() {
    if std::env::var_os("FERROBASE_CHILD").is_some() {
        let error = load_error("function deeper(n) { return deeper(n + 1) + 1 }\ndeeper(0)\n");
        assert!(matches!(&error, LoadError::Bundle(message) if message.contains("Maximum call stack size exceeded")), "{error:?}");
        // The runtime still serves a load after the error: the thread and the process are whole.
        assert_eq!(check(GOOD).unwrap().all.len(), 6);
        println!("the child ended");
        return;
    }
    let output = in_child("unbounded_recursion_at_load_is_a_clean_error_not_an_abort");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "status {:?}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
    assert!(stdout.contains("the child ended"), "{stdout}");
}

#[test]
fn a_registration_for_a_collection_that_does_not_exist_names_it_and_its_line() {
    let (message, position) = refused("import { hooks } from 'ferrobase:server'\n\nhooks.before('notes/drafts', 'create', () => {})\n");
    assert!(message.contains("notes/drafts"), "{message}");
    assert!(position.starts_with("server/notes.js:3:"), "{position}");
    let error = check("import { hooks } from 'ferrobase:server'\nhooks.beforeCommit('mail/messages', () => {})\n").unwrap_err();
    assert!(error.to_string().contains("mail/messages") && error.to_string().contains("server/notes.js:2:"), "{error}");
    // A collection of a package that is not installed does not exist: the code of the record API (plan 4a-2, fix round 1).
    assert_eq!(error.code(), "unknown_collection");
    // A missing collection of the package itself is a plain registration error.
    let error = check("import { hooks } from 'ferrobase:server'\nhooks.beforeCommit('notes/drafts', () => {})\n").unwrap_err();
    assert_eq!(error.code(), "registration");
}

#[test]
fn a_registration_for_an_address_that_does_not_parse() {
    for (address, shown) in [("'Notes/Notes'", "Notes/Notes"), ("42", "not a text"), ("'a/b/c'", "a/b/c")] {
        let (message, _) = refused(&format!("import {{ hooks }} from 'ferrobase:server'\nhooks.after({address}, 'create', () => {{}})\n"));
        assert!(message.contains(shown), "{address}: {message}");
    }
}

#[test]
fn an_operation_that_does_not_exist() {
    let (message, position) = refused("import { hooks } from 'ferrobase:server'\nhooks.guard('notes/notes', 'insert', () => {})\n");
    assert!(message.contains("insert") && message.contains("notes/notes"), "{message}");
    assert!(position.starts_with("server/notes.js:2:"), "{position}");
    let (message, _) = refused("import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', undefined, () => {})\n");
    assert!(message.contains("operation"), "{message}");
}

#[test]
fn a_hook_that_is_not_a_function() {
    let (message, position) = refused("import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', 'create', { run: true })\n");
    assert!(message.contains("not a function") && message.contains("notes/notes"), "{message}");
    assert!(position.starts_with("server/notes.js:2:"), "{position}");
    let (message, _) = refused("import { jobs } from 'ferrobase:server'\njobs.define('step', 'run')\n");
    assert!(message.contains("not a function") && message.contains("step"), "{message}");
}

#[test]
fn a_job_name_twice() {
    let (message, position) =
        refused("import { jobs } from 'ferrobase:server'\njobs.define('send-notice', () => {})\njobs.define('send-notice', () => {})\n");
    assert!(message.contains("send-notice") && message.contains("twice"), "{message}");
    assert!(position.starts_with("server/notes.js:3:"), "{position}");
}

#[test]
fn an_empty_job_name_and_a_job_name_that_is_not_a_text() {
    let (message, _) = refused("import { jobs } from 'ferrobase:server'\njobs.define('', () => {})\n");
    assert!(message.contains("job name") && message.contains("is not valid"), "{message}");
    let (message, _) = refused("import { jobs } from 'ferrobase:server'\njobs.define(7, () => {})\n");
    assert!(message.contains("not a text"), "{message}");
}

#[test]
fn a_job_with_attempts_that_are_not_a_whole_number_from_1_to_100() {
    for options in
        ["{ attempts: 0 }", "{ attempts: 1.5 }", "{ attempts: '3' }", "{ attempts: 101 }", "{ attempts: -1 }", "{ attempts: NaN }", "7"]
    {
        let (message, _) = refused(&format!("import {{ jobs }} from 'ferrobase:server'\njobs.define('step', () => {{}}, {options})\n"));
        assert!(message.contains("attempts") && message.contains("step"), "{options}: {message}");
    }
    let table = check("import { jobs } from 'ferrobase:server'\njobs.define('a', () => {}, { attempts: 1 })\njobs.define('b', () => {}, { attempts: 100 })\njobs.define('c', () => {}, {})\n").unwrap();
    let attempts: Vec<Option<u32>> = table.all.iter().map(|registration| registration.attempts).collect();
    assert_eq!(attempts, [Some(1), Some(100), None]);
}

#[test]
fn the_same_guard_twice_is_permitted_in_order() {
    let table = check(
        "import { hooks } from 'ferrobase:server'\nconst same = () => {}\nhooks.guard('notes/notes', 'update', same)\nhooks.guard('notes/notes', 'update', same)\n",
    )
    .unwrap();
    let notes = CollectionName::parse("notes/notes").unwrap();
    assert_eq!(table.hooks.guard[&(notes, Operation::Update)], vec![0, 1]);
}

#[test]
fn a_registration_after_the_load_throws_unavailable_here() {
    let runtime = runtime("import { hooks } from 'ferrobase:server'\nglobalThis.late = hooks\n");
    let code = eval(
        &runtime,
        "try { late.before('notes/notes', 'create', () => {}); 'no error' } catch (error) { `${error.name} ${error.code}` }",
    );
    assert_eq!(code, "FerrobaseError unavailable_here");
}

#[test]
fn a_registration_from_a_promise_that_settles_after_the_load_throws_unavailable_here() {
    let runtime = runtime(
        "import { jobs } from 'ferrobase:server'\n\
         let release\n\
         new Promise((resolve) => { release = resolve }).then(() => {\n\
             try { jobs.define('late', () => {}) ; globalThis.seen = 'no error' } catch (error) { globalThis.seen = error.code }\n\
         })\n\
         globalThis.release = () => release()\n",
    );
    assert_eq!(eval(&runtime, "release(); 'released'"), "released");
    assert_eq!(eval(&runtime, "seen"), "unavailable_here");
}

#[test]
fn each_primitive_throws_unavailable_here_at_load() {
    let (runtime, raw) = start(
        "import { db, can, authorize, jobs, kv } from 'ferrobase:server'\n\
         const codes = []\n\
         const attempt = (run) => { try { run(); codes.push('no error') } catch (error) { codes.push(error.code) } }\n\
         attempt(() => db.get('notes/notes', 'x'))\n\
         attempt(() => db.find('notes/notes'))\n\
         attempt(() => can({ id: 'u', role: 'member' }, 'read', 'notes/notes', {}))\n\
         attempt(() => authorize({ id: 'u', role: 'member' }, 'read', 'notes/notes', {}))\n\
         attempt(() => jobs.enqueue('step', {}))\n\
         attempt(() => kv.get('k'))\n\
         attempt(() => kv.set('k', 1))\n\
         attempt(() => kv.delete('k'))\n\
         attempt(() => kv.list())\n\
         globalThis.codes = codes.join(',')\n\
         jobs.define(codes.length === 9 && codes.every((code) => code === 'unavailable_here') ? 'all-unavailable' : 'not-all', () => {})\n",
    )
    .unwrap();
    // A job name cannot hold the list of codes (it is at most 64 characters of `[a-z][a-z0-9_.:-]*`), so the list is
    // also in a global.
    assert_eq!(eval(&runtime, "codes"), ["unavailable_here"; 9].join(","));
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0].job.as_deref(), Some("all-unavailable"));
}

#[test]
fn each_database_function_throws_unavailable_here_at_load() {
    let runtime = runtime("import { db } from 'ferrobase:server'\nglobalThis.db = db\n");
    let codes = eval(
        &runtime,
        "['get', 'find', 'create', 'update', 'delete', 'batch', 'as', 'sql', 'transaction'].map((name) => {\n\
             try { db[name](); return name + ' no error' } catch (error) { return error.code }\n\
         }).join(',')",
    );
    assert_eq!(codes, ["unavailable_here"; 9].join(","));
}

#[test]
fn a_ferrobase_error_is_an_error_with_a_name_a_code_and_a_message() {
    let runtime = runtime("import { can } from 'ferrobase:server'\nglobalThis.can = can\n");
    let shape = eval(
        &runtime,
        "try { can() } catch (error) { [error instanceof Error, error.name, error.code, typeof error.message, error.message.length > 0, 'field' in error, 'reason' in error].join(' ') }",
    );
    assert_eq!(shape, "true FerrobaseError unavailable_here string true false false");
}

#[test]
fn the_objects_of_the_module_are_frozen() {
    let runtime = runtime("import { hooks, jobs, db, log } from 'ferrobase:server'\nglobalThis.parts = [hooks, jobs, db, log]\n");
    assert_eq!(eval(&runtime, "parts.every((part) => Object.isFrozen(part))"), "true");
}

#[test]
fn a_bundle_with_no_registration_gives_an_empty_table() {
    let empty = Bundle::empty();
    assert_eq!((empty.modules.len(), empty.packages.len()), (0, 0));
    let (_runtime, raw) = RuntimeThread::start(&empty, &RuntimeSettings::default()).unwrap();
    let table = Registrations::check(raw, &schema(), &access()).unwrap();
    assert!(table.all.is_empty() && table.jobs.is_empty());
    assert_eq!(table.hooks, ferrobase_data::HookTable::default());
}

#[test]
fn the_default_settings() {
    let settings = RuntimeSettings::default();
    assert_eq!((settings.memory_bytes, settings.load_limit), (128 * 1024 * 1024, Duration::from_secs(5)));
}

/// The names that `client/src/server.d.ts` exports from `ferrobase:server` (`export const` and `export function`).
fn declared_exports() -> Vec<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../client/src/server.d.ts");
    let text = std::fs::read_to_string(path).unwrap();
    let mut names: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let rest = line.strip_prefix("export const ").or_else(|| line.strip_prefix("export function "))?;
            Some(rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect())
        })
        .collect();
    names.sort();
    names
}

#[test]
fn the_module_exports_exactly_the_names_that_the_declarations_give() {
    let declared = declared_exports();
    // The read of the declarations finds the names: each name once, and the parts that the module had first.
    let mut once = declared.clone();
    once.dedup();
    assert_eq!(once, declared, "a name is declared twice");
    for name in ["db", "hooks", "jobs", "log"] {
        assert!(declared.iter().any(|declared| declared == name), "{name} is not declared: {declared:?}");
    }
    // Only the entry module of a package imports `ferrobase:server`, so the entry keeps its namespace.
    let runtime = runtime("import * as server from 'ferrobase:server'\nglobalThis.exported = Object.keys(server).sort().join(',')\n");
    let exported = eval(&runtime, "globalThis.exported");
    // The names that the declarations leave out: the entry that the build generates calls them, for the data steps of the
    // migrations (`migration_step.rs`) and for the seed (`seed_call.rs`); app code does not.
    let hidden = ["__registerMigrationStep", "__registerSeed"];
    let visible: Vec<&str> = exported.split(',').filter(|name| !hidden.contains(name)).collect();
    assert_eq!(visible.join(","), declared.join(","));
    for name in hidden {
        assert!(exported.split(',').any(|exported| exported == name), "{name} is not exported: {exported}");
    }
}

/// The export `build` is the identity of the bundle (G85, ruling 10): the same JSON value, frozen at each level, with a
/// `packages` that has no prototype, so no code can change it.
#[test]
fn the_server_module_exports_the_frozen_identity_of_the_bundle() {
    const A: &str = "0123456789abcdef0123456789abcdef01234567";
    const CODE: &str = "import { build } from 'ferrobase:server'\nglobalThis.b = build\n";
    let identity = ferrobase_data::BuildIdentity {
        app: ferrobase_data::AppBuild { built_at: Some(1_797_465_600_000), commit: Some(A.to_string()) },
        packages: [("notes".to_string(), ferrobase_data::PackageBuild { commit: None, version: "1.2.3".to_string() })].into(),
        server: ferrobase_data::ServerBuild { version: "9.9.9".to_string() },
    };
    let bundle = Bundle { build: identity.clone(), ..bundle(CODE) };
    let (rt, _raw) = RuntimeThread::start(&bundle, &untimed()).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&eval(&rt, "JSON.stringify(globalThis.b)")).unwrap(),
        serde_json::to_value(&identity).unwrap()
    );
    assert_eq!(
        eval(
            &rt,
            "[Object.isFrozen(b), Object.isFrozen(b.app), Object.isFrozen(b.server), Object.isFrozen(b.packages), \
             Object.isFrozen(b.packages.notes), Object.getPrototypeOf(b.packages) === null].join()"
        ),
        "true,true,true,true,true,true"
    );
    assert_eq!(eval(&rt, "(() => { 'use strict'; try { b.app.commit = 'x'; return 'changed' } catch { return b.app.commit } })()"), A);
}

/// The names of `globalThis` after the load, sorted. A binding upgrade that adds a global fails here. The tests build
/// with the feature `test-support`, so the list has the test-only object `__test`.
const GLOBALS: &[&str] = &[
    "AbortController",
    "AbortSignal",
    "AggregateError",
    "Array",
    "ArrayBuffer",
    "AsyncDisposableStack",
    "Atomics",
    "BigInt",
    "BigInt64Array",
    "BigUint64Array",
    "Blob",
    "Boolean",
    "CompressionStream",
    "CryptoKey",
    "DOMException",
    "DataView",
    "Date",
    "DisposableStack",
    "Error",
    "EvalError",
    "Event",
    "EventTarget",
    "FinalizationRegistry",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "Function",
    "Headers",
    "Infinity",
    "Int16Array",
    "Int32Array",
    "Int8Array",
    "InternalError",
    "Iterator",
    "JSON",
    "Map",
    "Math",
    "NaN",
    "Number",
    "Object",
    "Promise",
    "Proxy",
    "RangeError",
    "ReadableStream",
    "ReadableStreamDefaultController",
    "ReadableStreamDefaultReader",
    "ReferenceError",
    "Reflect",
    "RegExp",
    "Request",
    "Response",
    "Set",
    "SharedArrayBuffer",
    "String",
    "SubtleCrypto",
    "SuppressedError",
    "Symbol",
    "SyntaxError",
    "TextDecoder",
    "TextEncoder",
    "TransformStream",
    "TransformStreamDefaultController",
    "TypeError",
    "URIError",
    "URL",
    "URLSearchParams",
    "Uint16Array",
    "Uint32Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "WeakMap",
    "WeakRef",
    "WeakSet",
    "WritableStream",
    "WritableStreamDefaultController",
    "WritableStreamDefaultWriter",
    "__test",
    "atob",
    "btoa",
    "clearInterval",
    "clearTimeout",
    "console",
    "crypto",
    "decodeURI",
    "decodeURIComponent",
    "encodeURI",
    "encodeURIComponent",
    "escape",
    "eval",
    "fetch",
    "globalThis",
    "isFinite",
    "isNaN",
    "parseFloat",
    "parseInt",
    "queueMicrotask",
    "setInterval",
    "setTimeout",
    "structuredClone",
    "undefined",
    "unescape",
];

#[test]
fn global_this_holds_only_the_listed_names() {
    let loaded = runtime(GOOD);
    let names = eval(&loaded, "Object.getOwnPropertyNames(globalThis).sort().join(',')");
    assert_eq!(names, GLOBALS.join(","));
    // The bundle sees the same list at its first line: nothing of the module's set-up is left for it.
    let first_line = runtime("const seen = Object.getOwnPropertyNames(globalThis).sort().join(',')\nglobalThis.seen = seen\n");
    assert_eq!(eval(&first_line, "seen"), GLOBALS.join(","));
}

#[test]
fn the_globals_of_3a() {
    let runtime = runtime("");
    let types = eval(
        &runtime,
        "['Date', 'Math', 'Promise', 'Uint8Array', 'eval', 'console', 'crypto', 'TextEncoder', 'TextDecoder', 'queueMicrotask',\n\
          'fetch', 'setTimeout', 'setInterval', 'clearTimeout', 'clearInterval',\n\
          'process', 'require', 'Buffer', 'fs', 'XMLHttpRequest', 'WebSocket', 'performance', 'std', 'os', 'Deno', 'Bun', 'module', 'exports']\n\
             .map((name) => name + ':' + eval('typeof ' + name)).join(' ')",
    );
    assert_eq!(
        types,
        "Date:function Math:object Promise:function Uint8Array:function eval:function console:object crypto:object \
         TextEncoder:function TextDecoder:function queueMicrotask:function \
         fetch:function setTimeout:function setInterval:function clearTimeout:function clearInterval:function \
         process:undefined require:undefined Buffer:undefined fs:undefined XMLHttpRequest:undefined WebSocket:undefined \
         performance:undefined std:undefined os:undefined Deno:undefined Bun:undefined module:undefined exports:undefined"
    );
    for call in ["fetch('https://example.com')", "setTimeout(() => {})", "setInterval(() => {}, 1)", "clearTimeout(1)", "clearInterval(1)"]
    {
        let code = eval(&runtime, &format!("try {{ {call}; 'no error' }} catch (error) {{ error.code }}"));
        assert_eq!(code, "unavailable_here", "{call}");
    }
    let uuid = eval(&runtime, "crypto.randomUUID()");
    let pattern = |text: &str| {
        let parts: Vec<&str> = text.split('-').collect();
        let lengths: Vec<usize> = parts.iter().map(|part| part.len()).collect();
        lengths == [8, 4, 4, 4, 12]
            && text.chars().all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c))
            && parts[2].starts_with('4')
            && parts[3].starts_with(['8', '9', 'a', 'b'])
    };
    assert!(pattern(&uuid), "{uuid}");
    assert_ne!(uuid, eval(&runtime, "crypto.randomUUID()"));
    assert_eq!(eval(&runtime, "new TextDecoder().decode(new TextEncoder().encode('é'))"), "é");
    assert_eq!(eval(&runtime, "eval('1 + 1') + new Function('return 3')()"), "5");
    assert_eq!(
        eval(&runtime, "let order = []; queueMicrotask(() => order.push(2)); order.push(1); Promise.resolve().then(() => order.join(''))"),
        "12"
    );
}

#[test]
fn crypto_get_random_values_fills_an_integer_array_and_refuses_other_input() {
    let runtime = runtime("");
    assert_eq!(eval(&runtime, "const a = new Uint32Array(64); crypto.getRandomValues(a) === a && a.some((v) => v !== 0)"), "true");
    assert_eq!(
        eval(
            &runtime,
            "const b = new Uint8Array(16); const view = new Uint8Array(b.buffer, 4, 8); crypto.getRandomValues(view); b.slice(0, 4).every((v) => v === 0) && b.slice(12).every((v) => v === 0)"
        ),
        "true"
    );
    assert_eq!(eval(&runtime, "try { crypto.getRandomValues(new Float64Array(2)); 'no error' } catch (error) { error.name }"), "TypeError");
    assert_eq!(
        eval(&runtime, "try { crypto.getRandomValues(new Uint8Array(65537)); 'no error' } catch (error) { error.name }"),
        "QuotaExceededError"
    );
    assert_eq!(eval(&runtime, "crypto.getRandomValues(new Uint8Array(65536)).length"), "65536");
}

#[test]
fn text_encoder_and_text_decoder_follow_utf_8() {
    let runtime = runtime("");
    let cases = [
        ("Array.from(new TextEncoder().encode('a€😀')).join(',')", "97,226,130,172,240,159,152,128"),
        // A lone surrogate becomes U+FFFD.
        ("Array.from(new TextEncoder().encode('\\ud800x')).join(',')", "239,191,189,120"),
        ("new TextEncoder().encoding", "utf-8"),
        ("new TextDecoder().decode(new Uint8Array([0xf0, 0x9f, 0x98, 0x80]))", "😀"),
        // A bad sequence, a truncated sequence, an overlong form and a surrogate in UTF-8 become U+FFFD.
        ("new TextDecoder().decode(new Uint8Array([0x61, 0xff, 0x62])) === 'a\\ufffdb'", "true"),
        ("new TextDecoder().decode(new Uint8Array([0xe2, 0x82])) === '\\ufffd'", "true"),
        ("new TextDecoder().decode(new Uint8Array([0xc0, 0xaf])) === '\\ufffd\\ufffd'", "true"),
        ("new TextDecoder().decode(new Uint8Array([0xed, 0xa0, 0x80])) === '\\ufffd\\ufffd\\ufffd'", "true"),
        ("new TextDecoder().decode(new Uint8Array([0xef, 0xbb, 0xbf, 0x61]))", "a"),
        ("new TextDecoder('utf-8', { ignoreBOM: true }).decode(new Uint8Array([0xef, 0xbb, 0xbf, 0x61])) === '\\ufeffa'", "true"),
        (
            "try { new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([0xff])); 'no error' } catch (error) { error.name }",
            "TypeError",
        ),
        ("try { new TextDecoder('latin1'); 'no error' } catch (error) { error.name }", "RangeError"),
        ("new TextDecoder().decode(new TextEncoder().encode('x'.repeat(100000))).length", "100000"),
        ("new TextDecoder().decode(new Uint8Array([104, 105]).buffer)", "hi"),
        ("new TextDecoder().decode(new DataView(new Uint8Array([104, 105]).buffer))", "hi"),
        ("new TextDecoder().decode()", ""),
    ];
    for (script, expected) in cases {
        assert_eq!(eval(&runtime, script), expected, "{script}");
    }
}

#[test]
fn no_module_but_ferrobase_server_can_be_imported() {
    // Only the entry module of a package imports `ferrobase:server` (the resolver gives it the instance of its package); a
    // script that is no module of the bundle gets nothing, also not `ferrobase:server`.
    let runtime = runtime("import * as server from 'ferrobase:server'\nglobalThis.server = server\n");
    for name in [
        "std",
        "os",
        "qjs:std",
        "qjs:os",
        "fs",
        "node:fs",
        "node:child_process",
        "./other.js",
        "/etc/passwd",
        "https://example.com/x.js",
        "ferrobase:server",
        "ferrobase:runtime",
    ] {
        let result = eval(&runtime, &format!("import({name:?}).then(() => 'imported', (error) => 'refused: ' + error.message)"));
        assert!(result.starts_with("refused: "), "{name}: {result}");
    }
    assert_eq!(eval(&runtime, "typeof server.hooks"), "object");
}

#[test]
fn a_static_import_of_another_module_fails_the_load() {
    let error = load_error("import { readFileSync } from 'fs'\nreadFileSync('/etc/passwd')\n");
    assert_eq!(error.code(), "import_refused", "{error:?}");
}

#[test]
fn two_runtimes_of_one_bundle_share_no_state() {
    let code = "let count = 0\nglobalThis.bump = () => ++count\n";
    let first = runtime(code);
    let second = runtime(code);
    assert_eq!((eval(&first, "bump()"), eval(&first, "bump()")), ("1".to_string(), "2".to_string()));
    assert_eq!(eval(&second, "bump()"), "1");
    assert_eq!(eval(&second, "globalThis.mark = 'second'; typeof mark"), "string");
    assert_eq!(eval(&first, "typeof mark"), "undefined");
}

#[test]
fn the_clock_and_the_random_source_are_real() {
    let before = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    let runtime = runtime("globalThis.loadedAt = Date.now()\n");
    let loaded_at: u128 = eval(&runtime, "loadedAt").parse().unwrap();
    assert!(loaded_at >= before, "{loaded_at} {before}");
    let now: u128 = eval(&runtime, "Date.now()").parse().unwrap();
    assert!(now >= loaded_at);
    let draws = eval(&runtime, "new Set(Array.from({ length: 16 }, () => Math.random())).size");
    assert_eq!(draws, "16");
}

#[test]
fn the_runtime_thread_is_send() {
    fn send<T: Send>() {}
    send::<RuntimeThread>();
}

#[test]
fn dropping_the_runtime_ends_its_thread() {
    let runtime = runtime(GOOD);
    let ended = runtime.ended_for_tests().unwrap();
    assert!(runtime.ended_for_tests().is_none());
    drop(runtime);
    // The thread drops its end of the channel when it returns; `recv` waits for that event.
    assert!(ended.recv().is_err());
}

#[test]
fn a_panic_in_a_host_function_ends_the_thread_and_not_the_process() {
    let runtime = runtime(GOOD);
    let ended = runtime.ended_for_tests().unwrap();
    let result = runtime.panic_in_host_for_tests();
    assert!(result.is_err(), "{result:?}");
    assert!(ended.recv().is_err());
    assert!(runtime.eval_for_tests("1").is_err());
    drop(runtime);
    // The process is whole: a new runtime loads.
    assert_eq!(check(GOOD).unwrap().all.len(), 6);
}

/// The events of the load of `code`; the runtime thread carries the dispatcher of the thread that starts it.
fn events_of_load(code: &str) -> Vec<Event> {
    let (logs, started) = ferrobase_testlog::capture(|| start(code).map(|_| ()));
    started.unwrap();
    logs.events
}

fn server_code(events: &[Event]) -> Vec<&Event> {
    events.iter().filter(|event| event.target == "ferrobase::server_code").collect()
}

#[test]
fn console_and_log_make_events_of_server_code() {
    let events = events_of_load(
        "import { log } from 'ferrobase:server'\n\
         console.log('plain', { a: 1 }, 2)\n\
         console.error('also info')\n\
         log.warn('notes.notice', 'the note has no owner', { noteId: 'n1' })\n\
         log.debug('notes.debug', 'detail')\n\
         log.error('notes.error', 'broken')\n\
         log.info('notes.info', 'fine', undefined)\n",
    );
    let events = server_code(&events);
    let shown: Vec<_> =
        events.iter().map(|event| (event.level, event.field("context"), Some(event.message.as_str()), event.field("extra"))).collect();
    assert_eq!(
        shown,
        [
            (tracing::Level::INFO, Some("console"), Some(r#"plain {"a":1} 2"#), None),
            (tracing::Level::INFO, Some("console"), Some("also info"), None),
            (tracing::Level::WARN, Some("notes.notice"), Some("the note has no owner"), Some(r#"{"noteId":"n1"}"#)),
            (tracing::Level::DEBUG, Some("notes.debug"), Some("detail"), None),
            (tracing::Level::ERROR, Some("notes.error"), Some("broken"), None),
            (tracing::Level::INFO, Some("notes.info"), Some("fine"), None),
        ]
    );
}

#[test]
fn a_log_call_never_changes_a_result() {
    let table = check(
        "import { jobs } from 'ferrobase:server'\n\
         const cyclic = {}; cyclic.self = cyclic\n\
         console.log(cyclic, 10n, Symbol('s'), '\\ud800', { toJSON() { throw new Error('no') } })\n\
         console.log({ toString() { throw new Error('no') }, toJSON() { throw new Error('no') } })\n\
         jobs.define('after-the-log', () => {})\n",
    )
    .unwrap();
    assert_eq!(table.all.len(), 1);
}

#[test]
fn the_log_of_one_load_is_bounded_per_call_and_in_total() {
    // 2,000 calls of 1 MiB each: 2 GiB of text if nothing cut it.
    let events = events_of_load(
        "const big = 'é'.repeat(1 << 20)\nfor (let i = 0; i < 2000; i++) console.log(big)\nfor (let i = 0; i < 2000; i++) console.info('x', big)\n",
    );
    let logged = server_code(&events);
    assert!(!logged.is_empty());
    for event in &logged {
        let message = &event.message;
        assert!(message.len() <= 8 * 1024, "{}", message.len());
        assert!(message.starts_with('é'));
    }
    let total: usize = logged.iter().map(|event| event.message.len()).sum();
    assert!(total <= 1024 * 1024, "{total}");
    assert!(logged.len() < 4000, "{}", logged.len());
    let spent: Vec<&Event> = events.iter().filter(|event| event.is("log_budget_spent")).collect();
    assert_eq!(spent.len(), 1, "{spent:?}");
    assert_eq!(spent[0].level, tracing::Level::WARN);
}

/// Review 6 of 3a, item 5: the event of a log call keeps the text of server code as it is. The text format of the
/// binary quotes and escapes it one time (`ferrobase::log_format`), and the JSON format writes the original text. Before
/// the fix the native escaped it too, so the text log escaped it two times and JSON had `\n` for a line feed. Mutation:
/// the native escapes the text again → the message is `msg\\n…`.
#[test]
fn a_log_text_with_control_characters_keeps_its_characters_in_the_event() {
    let events = events_of_load(
        "import { log } from 'ferrobase:server'\n\
         log.info('ctx\\nINFO forged', 'msg\\n2026-12-06T00:00:00Z  INFO ferrobase: forged line \\x1b[31mRED\\u2028\\r\\x85 \\\\n', { a: '\\n' })\n\
         console.log('c\\nINFO forged2\\u2029\\x7f')\n",
    );
    let events = server_code(&events);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0].field("context"), Some("ctx\nINFO forged"));
    assert_eq!(events[0].message, "msg\n2026-12-06T00:00:00Z  INFO ferrobase: forged line \u{1b}[31mRED\u{2028}\r\u{85} \\n");
    assert_eq!(events[0].field("extra"), Some(r#"{"a":"\n"}"#));
    assert_eq!(events[1].message, "c\nINFO forged2\u{2029}\u{7f}");
}

#[test]
fn an_error_message_escapes_the_control_characters_of_server_code() {
    let error = LoadError::Bundle("a\nb\u{1b}[2J\r".to_string());
    assert_eq!(error.to_string(), r"the script failed: a\nb\u{1b}[2J\u{d}");
    let error = check("import { hooks } from 'ferrobase:server'\nhooks.before('notes/\\x1b[2J\\r', 'create', () => {})\n").unwrap_err();
    let text = error.to_string();
    assert!(text.contains(r"notes/\u{1b}[2J\u{d}"), "{text}");
    assert!(!text.chars().any(char::is_control), "{text:?}");
}

#[test]
fn a_job_name_must_be_short_and_of_the_allowed_characters() {
    for name in ["'Send'", "'a b'", "'a\\nb'", "'9lives'", "'x'.repeat(65)", "'é'"] {
        let (message, _) = refused(&format!("import {{ jobs }} from 'ferrobase:server'\njobs.define({name}, () => {{}})\n"));
        assert!(message.contains("job name"), "{name}: {message}");
        assert!(!message.chars().any(char::is_control), "{name}: {message:?}");
    }
    let table = check(
        "import { jobs } from 'ferrobase:server'\njobs.define('send-notice', () => {})\njobs.define('import.step:2', () => {})\njobs.define('a_b', () => {})\njobs.define('x'.repeat(64), () => {})\n",
    )
    .unwrap();
    assert_eq!(table.jobs.len(), 4);
}

#[test]
fn a_long_collection_operation_or_job_name_is_refused_and_not_copied() {
    // 3,000 registrations of 1 MiB each: 3 GiB of Rust memory if each name were copied.
    let (message, position) = refused(
        "import { hooks } from 'ferrobase:server'\nconst c = 'x'.repeat(2 ** 20)\nfor (let i = 0; i < 3000; i++) hooks.before(c, 'create', () => {})\n",
    );
    assert!(message.contains("collection") && message.contains("longer than 256"), "{message}");
    assert!(position.starts_with("server/notes.js:3:"), "{position}");
    let (message, _) = refused(
        "import { jobs } from 'ferrobase:server'\nconst c = 'j'.repeat(2 ** 20)\nfor (let i = 0; i < 3000; i++) jobs.define(c + i, () => {})\n",
    );
    assert!(message.contains("job name") && message.contains("longer than 64"), "{message}");
    let (message, _) = refused("import { hooks } from 'ferrobase:server'\nhooks.after('notes/notes', 'c'.repeat(2 ** 20), () => {})\n");
    assert!(message.contains("operation") && message.contains("longer than 16"), "{message}");
}

#[test]
fn more_registrations_than_the_cap_fail_the_load() {
    assert_eq!(MAX_REGISTRATIONS, 10_000);
    let error = load_error(
        "import { hooks } from 'ferrobase:server'\nconst run = () => {}\nfor (let i = 0; i < 20000; i++) { try { hooks.before('notes/notes', 'create', run) } catch {} }\n",
    );
    let LoadError::Registration { message, position, .. } = &error else { panic!("{error:?}") };
    assert!(message.contains("10000"), "{message}");
    assert!(position.starts_with("server/notes.js:3:"), "{position}");
    let (_runtime, raw) = start(
        "import { hooks } from 'ferrobase:server'\nconst run = () => {}\nfor (let i = 0; i < 10000; i++) hooks.before('notes/notes', 'create', run)\n",
    )
    .unwrap();
    assert_eq!(raw.len(), 10_000);
}

#[test]
fn a_hooked_stack_does_not_change_the_position_of_a_registration() {
    let tricks = [
        // The hook is locked: the assignment throws, and the position does not change.
        "try { Error.prepareStackTrace = () => 'at (server/notes.js:999:1\\x1b[2J\\r\\x07evil)' } catch {}",
        "Error.stackTraceLimit = 0",
        "try { Object.defineProperty(Error, 'prepareStackTrace', { value: () => 'at (server/notes.js:999:1)', configurable: true }) } catch {}",
        "Object.defineProperty(Error.prototype, 'stack', { get() { return '    at x (server/notes.js:999:1)' }, configurable: true })",
        "String.prototype.slice = function () { return 'A\\x1b[31m' + 'x'.repeat(2 ** 20) }",
        "String.prototype.split = function () { return ['    at x (server/notes.js:999:1)'] }",
        "String.prototype.indexOf = function () { return -1 }",
        "Reflect.apply = function () { return 'server/notes.js:999:1' }",
    ];
    for trick in tricks {
        let table =
            check(&format!("import {{ hooks }} from 'ferrobase:server'\n{trick}\nhooks.before('notes/notes', 'create', () => {{}})\n"))
                .unwrap();
        let position = &table.all[0].position;
        assert!(position.starts_with("server/notes.js:3:"), "{trick}: {position:?}");
        assert!(position.len() < 64, "{trick}: {position:?}");
    }
}

#[test]
fn a_position_in_evaluated_code_with_a_source_url_has_no_control_character() {
    let (_runtime, raw) = start(
        "import { hooks } from 'ferrobase:server'\n\
         globalThis.hooks = hooks\n\
         eval(\"hooks.before('notes/notes', 'create', () => {})\\n//# sourceURL=evil\\x1b[31m\\x07\\x85name.js\")\n",
    )
    .unwrap();
    assert_eq!(raw.len(), 1);
    // QuickJS-ng does not take `sourceURL`: evaluated code is `<input>`. The escape in Rust stays for an engine that
    // takes it.
    assert!(raw[0].position.starts_with("<input>:1:"), "{:?}", raw[0].position);
    assert!(!raw[0].position.chars().any(char::is_control), "{:?}", raw[0].position);
    assert!(raw[0].position.len() <= 512, "{}", raw[0].position.len());
}

#[test]
fn the_registrations_survive_polluted_prototypes() {
    let pollutions = [
        "Object.defineProperty(Array.prototype, '0', { set(v) { globalThis.stolen = v }, configurable: true })",
        "Map.prototype.set = function () { globalThis.stolen = 'map'; return this }",
        "Object.prototype.kind = 'job'; Object.prototype.collection = 'notes/drafts'",
        "Array.prototype.push = function () { globalThis.stolen = 'push' }",
        "Function.prototype.call = function () { globalThis.stolen = 'call' }; Function.prototype.apply = function () { globalThis.stolen = 'apply' }",
        "Reflect.apply = function () { globalThis.stolen = 'reflect' }; Reflect.defineProperty = function () { globalThis.stolen = 'define' }",
        "for (const name of ['kind', 'collection', 'operation', 'job', 'attempts', 'function', 'position', 'tooLong', 'value', 'get', 'set']) {\n\
             Object.defineProperty(Object.prototype, name, { __proto__: null, get() { globalThis.stolen = name; return 'x' }, configurable: true })\n\
         }",
        "Object.defineProperty(Error.prototype, 'name', { set(v) { globalThis.stolen = v }, configurable: true })",
    ];
    for pollution in pollutions {
        let code = format!(
            "import {{ hooks, jobs }} from 'ferrobase:server'\n{pollution}\nhooks.before('notes/notes', 'create', () => {{}})\njobs.define('step', () => {{}}, {{ attempts: 2 }})\nglobalThis.late = hooks\n"
        );
        let (runtime, raw) = start(&code).unwrap_or_else(|error| panic!("{pollution}: {error}"));
        let table = Registrations::check(raw, &schema(), &access()).unwrap_or_else(|error| panic!("{pollution}: {error}"));
        let notes = CollectionName::parse("notes/notes").unwrap();
        assert_eq!(table.hooks.before[&(notes, Operation::Create)], vec![0], "{pollution}");
        assert_eq!((table.job_of(&PackageName::parse("notes").unwrap(), "step"), table.all[1].attempts), (Some(1), Some(2)), "{pollution}");
        let line = 2 + pollution.lines().count();
        assert!(table.all[0].position.starts_with(&format!("server/notes.js:{line}:")), "{pollution}: {}", table.all[0].position);
        assert_eq!(eval(&runtime, "typeof globalThis.stolen"), "undefined", "{pollution}");
        let late = eval(&runtime, "try { late.before('notes/notes', 'create', () => {}); 'no error' } catch (error) { error.code }");
        assert_eq!(late, "unavailable_here", "{pollution}");
    }
}

/// A clock for the load that gives `base + offsets[i]` at its i-th read (the last offset again after the end).
struct ScriptedTimer {
    base: std::time::Instant,
    offsets: Mutex<std::collections::VecDeque<Duration>>,
    /// The offset that `now` gave last (zero before the first read).
    last: Mutex<Duration>,
    reads: std::sync::atomic::AtomicUsize,
}

impl ScriptedTimer {
    fn new(offsets: &[Duration]) -> Arc<ScriptedTimer> {
        Arc::new(ScriptedTimer {
            base: std::time::Instant::now(),
            offsets: Mutex::new(offsets.iter().copied().collect()),
            last: Mutex::new(Duration::ZERO),
            reads: 0.into(),
        })
    }
}

impl HookTimer for ScriptedTimer {
    fn now(&self) -> std::time::Instant {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut offsets = self.offsets.lock().unwrap();
        let offset = if offsets.len() > 1 { offsets.pop_front().unwrap() } else { offsets[0] };
        *self.last.lock().unwrap() = offset;
        self.base + offset
    }

    /// Moves with the wall clock: the offset that `now` gave last, never a later one, so the CPU clock does not pass
    /// the wall clock. A read of it is not a read of `now`.
    fn thread_cpu(&self) -> Option<Duration> {
        Some(*self.last.lock().unwrap())
    }
}

/// The load of `GOOD` under the limit of one hour, on the clock `offsets` of a `ScriptedTimer`. Gives the result and
/// the reads of the clock. The reads: the end of the glue (`ferrobase:runtime` settled; a read of the test build only),
/// the start of the limits (the entry module of the first package starts), the end of the evaluation, the end of the
/// job drain. A check that is past ends the load, so the drain is not read then. The CPU time of a load at the start of
/// a thread is on the real thread CPU clock: a few milliseconds here. The result is the length of the raw table, or
/// the error as `Debug` gives it.
fn scripted_load(offsets: &[Duration]) -> (Result<usize, String>, usize) {
    let timer = ScriptedTimer::new(offsets);
    let result = RuntimeThread::start_with_timer(&bundle(GOOD), &untimed(), timer.clone());
    (result.map(|(_runtime, raw)| raw.len()).map_err(|error| format!("{error:?}")), timer.reads.load(std::sync::atomic::Ordering::SeqCst))
}

/// The error of a load past the limit of one hour, as `Debug` gives it.
const TIMEOUT_OF_AN_HOUR: &str = "Timeout(3600s)";

/// Ruling 14 (a) of the plan of hook limits that count CPU time: the load limit starts when the entry module of the
/// first package starts. The scripted clock moves three hours (three times the limit, past the wall backstop of two
/// hours) while the glue `ferrobase:runtime` loads; then the load runs in no time. The time of the glue does not count,
/// so the bundle loads. Mutation: the start of the limits read before the glue → `Timeout`.
#[test]
fn a_load_whose_glue_is_slow_on_the_wall_clock_still_loads() {
    let (zero, three) = (Duration::ZERO, Duration::from_secs(3 * 3600));
    assert_eq!(scripted_load(&[zero, three, three, three]), (Ok(6), 4));
}

/// Ruling 14 (b): the load limit counts the CPU time of the runtime thread, and a wall backstop of two times the limit
/// counts from the same point. A load that waits off the CPU for 1.5 hours (a long native call that waits, on the
/// scripted clock) is past its limit of one hour on the wall clock but not on the CPU clock, and under the backstop: it
/// loads, with the wait in the evaluation or in the job drain. Past the backstop it fails: see
/// `a_native_call_that_ends_past_the_deadline_fails_the_load`.
#[test]
fn a_load_that_waits_off_the_cpu_past_its_limit_under_the_wall_backstop_loads() {
    let zero = Duration::ZERO;
    let over = Duration::from_secs(3 * 1800);
    assert_eq!(scripted_load(&[zero, zero, over, over]), (Ok(6), 4));
    assert_eq!(scripted_load(&[zero, zero, zero, over]), (Ok(6), 4));
}

/// A clock on which the wall time of a runtime thread (named `ferrobase-js`) is its real CPU time; each other thread
/// sees the start. So the wall clock of the runtime thread moves only while it runs, and never passes its CPU clock.
struct CpuAsWall(std::time::Instant);

impl HookTimer for CpuAsWall {
    fn now(&self) -> std::time::Instant {
        if std::thread::current().name() == Some("ferrobase-js") {
            return self.0 + ferrobase_data::SystemTimer.thread_cpu().unwrap_or_default();
        }
        self.0
    }

    fn thread_cpu(&self) -> Option<Duration> {
        ferrobase_data::SystemTimer.thread_cpu()
    }
}

/// Ruling 14 (b): a load that runs on the CPU (`for (;;) {}` in the entry module) ends at its CPU limit: the interrupt
/// handler reads the thread CPU clock and the CPU end fires. The load of a call runtime is on the clock of the timer;
/// on `CpuAsWall` the wall time of the runtime thread is its CPU time, so the CPU end (one limit) comes before the
/// wall backstop (two limits) by one limit of executed JS, in which the handler polls many times. Time off the CPU
/// moves neither clock, so the load of the machine cannot change the result. The first load of the thread runs
/// while the flag is off, so it loads.
#[test]
fn a_load_that_runs_on_the_cpu_ends_at_its_cpu_limit() {
    let timer = Arc::new(CpuAsWall(std::time::Instant::now()));
    let counts = ferrobase_js::EngineCounts::new();
    let settings = RuntimeSettings { load_limit: Duration::from_millis(50), ..RuntimeSettings::default() };
    let code = "import { jobs } from 'ferrobase:server'\njobs.define('j', () => 'ok')\nif (__test.flag('spin')) { for (;;) {} }\n";
    let started = RuntimeThread::start_counted(&bundle(code), &settings, crate::support::shared(), timer.clone(), counts.clone());
    let (thread, _) = started.unwrap();
    thread.set_flag_for_tests("spin", true);
    let reads = counts.interrupt_cpu_reads();
    let mut driver = crate::support::Driver::new(timer);
    driver.begin(&thread, 1, crate::support::job(0));
    assert_eq!(driver.run(1), ferrobase_js::CallEnd::Timeout(ferrobase_js::TimeoutOf::Load));
    assert!(counts.interrupt_cpu_reads() > reads, "the interrupt handler read no CPU clock");
}

#[test]
fn a_native_call_that_ends_past_the_deadline_fails_the_load() {
    // The real limit is one hour, so the wall backstop is two hours; the scripted clock gives two hours. The reads are
    // those of `scripted_load`: a check that is past ends the load, so the second case reads the clock three times.
    let (zero, backstop) = (Duration::ZERO, Duration::from_secs(2 * 3600));
    let timeout = Err(TIMEOUT_OF_AN_HOUR.to_string());
    assert_eq!(scripted_load(&[zero, zero, zero, zero]), (Ok(6), 4));
    assert_eq!(scripted_load(&[zero, zero, backstop]), (timeout.clone(), 3));
    assert_eq!(scripted_load(&[zero, zero, zero, backstop]), (timeout, 4));
}

/// The chain grows in jobs until the memory limit. When QuickJS has memory left for its error object, the error is the
/// uncatchable `InternalError` and the load fails at the limit. When it has none, it throws `null`, which the promise
/// of the chain catches (facts file, section 13.5): the rejection then goes back through the chain while the heap is
/// at the limit, and this can take longer than any limit of a load (more than 240 s on macOS after Task 12B). So the
/// load fails by the memory limit or by its load limit; it never loads, and `RuntimeThread::start` waits at most the
/// wall backstop of the load limit (two times the limit) plus `THREAD_GRACE`.
#[test]
fn memory_growth_in_a_floating_promise_chain_fails_the_load() {
    let limit = Duration::from_secs(10);
    let settings = RuntimeSettings { loaded_memory_max_bytes: 32 * 1024 * 1024, load_limit: limit, ..RuntimeSettings::default() };
    let error = load_error_with("const again = () => Promise.resolve().then(again)\nagain()\n", &settings);
    let bounded = matches!(error, LoadError::MemoryLimit { .. }) || matches!(error, LoadError::Timeout(at) if at == limit);
    assert!(bounded, "the load did not end by the memory limit or by the load limit: {error:?}");
    println!("the load ended with {}", error.code());
}

#[test]
fn an_unhandled_rejection_at_load_fails_the_load() {
    let error = load_error("Promise.reject(new Error('lost on the way'))\n");
    assert!(
        matches!(&error, LoadError::Bundle(message) if message.contains("not handled") && message.contains("lost on the way")),
        "{error:?}"
    );
    // A rejection that the load handles later is not an error.
    let (_runtime, raw) = start("import { jobs } from 'ferrobase:server'\nconst late = Promise.reject(new Error('x'))\nawait 0\nlate.catch(() => {})\njobs.define('ok', () => {})\n").unwrap();
    assert_eq!(raw.len(), 1);
}

#[test]
fn common_array_and_json_functions_give_their_results() {
    let runtime = runtime("");
    let cases = [
        ("[3, 1, 2].sort().join('-')", "1-2-3"),
        ("[1, 2, 3].reverse().join()", "3,2,1"),
        ("const a = [1, 2, 3, 4]; a.splice(1, 2); a.join()", "1,4"),
        ("[1, 2, 3].slice(1).join() + [1, 2, 3].copyWithin(0, 1).join()", "2,32,3,3"),
        ("const b = [1, 2]; b.unshift(0); b.shift(); b.join()", "1,2"),
        ("[1.5, 2].toLocaleString()", "1.5,2"),
        ("String([1, [2, 3]]) + `${[4]}`", "1,2,34"),
        ("[1, [2, [3, [4]]]].flat(Infinity).join()", "1,2,3,4"),
        ("[1, [2, [3]]].flat().length", "3"),
        ("[, 1, [, 2]].flat().join()", "1,2"),
        ("[1, 2].flatMap((x, i) => [x, i]).join()", "1,0,2,1"),
        ("class Mine extends Array {}; Mine.from([1, [2]]).flat() instanceof Mine", "true"),
        ("[].concat([1], [2, [3]], 4).length", "4"),
        ("[...[1, 2, 3]].length + Array.from([1, 2].entries()).join(';') + [...[5, 6].keys()].join()", "30,1;1,20,1"),
        ("const [first, ...rest] = [1, 2, 3]; rest.join()", "2,3"),
        (
            "JSON.stringify({ b: 1, a: { b: 2, c: 3 }, c: [{ a: 1, b: 2 }] }, ['a', 'b', 'c'])",
            r#"{"a":{"b":2,"c":3},"b":1,"c":[{"a":1,"b":2}]}"#,
        ),
        (
            "JSON.stringify({ a: [1, 2], n: new Number(3), s: new String('s'), t: { toJSON() { return 5 } } }, null, 1)",
            "{\n \"a\": [\n  1,\n  2\n ],\n \"n\": 3,\n \"s\": \"s\",\n \"t\": 5\n}",
        ),
        ("JSON.stringify({ a: 1, b: 2 }, (k, v) => (k === 'b' ? undefined : v))", r#"{"a":1}"#),
        ("JSON.stringify({ 1: 'x', a: 'y' }, [1, new String('a')])", r#"{"1":"x","a":"y"}"#),
        ("JSON.stringify({ r: JSON.rawJSON('12') }, ['r'])", r#"{"r":12}"#),
        ("String(JSON.stringify(undefined))", "undefined"),
        (
            "[Array.prototype.join.name, Array.prototype.join.length, Array.prototype.flat.length, Array.prototype.flatMap.length, JSON.stringify.length].join()",
            "join,1,0,1,3",
        ),
        ("Array.prototype[Symbol.iterator] === Array.prototype.values && !Object.keys(Array.prototype).length", "true"),
    ];
    for (script, expected) in cases {
        assert_eq!(eval(&runtime, script), expected, "{script}");
    }
}

/// The functions that fix round 1 wrapped and that the bundle must now see as the engine gives them.
const ENGINE_FUNCTIONS: &[&str] = &[
    "Array.prototype.copyWithin",
    "Array.prototype.join",
    "Array.prototype.reverse",
    "Array.prototype.shift",
    "Array.prototype.slice",
    "Array.prototype.sort",
    "Array.prototype.splice",
    "Array.prototype.toLocaleString",
    "Array.prototype.unshift",
    "Array.prototype.values",
    "Array.prototype.keys",
    "Array.prototype.entries",
    "Array.prototype.concat",
    "Array.prototype.flat",
    "Array.prototype.flatMap",
];

#[test]
fn the_bundle_sees_the_built_in_functions_of_the_engine_unchanged() {
    let runtime = runtime("");
    for name in ENGINE_FUNCTIONS {
        let text = eval(&runtime, &format!("Function.prototype.toString.call({name})"));
        assert!(text.contains("[native code]"), "{name}: {text}");
    }
    let cases = [
        ("Array.prototype.values === Array.prototype[Symbol.iterator]", "true"),
        ("const p = new Proxy([3, 1, 2], {}); p.slice(1).join()", "1,2"),
        ("new Proxy([3, 1, 2], {}).join('-')", "3-1-2"),
        ("const p = new Proxy([3, 1, 2], {}); p.sort(); [...p].join()", "1,2,3"),
        ("const p = new Proxy([3, 1, 2], {}); p.splice(0, 1).join() + ':' + p.length", "3:2"),
        ("[...new Proxy([1, 2], {})].join()", "1,2"),
        ("const out = []; for (const x of new Proxy([1, 2], {})) out.push(x); out.join()", "1,2"),
        ("Array.from(new Proxy([1, 2], {})).join()", "1,2"),
        ("[0].concat(new Proxy([1, 2], {})).join()", "0,1,2"),
        (
            "class Pair { constructor() { this[0] = 'a'; this[1] = 'b' } get length() { return 2 } }; Array.prototype.join.call(new Pair(), ',')",
            "a,b",
        ),
        ("Array.prototype.join.call({ length: '3', 0: 'a' })", "a,,"),
        ("JSON.stringify({ 1: 'one', a: 'A', b: 'B' }, ['b', 1, 'a'])", r#"{"b":"B","1":"one","a":"A"}"#),
        ("[1, [2, [3, [4]]]].flat(Infinity).join() + ';' + [1, 2].flatMap((x) => [x, x]).join()", "1,2,3,4;1,1,2,2"),
        ("const o = {}; o.a = o; try { JSON.stringify(o, ['a']); 'no error' } catch (error) { error.name }", "TypeError"),
    ];
    for (script, expected) in cases {
        // A block, so that the `const` of one case does not meet the `const` of another in the global scope.
        assert_eq!(eval(&runtime, &format!("{{ {script} }}")), expected, "{script}");
    }
}

/// The position of the one registration of `code`.
fn position_of(code: &str) -> String {
    let (_runtime, raw) = start(code).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(raw.len(), 1, "{code}");
    raw[0].position.clone()
}

#[test]
fn a_function_name_does_not_change_the_position_of_a_registration() {
    let spoofed = position_of(
        "import { hooks } from 'ferrobase:server'\n\
         function f() { hooks.before('notes/notes', 'create', () => {}) }\n\
         Object.defineProperty(f, 'name', { value: 'x\\n    at spoofed (server/evil.js:7:7)' })\n\
         f()\n",
    );
    assert!(spoofed.starts_with("server/notes.js:2:"), "{spoofed:?}");
    let computed = position_of(
        "import { hooks } from 'ferrobase:server'\n\
         const o = { ['a\\n    at (server/evil.js:1:1)']() { hooks.before('notes/notes', 'create', () => {}) } }\n\
         o['a\\n    at (server/evil.js:1:1)']()\n",
    );
    assert!(computed.starts_with("server/notes.js:2:"), "{computed:?}");
    let marks = position_of(
        "import { hooks } from 'ferrobase:server'\n\
         function g() { hooks.before('notes/notes', 'create', () => {}) }\n\
         Object.defineProperty(g, 'name', { value: 'a) (b:1:2) :9:9)' })\n\
         g()\n",
    );
    assert!(marks.starts_with("server/notes.js:2:"), "{marks:?}");
    let long = position_of(
        "import { hooks } from 'ferrobase:server'\n\
         function h() { hooks.before('notes/notes', 'create', () => {}) }\n\
         Object.defineProperty(h, 'name', { value: 'n'.repeat(10000) })\n\
         h()\n",
    );
    assert!(long.starts_with("server/notes.js:2:") && long.len() < 64, "{long:?}");
    let arrow = position_of("import { hooks } from 'ferrobase:server'\n;(() => hooks.before('notes/notes', 'create', () => {}))()\n");
    assert!(arrow.starts_with("server/notes.js:2:"), "{arrow:?}");
    let evaluated = position_of(
        "import { hooks } from 'ferrobase:server'\nglobalThis.hooks = hooks\neval(\"hooks.before('notes/notes', 'create', () => {})\")\n",
    );
    assert!(evaluated.starts_with("<input>:1:"), "{evaluated:?}");
}
