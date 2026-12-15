//! Stack traces of server code through the source map (docs/specs/2026-12-06-js-runtime-3-design.md, section 12.3;
//! plan 2, Task 5): a throw three calls deep in the TypeScript fixture `tests/fixtures/stack` is logged with its
//! TypeScript files and lines; a registration error names its TypeScript line; the stored error of a failed job is
//! mapped.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. The pool's limits are held; the jobs have
//! a `TestClock`. A test waits on the answer of its write or on `Jobs::idle()`; `HANG_GUARD` is a failure path only.
#[path = "common/server_code.rs"]
#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod server_code;

use std::path::Path;
use std::process::Command;

use ferrobase_data::{NewJob, Origin};
use ferrobase_js::{JobSettings, PoolSettings};
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use ferrobase_testlog::{Capturing, Event};
use serde_json::json;
use server_code::{built_bundle, copy_dir, fixture_dir, start_built};

/// The line of `server/index.ts` of the fixture whose call of `first` is in the `before` hook.
const HOOK_LINE: usize = 11;

fn settings() -> PoolSettings {
    PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() }
}

/// A tokio runtime whose threads (its workers and its blocking pool) send their events to `events`.
fn runtime_with(events: &Capturing) -> tokio::runtime::Runtime {
    let dispatch = events.dispatch().clone();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // The guard lives as long as the thread: each thread of the runtime keeps this dispatcher.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
        .unwrap()
}

/// The `error` and `warn` events.
fn loud(events: &Capturing) -> Vec<Event> {
    events.all().into_iter().filter(|event| matches!(event.level, tracing::Level::ERROR | tracing::Level::WARN)).collect()
}

/// The `error` and `warn` events that carry a stack.
fn with_stack(events: &Capturing) -> Vec<Event> {
    loud(events).into_iter().filter(|event| event.field("stack").is_some_and(|stack| !stack.is_empty())).collect()
}

/// Asserts that `text` holds each of `parts`, in this order.
fn holds_in_order(text: &str, parts: &[&str]) {
    let mut from = 0;
    for part in parts {
        match text[from..].find(part) {
            Some(at) => from += at + part.len(),
            None => panic!("{part} is not in the rest of the text after byte {from}:\n{text}"),
        }
    }
}

#[test]
fn a_throw_three_calls_deep_is_logged_with_the_typescript_files_and_lines() {
    let events = Capturing::start();
    let runtime = runtime_with(&events);
    runtime.block_on(async {
        let built = start_built("stack", settings(), JobSettings::for_pool(&settings())).await;
        // The fixture proves nothing when the throw has the same line in the bundle as in `lib/b.ts`.
        let bundle = built_bundle(built.app.path()).await;
        let code = &bundle.modules[0].code;
        let throw_line = code.lines().position(|line| line.contains("throw new Error")).unwrap() + 1;
        assert_ne!(throw_line, 4, "the unmapped line of the throw in server/notes.js:\n{}", code);
        let mut client = Client::connect(built.server.port, &test_id("alice")).await;
        let row = json!({ "id": test_id("n1"), "title": "deep" });
        let answer =
            tokio::time::timeout(HANG_GUARD, client.write("w1", json!([{ "op": "insert", "collection": "notes/notes", "row": row }])))
                .await
                .expect("no write result");
        assert_eq!(answer["error"]["code"], "server_error", "{answer}");
    });
    let logged = with_stack(&events);
    assert_eq!(logged.len(), 1, "one error event with the stack of the throw: {:?}", loud(&events));
    let stack = logged[0].field("stack").unwrap();
    assert_eq!(logged[0].level, tracing::Level::ERROR, "{:?}", logged[0]);
    holds_in_order(stack, &["server/lib/b.ts:4:", "server/lib/a.ts:3:", &format!("server/index.ts:{HOOK_LINE}:")]);
    assert!(!stack.contains("index.js"), "{stack}");
}

