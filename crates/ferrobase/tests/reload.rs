//! The reload of `serve` on `SIGHUP` (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.6; plan 2, Task 7):
//! a new build (or the prebuilt directory again), its schema version, the swap of the pool, and the web files.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. A test sends a real `SIGHUP` to the child
//! process and waits on a log event of its stderr (`--log-format json`) or on a frame. `HANG_GUARD` is a failure path
//! only.
#![cfg(unix)]
use crate::common;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::Receiver;

use common::{PUBLIC_URL, Server, connect_as, example_copy, ferrobase};
use ferrobase_sync::test_support::{HANG_GUARD, test_id};
use serde_json::{Value, json};

/// A server of `app` on `data` with `more` arguments, JSON logs on stderr and held limits, and the receiver of each
/// line of its stderr, as JSON.
pub(crate) fn serve(app: &Path, data: &Path, more: &[&str]) -> (Server, Receiver<Value>, String) {
    let mut command = ferrobase(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
        "--test-held-limits",
        "--log-format",
        "json",
    ]);
    command.args(more).env("RUST_LOG", "ferrobase=info");
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let (sent, lines) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        for line in stderr.lines() {
            let Ok(line) = line else { break };
            // A line that is not JSON is the error of a start: it stays text.
            let value = serde_json::from_str::<Value>(&line).unwrap_or(Value::String(line));
            if sent.send(value).is_err() {
                break;
            }
        }
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    // With no ready line the server has ended: its log says why.
    let ready: Value =
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?} {:?}", lines.iter().collect::<Vec<_>>()));
    assert_eq!(ready["event"], "ready");
    let build_id = ready["buildId"].as_str().unwrap().to_string();
    (Server { child, url: ready["url"].as_str().unwrap().to_string() }, lines, build_id)
}

/// The next event of `lines` whose field `event` is one of `names`. `HANG_GUARD` is a failure path only.
pub(crate) fn next_event(lines: &Receiver<Value>, names: &[&str]) -> Value {
    loop {
        match lines.recv_timeout(HANG_GUARD) {
            Ok(line) if names.iter().any(|name| line["fields"]["event"] == *name) => return line,
            Ok(_) => {}
            Err(error) => panic!("no event {names:?} on stderr in {HANG_GUARD:?}: {error}"),
        }
    }
}

pub(crate) fn sighup(server: &Server) {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(server.child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGHUP).unwrap();
}

/// Server code whose `before` hook on `notes/notes` create rejects each note with the reason `reason`.
fn rejecting(reason: &str) -> String {
    format!(
        "import {{ hooks, reject }} from 'ferrobase:server'\n\nhooks.before('notes/notes', 'create', () => {{\n    throw reject('{reason}', 'the hook of the reload test')\n}})\n"
    )
}

pub(crate) fn set_server_code(app: &Path, code: &str) {
    std::fs::write(app.join("packages/notes/server/index.ts"), code).unwrap();
}

/// A write of a note with `title` by alice (a user of the server on `data`); the write result.
async fn write_note(server: &Server, data: &Path, id: &str, title: &str) -> Value {
    let (mut alice, _) = connect_as(server.port(), data, "alice", None).await;
    let ops = json!([{ "op": "insert", "collection": "notes/notes", "row": { "id": test_id(id), "title": title, "private": false, "owner": test_id("alice") } }]);
    tokio::time::timeout(HANG_GUARD, alice.write(id, ops)).await.expect("no write result")
}

/// The reason of a write that a hook rejected; `None` for another result.
fn rejected_reason(result: &Value) -> Option<&str> {
    result["error"]["reason"].as_str()
}

/// The script sources of the index page.
fn entry_scripts(server: &Server) -> Vec<String> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    write!(stream, "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    let (_, body) = text.split_once("\r\n\r\n").unwrap();
    body.split("src=\"").skip(1).filter_map(|rest| rest.split('"').next()).map(str::to_string).collect()
}

