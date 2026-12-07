//! One runtime: the load of a server bundle, the module `ferrobase:server`, the globals of part 3a and the
//! registration table (docs/specs/2026-12-06-js-runtime-3-design.md, sections 6.1, 6.7, 7.2, 7.4, 12.2 and 15).
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ferrobase_data::{CollectionName, Operation, PackageName, Schema};
use ferrobase_js::{Bundle, LoadError, RawRegistration, Registrations, RuntimeSettings, RuntimeThread};
use tracing_subscriber::layer::SubscriberExt;

/// The compiled schema of the package `notes` (`ferrobase_sync::test_support::notes_harness::SCHEMA`, copied:
/// `ferrobase-js` does not depend on `ferrobase-sync`).
const SCHEMA: &str = r#"{
    "formatVersion": 4,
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

fn bundle(code: &str) -> Bundle {
    Bundle { code: code.to_string(), map: None, build_id: "test-build".to_string() }
}

fn start_with(code: &str, settings: &RuntimeSettings) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
    RuntimeThread::start(&bundle(code), settings)
}

fn start(code: &str) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
    start_with(code, &RuntimeSettings::default())
}

fn load_error_with(code: &str, settings: &RuntimeSettings) -> LoadError {
    match start_with(code, settings) {
        Ok((_, raw)) => panic!("the load must fail; it gave {raw:?}"),
        Err(error) => error,
    }
}

fn load_error(code: &str) -> LoadError {
    load_error_with(code, &RuntimeSettings::default())
}

/// The result of `Registrations::check` for a bundle that loads.
fn check(code: &str) -> Result<Registrations, LoadError> {
    let (_runtime, raw) = start(code).unwrap();
    Registrations::check(raw, &schema())
}

/// The registration error of a bundle that loads: its message and its position.
fn refused(code: &str) -> (String, String) {
    match check(code) {
        Ok(table) => panic!("the table must be refused; it is {table:?}"),
        Err(LoadError::Registration { message, position }) => (message, position),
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
    let table = Registrations::check(raw, &schema()).unwrap();
    assert_eq!(table.all.len(), 6);
    let notes = CollectionName::parse("notes/notes").unwrap();
    assert_eq!(table.hooks.before[&(notes.clone(), Operation::Create)], vec![1, 2]);
    assert_eq!(table.hooks.guard[&(notes.clone(), Operation::Create)], vec![0]);
    assert_eq!(table.hooks.before_commit, vec![(3, notes.clone())]);
    assert_eq!(table.hooks.after[&(notes, Operation::Update)], vec![4]);
    assert_eq!(table.jobs["send-notice"], 5);
    assert_eq!(table.all[5].attempts, Some(3));
    assert!(table.all[1].position.starts_with("server/index.js:4:"), "{}", table.all[1].position);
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
    assert!(message.contains("server/index.js:3:"), "{message}");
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
    assert!(message.contains("server/index.js:2:"), "{message}");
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
    let error = load_error_with("const again = () => Promise.resolve().then(again)\nagain()\n", &settings);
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
    let settings = RuntimeSettings { memory_bytes: 32 * 1024 * 1024, ..RuntimeSettings::default() };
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

/// Runs `name` of this test binary in a child process with `FERROBASE_CHILD` set, and returns its output.
/// A child that aborts fails the parent's assertion; it does not take the test binary down.
fn in_child(name: &str) -> std::process::Output {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads", "1"])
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
    assert!(position.starts_with("server/index.js:3:"), "{position}");
    let error = check("import { hooks } from 'ferrobase:server'\nhooks.beforeCommit('mail/messages', () => {})\n").unwrap_err();
    assert!(error.to_string().contains("mail/messages") && error.to_string().contains("server/index.js:2:"), "{error}");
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
    assert!(position.starts_with("server/index.js:2:"), "{position}");
    let (message, _) = refused("import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', undefined, () => {})\n");
    assert!(message.contains("operation"), "{message}");
}

#[test]
fn a_hook_that_is_not_a_function() {
    let (message, position) = refused("import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', 'create', { run: true })\n");
    assert!(message.contains("not a function") && message.contains("notes/notes"), "{message}");
    assert!(position.starts_with("server/index.js:2:"), "{position}");
    let (message, _) = refused("import { jobs } from 'ferrobase:server'\njobs.define('step', 'run')\n");
    assert!(message.contains("not a function") && message.contains("step"), "{message}");
}

#[test]
fn a_job_name_twice() {
    let (message, position) =
        refused("import { jobs } from 'ferrobase:server'\njobs.define('send-notice', () => {})\njobs.define('send-notice', () => {})\n");
    assert!(message.contains("send-notice") && message.contains("twice"), "{message}");
    assert!(position.starts_with("server/index.js:3:"), "{position}");
}

#[test]
fn an_empty_job_name_and_a_job_name_that_is_not_a_text() {
    let (message, _) = refused("import { jobs } from 'ferrobase:server'\njobs.define('', () => {})\n");
    assert!(message.contains("empty"), "{message}");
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
    let (_runtime, raw) = start(
        "import { db, can, authorize, jobs } from 'ferrobase:server'\n\
         const codes = []\n\
         const attempt = (run) => { try { run(); codes.push('no error') } catch (error) { codes.push(error.code) } }\n\
         attempt(() => db.get('notes/notes', 'x'))\n\
         attempt(() => db.find('notes/notes'))\n\
         attempt(() => can({ id: 'u', role: 'member' }, 'read', 'notes/notes', {}))\n\
         attempt(() => authorize({ id: 'u', role: 'member' }, 'read', 'notes/notes', {}))\n\
         attempt(() => jobs.enqueue('step', {}))\n\
         jobs.define(codes.join(','), () => {})\n",
    )
    .unwrap();
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0].job.as_deref(), Some("unavailable_here,unavailable_here,unavailable_here,unavailable_here,unavailable_here"));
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
    assert_eq!((empty.code.as_str(), empty.map.as_deref()), ("", None));
    let (_runtime, raw) = RuntimeThread::start(&empty, &RuntimeSettings::default()).unwrap();
    let table = Registrations::check(raw, &schema()).unwrap();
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
    assert_eq!(declared.len(), 8, "{declared:?}");
    let runtime = runtime("");
    let exported = eval(&runtime, "import('ferrobase:server').then((module) => Object.keys(module).sort().join(','))");
    assert_eq!(exported, declared.join(","));
}