#[test]
fn a_registration_for_an_unknown_collection_names_its_typescript_line() {
    let app = example_with_stack_server();
    let index = app.path().join("packages/notes/server/index.ts");
    let mut code = std::fs::read_to_string(&index).unwrap();
    let line = code.lines().count() + 1;
    code.push_str("hooks.before('notes/nowhere', 'create', (): void => {})\n");
    std::fs::write(&index, code).unwrap();
    let out = tempfile::tempdir().unwrap();
    let output = ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", out.path().join("out").to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    let result: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| panic!("{error}: {stdout}"));
    let message = result["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("notes/nowhere"), "{result}");
    assert!(message.contains(&format!("server/index.ts:{line}:")), "{result}");
    assert!(!message.contains("index.js"), "{result}");
}

#[test]
fn the_stored_error_of_a_failed_job_is_mapped() {
    let events = Capturing::start();
    let runtime = runtime_with(&events);
    let error = runtime.block_on(async {
        let built = start_built("stack", settings(), JobSettings::for_pool(&settings())).await;
        let origin = Origin { request_id: "stack-test".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
        let job =
            NewJob { package: "notes".to_string(), name: "fails-deep".to_string(), payload: "null".to_string(), key: None, delay_ms: 0 };
        built.server.database.enqueue_job(&origin, job, None).unwrap();
        tokio::time::timeout(HANG_GUARD, built.jobs.idle()).await.expect("the jobs did not become idle");
        built
            .server
            .database
            .read_for_tests(|conn| conn.query_row("SELECT error FROM _jobs WHERE name = 'fails-deep'", [], |row| row.get::<_, String>(0)))
            .unwrap()
    });
    holds_in_order(&error, &["too deep", "server/lib/b.ts:4:", "server/lib/a.ts:3:", "server/index.ts:15:"]);
    assert!(!error.contains("index.js"), "{error}");
    let failed: Vec<Event> = with_stack(&events).into_iter().filter(|event| event.is("job_attempt_failed")).collect();
    assert_eq!(failed.len(), 1, "{:?}", loud(&events));
    holds_in_order(failed[0].field("stack").unwrap(), &["server/lib/b.ts:4:", "server/lib/a.ts:3:"]);
}

/// The stored error of the job `name` of the fixture `stack`, after its one run.
fn stored_error_of(name: &str) -> String {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let jobs = JobSettings { attempts: 1, ..JobSettings::for_pool(&settings()) };
        let built = start_built("stack", settings(), jobs).await;
        let origin = Origin { request_id: "stack-test".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
        let job = NewJob { package: "notes".to_string(), name: name.to_string(), payload: "null".to_string(), key: None, delay_ms: 0 };
        built.server.database.enqueue_job(&origin, job, None).unwrap();
        tokio::time::timeout(HANG_GUARD, built.jobs.idle()).await.expect("the jobs did not become idle");
        let name = name.to_string();
        built
            .server
            .database
            .read_for_tests(move |conn| conn.query_row("SELECT error FROM _jobs WHERE name = ?1", [name], |row| row.get::<_, String>(0)))
            .unwrap()
    })
}

/// The position `server/lib/wide.ts:<line>:<column>` of the call of `made` on the line `line` of the fixture's
/// `lib/wide.ts`, with the column in UTF-16 units from 1, as the source map counts it.
fn position_of_made(line: usize) -> String {
    let text = std::fs::read_to_string(fixture_dir("stack").join("packages/notes/server/lib/wide.ts")).unwrap();
    let source = text.lines().nth(line - 1).unwrap();
    let before = &source[..source.find("made()").unwrap()];
    format!("packages/notes/server/lib/wide.ts:{line}:{}", before.encode_utf16().count() + 1)
}

/// Task 5 follow-up (a ruling): QuickJS counts the column of a frame in bytes of UTF-8, and the map counts UTF-16 units.
/// The column is converted before the lookup, so that non-ASCII text before the throw on its line does not move the
/// frame to a later token of the line. The twin with ASCII text proves the position that the assertion expects.
/// Mutation: use the QuickJS column in the lookup with no conversion → the wide frame maps to a later token.
#[test]
fn a_column_after_non_ascii_text_on_its_line_maps_to_its_typescript_column() {
    let narrow = stored_error_of("fails-narrow");
    assert!(narrow.contains(&format!("at narrow ({})", position_of_made(7))), "{narrow}");
    let wide = stored_error_of("fails-wide");
    assert!(wide.contains(&format!("at wide ({})", position_of_made(6))), "{wide}");
}

#[test]
fn the_bundle_keeps_the_non_ascii_text_on_the_line_of_the_throw() {
    // The test above proves nothing when the bundle has the text as ASCII escapes, or on another line.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let code = runtime.block_on(async {
        let app = server_code::fixture_copy("stack");
        built_bundle(app.path()).await.modules.remove(0).code
    });
    let line = code.lines().find(|line| line.contains("made()") && line.contains('😀')).unwrap_or_else(|| panic!("{code}"));
    assert!(line.find('😀') < line.find("made()"), "{line}");
}

/// The binary with an empty environment and an empty `PATH`: the build needs no program on the machine.
fn ferrobase(args: &[&str]) -> Command {
    static EMPTY: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.args(args).env_clear().env("PATH", EMPTY.get_or_init(|| tempfile::tempdir().unwrap()).path());
    command
}

/// A copy of the example app (with a link to its `node_modules`, without its build output and `vite.config.ts`) whose
/// server code is the server code of the fixture `stack`. The example's schema has `notes/notes` too.
fn example_with_stack_server() -> tempfile::TempDir {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example");
    let app = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(&example).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" || name == "vite.config.ts" {
            continue;
        }
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &app.path().join(&name));
        } else {
            std::fs::copy(entry.path(), app.path().join(&name)).unwrap();
        }
    }
    std::os::unix::fs::symlink(example.join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    let server = fixture_dir("stack").join("packages/notes/server");
    std::fs::copy(server.join("index.ts"), app.path().join("packages/notes/server/index.ts")).unwrap();
    copy_dir(&server.join("lib"), &app.path().join("packages/notes/server/lib"));
    app
}