#[tokio::test]
async fn sighup_builds_again_and_serves_the_new_web_files_and_the_new_server_code() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, first_id) = serve(app.path(), data.path(), &[]);
    let old_scripts = entry_scripts(&server);
    assert_eq!(rejected_reason(&write_note(&server, data.path(), "n1", " ").await), Some("title_required"));
    set_server_code(app.path(), &rejecting("reloaded_hook"));
    let page = app.path().join("app/index.tsx");
    let text = std::fs::read_to_string(&page).unwrap();
    std::fs::write(&page, format!("{text}\n// a change of the reload test\nexport const reloadMark = 'reload'\n")).unwrap();
    sighup(&server);
    let event = next_event(&lines, &["reloaded", "reload_failed", "schema_changed"]);
    assert_eq!(event["fields"]["event"], "reloaded", "{event}");
    let new_id = event["fields"]["build_id"].as_str().unwrap();
    assert_ne!(new_id, first_id, "{event}");
    assert_eq!(rejected_reason(&write_note(&server, data.path(), "n2", "a note").await), Some("reloaded_hook"));
    assert_ne!(entry_scripts(&server), old_scripts, "the index page names the entry of the old build");
}

#[tokio::test]
async fn sighup_with_prebuilt_reads_the_directory_again() {
    let app = example_copy();
    let out = ferrobase_testlog::private_tempdir();
    let data = ferrobase_testlog::private_tempdir();
    let build = |app: &Path| {
        let output = ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.path().to_str().unwrap()]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    build(app.path());
    let (server, lines, first_id) = serve(app.path(), data.path(), &["--prebuilt", out.path().to_str().unwrap()]);
    set_server_code(app.path(), &rejecting("prebuilt_again"));
    build(app.path());
    sighup(&server);
    let event = next_event(&lines, &["reloaded", "reload_failed", "schema_changed"]);
    assert_eq!(event["fields"]["event"], "reloaded", "{event}");
    assert_ne!(event["fields"]["build_id"].as_str().unwrap(), first_id, "{event}");
    assert_eq!(rejected_reason(&write_note(&server, data.path(), "n1", "a note").await), Some("prebuilt_again"));
}

#[tokio::test]
async fn a_build_that_fails_keeps_the_old_build() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    set_server_code(app.path(), "import { hooks } from 'ferrobase:server'\n\nhooks.before('notes/notes', 'create', ( => {})\n");
    sighup(&server);
    let event = next_event(&lines, &["reloaded", "reload_failed", "schema_changed"]);
    assert_eq!(event["fields"]["event"], "reload_failed", "{event}");
    assert_eq!(event["level"], "ERROR", "{event}");
    assert_eq!(event["fields"]["code"], "build", "{event}");
    assert_eq!(rejected_reason(&write_note(&server, data.path(), "n1", " ").await), Some("title_required"), "the old hook does not run");
}

/// The last events of a reload: it reloaded, it ran the change as an operation (Task 13 of plan 4c), or it was refused.
const RELOAD_ENDS: [&str; 6] = ["reloaded", "reload_failed", "schema_changed", "base_set_changed", "reload_operation", "base_set_refused"];

/// Task 13 of plan 4c: a changed schema of the app source runs as a `base_set` operation of actor `sighup` (it was
/// refused with `schema_changed` before), and the code of the new build serves.
#[tokio::test]
async fn a_changed_schema_runs_as_an_operation() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    let schema = app.path().join("packages/notes/schema.ts");
    let text = std::fs::read_to_string(&schema).unwrap();
    let changed = text.replace("read: () => and(),", "read: (author) => eq(author.user, user.id),");
    assert_ne!(changed, text, "the schema of the example changed: the test edits the read rule of authors");
    std::fs::write(&schema, changed).unwrap();
    set_server_code(app.path(), &rejecting("new_schema"));
    sighup(&server);
    let event = next_event(&lines, &RELOAD_ENDS);
    assert_eq!((&event["fields"]["event"], &event["fields"]["state"]), (&json!("reload_operation"), &json!("done")), "{event}");
    assert_eq!(rejected_reason(&write_note(&server, data.path(), "n1", " ").await), Some("new_schema"), "the code of the new build serves");
}