/// The names of `globalThis` after the load, sorted. A binding upgrade that adds a global fails here.
const GLOBALS: &[&str] = &[
    "AggregateError",
    "Array",
    "ArrayBuffer",
    "AsyncDisposableStack",
    "Atomics",
    "BigInt",
    "BigInt64Array",
    "BigUint64Array",
    "Boolean",
    "DOMException",
    "DataView",
    "Date",
    "DisposableStack",
    "Error",
    "EvalError",
    "FinalizationRegistry",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "Function",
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
    "ReferenceError",
    "Reflect",
    "RegExp",
    "Set",
    "SharedArrayBuffer",
    "String",
    "SuppressedError",
    "Symbol",
    "SyntaxError",
    "TextDecoder",
    "TextEncoder",
    "TypeError",
    "URIError",
    "Uint16Array",
    "Uint32Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "WeakMap",
    "WeakRef",
    "WeakSet",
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
    "undefined",
    "unescape",
];

#[test]
fn global_this_holds_only_the_listed_names() {
    let runtime = runtime(GOOD);
    let names = eval(&runtime, "Object.getOwnPropertyNames(globalThis).sort().join(',')");
    assert_eq!(names, GLOBALS.join(","));
    // The bundle sees the same list: nothing of the module's set-up is left for it.
    let (_runtime, raw) =
        start("import { jobs } from 'ferrobase:server'\njobs.define(Object.getOwnPropertyNames(globalThis).sort().join(','), () => {})\n")
            .unwrap();
    assert_eq!(raw[0].job.as_deref(), Some(GLOBALS.join(",").as_str()));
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
    let runtime = runtime("");
    for name in
        ["std", "os", "qjs:std", "qjs:os", "fs", "node:fs", "node:child_process", "./other.js", "/etc/passwd", "https://example.com/x.js"]
    {
        let result = eval(&runtime, &format!("import({name:?}).then(() => 'imported', (error) => 'refused: ' + error.message)"));
        assert!(result.starts_with("refused: "), "{name}: {result}");
    }
    assert_eq!(eval(&runtime, "import('ferrobase:server').then((module) => typeof module.hooks)"), "object");
}

#[test]
fn a_static_import_of_another_module_fails_the_load() {
    let error = load_error("import { readFileSync } from 'fs'\nreadFileSync('/etc/passwd')\n");
    assert_eq!(error.code(), "bundle", "{error:?}");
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

/// One event of the log, with its level, target and fields.
#[derive(Debug, Clone)]
struct Event {
    level: tracing::Level,
    target: String,
    fields: Vec<(String, String)>,
}

impl Event {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(field, _)| field == name).map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Default)]
struct Collect(Arc<Mutex<Vec<Event>>>);

struct Fields<'a>(&'a mut Vec<(String, String)>);

impl tracing::field::Visit for Fields<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push((field.name().to_string(), value.to_string()));
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_string(), format!("{value:?}")));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Collect {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut fields = Vec::new();
        event.record(&mut Fields(&mut fields));
        let metadata = event.metadata();
        self.0.lock().unwrap().push(Event { level: *metadata.level(), target: metadata.target().to_string(), fields });
    }
}

/// The events of the load of `code`; the runtime thread carries the dispatcher of the thread that starts it.
fn events_of_load(code: &str) -> Vec<Event> {
    let collect = Collect::default();
    let subscriber = tracing_subscriber::registry().with(collect.clone());
    let started = tracing::subscriber::with_default(subscriber, || start(code).map(|_| ()));
    started.unwrap();
    collect.0.lock().unwrap().clone()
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
        events.iter().map(|event| (event.level, event.field("context"), event.field("message"), event.field("extra"))).collect();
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
        let message = event.field("message").unwrap();
        assert!(message.len() <= 8 * 1024, "{}", message.len());
        assert!(message.starts_with('é'));
    }
    let total: usize = logged.iter().map(|event| event.field("message").map_or(0, str::len)).sum();
    assert!(total <= 1024 * 1024, "{total}");
    assert!(logged.len() < 4000, "{}", logged.len());
    let spent: Vec<&Event> =
        events.iter().filter(|event| event.fields.iter().any(|(_, value)| value.contains("log_budget_spent"))).collect();
    assert_eq!(spent.len(), 1, "{spent:?}");
    assert_eq!(spent[0].level, tracing::Level::WARN);
}