/// T4 (plan 4a-2, ruling 16) and Task 13 of plan 4c: a package directory that comes after the start changes the base set,
/// and the reload installs it as a `base_set` operation; the new build serves. The twin: a reload of the app with the
/// directory gone again is refused with `package_removed` (a reload uninstalls nothing), and the build of the operation
/// serves.
#[tokio::test]
async fn a_new_package_directory_runs_as_an_operation() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    common::manifest::write_manifest(app.path(), "crm", &[]);
    set_server_code(app.path(), &rejecting("new_package"));
    sighup(&server);
    let event = next_event(&lines, &RELOAD_ENDS);
    assert_eq!((&event["fields"]["event"], &event["fields"]["state"]), (&json!("reload_operation"), &json!("done")), "{event}");
    assert_eq!(rejected_reason(&write_note(&server, data.path(), "n1", " ").await), Some("new_package"), "the new build serves");

    std::fs::remove_dir_all(app.path().join("packages/crm")).unwrap();
    set_server_code(app.path(), &rejecting("crm_gone"));
    sighup(&server);
    let event = next_event(&lines, &RELOAD_ENDS);
    assert_eq!(event["fields"]["event"], "base_set_refused", "{event}");
    assert_eq!(event["level"], "ERROR", "{event}");
    assert!(event["fields"]["detail"].as_str().is_some_and(|detail| detail.contains("package_removed")), "{event}");
    assert_eq!(
        rejected_reason(&write_note(&server, data.path(), "n2", "a note").await),
        Some("new_package"),
        "the refused build does not serve"
    );
}

/// The settings and the secrets of the packages are resolved at the start, and auth keeps the secret keys of the start
/// (review of Task 5, finding 1). A reload that finds other declared keys with the same name and version runs as a
/// `base_set` operation (Task 13 of plan 4c), which resolves them and gives auth the new secret keys; so does a reload
/// that takes the key away again.
#[tokio::test]
async fn a_new_setting_key_with_the_same_version_runs_as_an_operation() {
    let app = example_copy();
    let manifest = |config: &str| {
        let text = format!(
            "export default {{ name: 'crm', version: '1.0.0', description: 'Test package crm', peerVersions: {{ ferrobase: '*' }}{config} }}\n"
        );
        std::fs::create_dir_all(app.path().join("packages/crm")).unwrap();
        std::fs::write(app.path().join("packages/crm/manifest.ts"), text).unwrap();
    };
    manifest("");
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    manifest(", config: { syncDays: { type: 'int', default: 30, description: 'Days' } }");
    set_server_code(app.path(), &rejecting("new_key"));
    sighup(&server);
    let event = next_event(&lines, &RELOAD_ENDS);
    assert_eq!((&event["fields"]["event"], &event["fields"]["state"]), (&json!("reload_operation"), &json!("done")), "{event}");
    assert_eq!(rejected_reason(&write_note(&server, data.path(), "n1", " ").await), Some("new_key"), "the new code serves");

    manifest("");
    sighup(&server);
    let event = next_event(&lines, &RELOAD_ENDS);
    assert_eq!((&event["fields"]["event"], &event["fields"]["state"]), (&json!("reload_operation"), &json!("done")), "{event}");
}

/// A reload compares the declared keys and their types, not their text: a new description of a key reloads, and a new
/// type of the same key runs as a `base_set` operation (Task 13 of plan 4c).
#[tokio::test]
async fn a_new_description_reloads_and_a_new_type_runs_as_an_operation() {
    let app = example_copy();
    let manifest = |config: &str| {
        let text = format!(
            "export default {{ name: 'crm', version: '1.0.0', description: 'Test package crm', peerVersions: {{ ferrobase: '*' }}, config: {{ syncDays: {config} }} }}\n"
        );
        std::fs::create_dir_all(app.path().join("packages/crm")).unwrap();
        std::fs::write(app.path().join("packages/crm/manifest.ts"), text).unwrap();
    };
    manifest("{ type: 'int', default: 30, description: 'Days' }");
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &[]);

    manifest("{ type: 'int', default: 30, description: 'Days between two syncs' }");
    set_server_code(app.path(), &rejecting("new_description"));
    sighup(&server);
    let event = next_event(&lines, &RELOAD_ENDS);
    assert_eq!(event["fields"]["event"], "reloaded", "{event}");

    manifest("{ type: 'string', default: 'x', description: 'Days' }");
    sighup(&server);
    let event = next_event(&lines, &RELOAD_ENDS);
    assert_eq!((&event["fields"]["event"], &event["fields"]["state"]), (&json!("reload_operation"), &json!("done")), "{event}");
}

/// The body of `GET /api/packages/help-values` with the bearer `token`.
fn help_values(server: &Server, token: &str) -> Value {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    write!(
        stream,
        "GET /api/packages/help-values HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    serde_json::from_str(body).unwrap_or_else(|_| panic!("no JSON: {body:?}"))
}

/// Final pass (Task 12): a reload reads the help files again. A topic that the reload adds names a `bool` setting with
/// `hiddenWhen`: after the reload, the help values hold that condition.
#[tokio::test]
async fn a_reload_reads_the_help_values_again() {
    let app = example_copy();
    let manifest = "export default { name: 'tips', version: '1.0.0', description: 'Test package tips', peerVersions: { ferrobase: '*' }, \
         config: { hide: { type: 'bool', default: true, description: 'Hide the tips' } }, client: { help: 'help' } }\n";
    std::fs::create_dir_all(app.path().join("packages/tips/help")).unwrap();
    std::fs::write(app.path().join("packages/tips/manifest.ts"), manifest).unwrap();
    std::fs::write(app.path().join("packages/tips/help/start.md"), "---\ntitle: Start\nsummary: The start\n---\nText\n").unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    let token = {
        let data = data.path().to_owned();
        ferrobase_log::spawn_blocking(move || common::token_for(&data, "alice")).await.unwrap()
    };
    let before = help_values(&server, &token);
    assert_eq!(before["conditions"]["pkg.tips.hide"], Value::Null, "{before}");

    std::fs::write(
        app.path().join("packages/tips/help/more.md"),
        "---\ntitle: More\nsummary: More tips\nhiddenWhen: pkg.tips.hide\n---\nText\n",
    )
    .unwrap();
    sighup(&server);
    let event = next_event(&lines, &RELOAD_ENDS);
    assert_eq!(event["fields"]["event"], "reloaded", "{event}");
    let after = help_values(&server, &token);
    assert_eq!(after["conditions"]["pkg.tips.hide"], json!(true), "{after}");
    assert_eq!(after["tokens"], before["tokens"], "{after}");
}

/// A change of the peers of a package, with the same base set and the same schemas, is refused with its own event
/// `peers_changed` (as `schema_changed` and `base_set_changed` have theirs), and the old build serves.
#[tokio::test]
async fn a_change_of_the_peers_is_refused_with_peers_changed() {
    let app = example_copy();
    common::manifest::write_manifest(app.path(), "ztools", &[]);
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    common::manifest::write_manifest(app.path(), "ztools", &[("notes", "*")]);
    set_server_code(app.path(), &rejecting("new_peers"));
    sighup(&server);
    let event = next_event(&lines, &["reloaded", "reload_failed", "schema_changed", "base_set_changed", "peers_changed"]);
    assert_eq!(event["fields"]["event"], "peers_changed", "{event}");
    assert_eq!(event["level"], "ERROR", "{event}");
    assert_eq!(
        rejected_reason(&write_note(&server, data.path(), "n1", " ").await),
        Some("title_required"),
        "the code of the refused build serves"
    );
}

/// S5 (Review Focus 1; plan 2, E6): two signals in a row run two reloads, one after the other, and the last build
/// serves. The second signal goes after the first request is seen (`reload_requested`), so that the two signals are
/// two requests and not one signal of the system.
#[tokio::test]
async fn two_signals_in_a_row_run_two_reloads_one_after_the_other_and_the_last_build_serves() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    set_server_code(app.path(), &rejecting("hook_a"));
    sighup(&server);
    next_event(&lines, &["reload_requested"]);
    set_server_code(app.path(), &rejecting("hook_b"));
    sighup(&server);
    let first = next_event(&lines, &["reloaded", "reload_failed", "schema_changed"]);
    let second = next_event(&lines, &["reloaded", "reload_failed", "schema_changed"]);
    for event in [&first, &second] {
        assert_eq!(event["fields"]["event"], "reloaded", "{event}");
    }
    let seq = |event: &Value, name: &str| event["fields"][name].as_u64().unwrap_or_else(|| panic!("no {name}: {event}"));
    assert!(seq(&first, "started_seq") < seq(&first, "ended_seq"), "{first}");
    assert!(seq(&second, "started_seq") > seq(&first, "ended_seq"), "the second reload started before the first ended: {first} {second}");
    assert_eq!(rejected_reason(&write_note(&server, data.path(), "n1", "a note").await), Some("hook_b"));
}

/// Review 7 of 3a, item 7: the handler of `SIGHUP` is the first step of `main`, before the arguments and the log. A
/// `SIGHUP` that comes there never ends the process: it is kept, and its reload runs after the ready line. The binary
/// holds at its first step while the variable `FERROBASE_TEST_HOLD_MAIN` is set (feature `test-support`) and goes on at
/// a line on stdin. Red before the fix: the signal ended the process (no ready line). Mutation: the handler is made
/// after the hold → the same red.
#[test]
fn a_sighup_before_the_arguments_are_read_is_kept_and_reloads_after_ready() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let mut command = ferrobase(&[
        "serve",
        "--app",
        app.path().to_str().unwrap(),
        "--data",
        data.path().to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
        "--test-held-limits",
        "--log-format",
        "json",
    ]);
    command.env("RUST_LOG", "ferrobase=info").env("FERROBASE_TEST_HOLD_MAIN", "1");
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut held = String::new();
    stderr.read_line(&mut held).unwrap();
    assert_eq!(held.trim(), "held at the first step of main", "{held:?}");
    let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGHUP).unwrap();
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let (sent, lines) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        for line in stderr.lines() {
            let Ok(line) = line else { break };
            if let Ok(value) = serde_json::from_str::<Value>(&line)
                && sent.send(value).is_err()
            {
                break;
            }
        }
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let server = Server { child, url: String::new() };
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready");
    let ended = next_event(&lines, &["reloaded", "reload_failed", "schema_changed"]);
    assert_eq!(ended["fields"]["event"], "reloaded", "{ended}");
    drop(server);
}

/// The count of the rows of `audit` of the note `id`, read from the data file of `data` (read only).
fn audit_count(data: &Path, id: &str) -> i64 {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row("SELECT count(*) FROM audit WHERE collection = 'notes/notes' AND record = ?1", [test_id(id)], |row| row.get(0)).unwrap()
}

/// The server code of the trigger tests with no trigger: a route that writes a `notes/docs` row and appends to its
/// document in one transaction, so the document is not notified.
const APPENDING: &str = "import { routes, yjs } from 'ferrobase:server'

routes.post(
    '/append',
    async (_request, ctx) => {
        await ctx.admin.db.create('notes/docs', { id: 'DOC', body: 'BODY', mode: '' })
        await ctx.admin.db.transaction(async () => {
            await yjs.apply({ collection: 'notes/docs', id: 'DOC', field: 'body' }, new Uint8Array([1, 1, 77, 0, 4, 1, 1, 116, 1, 122, 0]))
        })
        return Response.json({ ok: true })
    },
    { public: true }
)
";

/// A trigger of the field, whose run writes a log line.
const TRIGGER: &str = "
import { log } from 'ferrobase:server'

yjs.onAppend('notes/docs.body', async ({ seq }) => log.info('test', 'the trigger ran', { seq }))
";

/// A copy of the fixture app of the trigger with the migrations of its two packages, and the server code [`appending`].
fn appending_app() -> tempfile::TempDir {
    let app = crate::server_code::fixture_copy("yjs_trigger");
    set_server_code(app.path(), &appending());
    for package in ["notes", "other"] {
        let args = ["migrate", "generate", "--app", app.path().to_str().unwrap(), "--package", package, "--name", "init"];
        let output = ferrobase(&args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    app
}

fn appending() -> String {
    APPENDING.replace("DOC", &test_id("d1")).replace("BODY", &test_id("bd1"))
}

fn append_by_route(server: &Server) {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    write!(stream, "POST /api/notes/append HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
}

/// Waits for a line that holds `text`. `HANG_GUARD` is a failure path only.
fn wait_line(lines: &Receiver<Value>, text: &str) {
    loop {
        match lines.recv_timeout(HANG_GUARD) {
            Ok(line) if line.to_string().contains(text) => return,
            Ok(_) => {}
            Err(error) => panic!("no line with `{text}` in {HANG_GUARD:?}: {error}"),
        }
    }
}

/// Waits for the line of the run of [`TRIGGER`].
fn trigger_ran(lines: &Receiver<Value>) {
    wait_line(lines, "the trigger ran");
}

/// Spec 15.3: each start enqueues the job of each document that is not notified (`finish_backend`).
#[tokio::test]
async fn a_start_runs_the_trigger_of_a_pending_document() {
    let app = appending_app();
    let data = ferrobase_testlog::private_tempdir();
    let (server, _lines, _) = serve(app.path(), data.path(), &[]);
    append_by_route(&server);
    drop(server);
    set_server_code(app.path(), &format!("{}{TRIGGER}", appending()));
    let (_server, lines, _) = serve(app.path(), data.path(), &[]);
    trigger_ran(&lines);
}

/// A reload that adds the first trigger runs it for the pending documents, with no room open.
#[tokio::test]
async fn a_reload_that_adds_a_trigger_runs_it() {
    let app = appending_app();
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    append_by_route(&server);
    set_server_code(app.path(), &format!("{}{TRIGGER}", appending()));
    sighup(&server);
    let event = next_event(&lines, &["reloaded", "reload_failed", "schema_changed"]);
    assert_eq!(event["fields"]["event"], "reloaded", "{event}");
    trigger_ran(&lines);
}

/// A trigger of the field whose run fails.
const FAILING_TRIGGER: &str = "
yjs.onAppend('notes/docs.body', async () => {
    throw new Error('the trigger fails')
})
";

/// Ruling 72: a reload runs a document whose trigger failed for good again, with the new handler.
#[tokio::test]
async fn a_reload_runs_a_failed_document_again() {
    let app = appending_app();
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines, _) = serve(app.path(), data.path(), &["--job-attempts", "1"]);
    append_by_route(&server);
    set_server_code(app.path(), &format!("{}{FAILING_TRIGGER}", appending()));
    sighup(&server);
    wait_line(&lines, "job_failed");
    set_server_code(app.path(), &format!("{}{TRIGGER}", appending()));
    sighup(&server);
    trigger_ran(&lines);
}

/// The server code of the audit test: `notes/notes` is registered for the audit log with its field `title`.
const AUDITED: &str =
    "import { registries } from 'ferrobase:server'\n\nregistries.provide('ferrobase.audit', { collection: 'notes', fields: ['title'] })\n";

/// A6 of the audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 3.2; plan risk R3): the entry of a
/// JS package registers its collection at the start, so a write of a note writes its row. A reload whose code drops the
/// entry swaps the pool; after the install of the follower (`audit_installed`), a write writes no row.
#[tokio::test]
async fn a_reload_that_drops_an_audit_entry_stops_its_rows_after_the_install() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    set_server_code(app.path(), AUDITED);
    let (server, lines, _) = serve(app.path(), data.path(), &[]);
    assert_eq!(write_note(&server, data.path(), "n1", "first").await["ok"], true);
    assert_eq!(audit_count(data.path(), "n1"), 1, "the start installs the entry");

    set_server_code(app.path(), "export {}\n");
    sighup(&server);
    // The installs of the start come before this line; the install of the reload follows the swap, before or after the
    // line `reloaded`.
    next_event(&lines, &["reload_requested"]);
    let ends = ["reloaded", "reload_failed", "schema_changed", "audit_installed", "audit_install_failed", "audit_install_after_stop"];
    let (first, second) = (next_event(&lines, &ends), next_event(&lines, &ends));
    let mut seen = [first["fields"]["event"].clone(), second["fields"]["event"].clone()];
    seen.sort_by_key(ToString::to_string);
    assert_eq!(seen, ["audit_installed", "reloaded"], "{first} {second}");

    assert_eq!(write_note(&server, data.path(), "n2", "second").await["ok"], true);
    assert_eq!(audit_count(data.path(), "n2"), 0, "after the install, the dropped entry writes no row");
}
