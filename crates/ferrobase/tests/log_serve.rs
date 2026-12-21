//! Log delivery in `serve` (plan 1e-4, Task 8): the log database, the lines of the start, the level of the file, what
//! reaches Sentry, a DSN that changes while the server runs, a panic, the secrets, and `ferrobase logs` beside a
//! running server.
//!
//! No test sleeps or polls. Each wait is an event: the ready line, a stderr line (read through a channel), a count of
//! the test Sentry server, or the exit of a child. `HANG_GUARD` ends a wait on a failure path only. Each Sentry server
//! holds its port while a child uses it, and each data directory is a private (0700) tempdir.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
#[path = "common/key_routes.rs"]
mod key_routes;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

use common::{PUBLIC_URL, Server, example_copy, exit_output, ferrobase, serve_command, wait_guarded};
use ferrobase_log::read::{Query, ReadLine, read};
use ferrobase_log::test_support::SentryServer;
use ferrobase_sync::test_support::HANG_GUARD;

fn data_dir() -> tempfile::TempDir {
    tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap()
}

/// The stderr of a child, read on a thread of its own; each line comes through a channel.
struct Stderr {
    lines: Receiver<String>,
}

impl Stderr {
    /// The next line that holds each of `needles`; the lines before it are dropped.
    fn wait_for(&self, needles: &[&str]) -> String {
        loop {
            let line = self.lines.recv_timeout(HANG_GUARD).unwrap_or_else(|_| panic!("no stderr line with {needles:?}"));
            if needles.iter().all(|needle| line.contains(needle)) {
                return line;
            }
        }
    }

    /// Each line up to the end of the stream (the child ended).
    fn rest(&self) -> String {
        let mut text = String::new();
        while let Ok(line) = self.lines.recv_timeout(HANG_GUARD) {
            text.push_str(&line);
            text.push('\n');
        }
        text
    }
}

/// Starts `command` with its stderr in a channel and its stdin piped; waits for the ready line.
fn start_logged(command: &mut Command) -> (Server, Stderr) {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (send, lines) = channel();
    ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    (Server { child, url: ready["url"].as_str().unwrap().to_owned() }, Stderr { lines })
}

/// Stops the server in order (SIGTERM) and returns what stderr held in full.
fn stop(server: Server, stderr: &Stderr) -> String {
    drop(server);
    stderr.rest()
}

/// A copy of the example with the three routes of the tests.
fn log_route() -> tempfile::TempDir {
    let app = example_copy();
    let routes = "import { log, newId, routes } from 'ferrobase:server'\n\
        routes.post('/log/info', async () => { log.info('t.info', 'info-marker-v'); return Response.json({ ok: true }) }, { public: true })\n\
        routes.post('/log/warn', async () => { log.warn('t.warn', 'warn-marker-v'); return Response.json({ ok: true }) }, { public: true })\n\
        routes.post('/log/record', async (_request, ctx) => {\n\
            const owner = await ctx.admin.db.create('users', { id: newId(), role: 'member' })\n\
            const created = await ctx.admin.db.create('notes/notes', { title: 'rec-marker-v8', private: false, owner: owner.id })\n\
            const note = await ctx.admin.db.get('notes/notes', created.id)\n\
            log.warn('notes.check', 'checked a note', { title: note.title })\n\
            throw new Error(note.title)\n\
        }, { public: true })\n";
    std::fs::write(app.path().join("packages/notes/server/log_route.ts"), routes).unwrap();
    let index = app.path().join("packages/notes/server/index.ts");
    let mut text = std::fs::read_to_string(&index).unwrap();
    text.push_str("\nimport './log_route'\n");
    std::fs::write(index, text).unwrap();
    app
}

fn post(server: &Server, path: &str) -> u16 {
    key_routes::call_json("POST", &format!("{}/api/notes{path}", server.url)).0
}

/// Each row of the log database of `data`.
fn rows(data: &Path) -> Vec<ReadLine> {
    let query = Query { min_level: tracing::Level::TRACE, since: None, grep: None, limit: 100_000 };
    let data = std::fs::canonicalize(data).unwrap();
    let (lines, _) = read(&ferrobase_log::database::log_file(&data), &query, 0).expect("the log rows");
    assert!(!lines.is_empty(), "the log database holds rows");
    lines
}

fn text_of(line: &ReadLine) -> String {
    format!("{} {} {}", line.message, line.fields, line.spans)
}

fn any_row_has(rows: &[ReadLine], needle: &str) -> bool {
    rows.iter().any(|line| text_of(line).contains(needle))
}

fn with_dsn<'a>(command: &'a mut Command, dsn: &str) -> &'a mut Command {
    command.env("FERROBASE_LOG_SENTRY_DSN", dsn)
}

fn secret(data: &Path, args: &[&str], stdin: &str) {
    let mut command = ferrobase(&["config", "secret"]);
    command.args(args).args(["--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL, "--json"]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

fn set_dsn(data: &Path, dsn: &str) {
    secret(data, &["set", "log.sentry.dsn", "--value-stdin"], &format!("{dsn}\n"));
}

fn event_json(server: &SentryServer) -> Vec<serde_json::Value> {
    server.events()
}

/// V1: the lines before the open of the log database are on stderr only; the lines after it are in the database.
#[test]
fn early_lines_go_to_stderr_only() {
    let app = log_route();
    let data = data_dir();
    let (server, stderr) = start_logged(&mut serve_command(app.path(), data.path()));
    assert_eq!(post(&server, "/log/info"), 200);
    let log = stop(server, &stderr);
    assert!(log.contains("data directory locked") && log.contains("listening"), "{log}");
    let rows = rows(data.path());
    assert!(rows.iter().any(|line| line.message == "listening"), "a row with listening");
    assert!(any_row_has(&rows, "info-marker-v"), "a row with the line of server code");
    assert!(!any_row_has(&rows, "data directory locked"), "the line before the open is not in the database");
    assert!(!any_row_has(&rows, "master key loaded"), "the line before the open is not in the database");
}

/// V2: the level of the file holds back the lower lines, and `off` makes no file.
#[test]
fn the_level_of_the_file() {
    let app = log_route();
    let data = data_dir();
    let (server, stderr) = start_logged(serve_command(app.path(), data.path()).env("FERROBASE_LOG_SQLITE_LEVEL", "warn"));
    assert_eq!(post(&server, "/log/info"), 200);
    assert_eq!(post(&server, "/log/warn"), 200);
    stop(server, &stderr);
    let rows = rows(data.path());
    assert!(any_row_has(&rows, "warn-marker-v"), "the warn line is stored");
    assert!(!any_row_has(&rows, "info-marker-v"), "the info line is not stored");

    let off = data_dir();
    let (server, stderr) = start_logged(serve_command(app.path(), off.path()).env("FERROBASE_LOG_SQLITE_LEVEL", "off"));
    stop(server, &stderr);
    assert!(!off.path().join("db/logs.sqlite").exists(), "level off makes no log database");
    assert!(off.path().join("db/data.sqlite").exists(), "the data database exists");
}

/// V3: the value of a record is in the log database and in no envelope.
#[test]
fn no_record_value_in_an_envelope() {
    let app = log_route();
    let data = data_dir();
    let sentry = SentryServer::start();
    let (server, stderr) = start_logged(with_dsn(&mut serve_command(app.path(), data.path()), &sentry.dsn("key-v3")));
    assert_eq!(post(&server, "/log/record"), 500);
    sentry.reach(2);
    let log = stop(server, &stderr);
    for body in sentry.bodies() {
        assert!(!String::from_utf8_lossy(&body).contains("rec-marker-v8"), "a record value is in an envelope");
    }
    let events = event_json(&sentry);
    // The message of an event is the call site, never the text of the line, and `stack` is no allowed field (the
    // ruling that replaced ruling 8 in Task 4): the event of the thrown route shows neither the error nor its stack.
    let warn = events
        .iter()
        .find(|event| event["logger"] == "ferrobase::server_code" && event["contexts"]["fields"]["context"] == "notes.check")
        .unwrap_or_else(|| panic!("{events:?}"));
    assert_eq!(warn["level"], "warning");
    assert_eq!(warn["contexts"]["fields"]["message"], "[in the log database]", "{warn}");
    assert_eq!(warn["contexts"]["fields"]["extra"], "[in the log database]", "{warn}");
    let failed = events.iter().find(|event| event["logger"] == "ferrobase_js::route_call").unwrap_or_else(|| panic!("{events:?}"));
    // The level `error` is the default of an event and is not written.
    assert!(failed["level"].is_null(), "{failed}");
    assert_eq!(failed["contexts"]["fields"]["error"], "[in the log database]", "{failed}");
    assert_eq!(failed["contexts"]["fields"]["stack"], "[in the log database]", "{failed}");
    // The twin: the log database holds the value.
    let rows = rows(data.path());
    let checked = rows.iter().find(|line| text_of(line).contains("notes.check") && text_of(line).contains("rec-marker-v8"));
    assert!(checked.is_some(), "the warn row of server code holds the value");
    let route =
        rows.iter().find(|line| text_of(line).contains("route_failed") && line.fields["error"].to_string().contains("rec-marker-v8"));
    assert!(route.is_some(), "the error field of the route_failed row holds the value");
    assert!(!log.contains("key-v3"), "the DSN key is on stderr");
}

/// V4: a DSN that is set through the control socket has effect at once; a new one replaces it; a removed one sends
/// nothing.
#[test]
fn a_new_dsn_through_the_socket() {
    let app = log_route();
    let data = data_dir();
    let (a, b) = (SentryServer::start(), SentryServer::start());
    let (server, stderr) = start_logged(&mut serve_command(app.path(), data.path()));
    set_dsn(data.path(), &a.dsn("key-a"));
    stderr.wait_for(&["sentry_client_changed", "on=true"]);
    assert_eq!(post(&server, "/log/warn"), 200);
    a.reach(1);
    set_dsn(data.path(), &b.dsn("key-b"));
    stderr.wait_for(&["sentry_client_changed", "on=true"]);
    assert_eq!(post(&server, "/log/warn"), 200);
    b.reach(1);
    secret(data.path(), &["remove", "log.sentry.dsn"], "");
    stderr.wait_for(&["sentry_client_changed", "on=false"]);
    assert_eq!(post(&server, "/log/warn"), 200);
    stop(server, &stderr);
    assert_eq!(a.bodies().len(), 1, "the old project got nothing after the change");
    assert_eq!(b.bodies().len(), 1, "a removed DSN sends nothing");
}

/// V5: a panic of the writer thread reaches Sentry.
#[test]
fn a_panic_reaches_sentry() {
    let app = example_copy();
    let data = data_dir();
    let sentry = SentryServer::start();
    let (mut server, _stderr) =
        start_logged(with_dsn(serve_command(app.path(), data.path()).arg("--test-kill-writer"), &sentry.dsn("key-v5")));
    server.child.stdin.take().unwrap().write_all(b"kill\n").unwrap();
    let status = wait_guarded(&mut server.child).unwrap_or_else(|message| panic!("{message}"));
    assert!(!status.success(), "{status:?}");
    sentry.reach(1);
    let events = event_json(&sentry);
    assert!(events.iter().any(|event| event["exception"]["values"][0]["type"] == "panic"), "{events:?}");
    // The text of the panic can hold data: it is in no body (only a fixed text and the location go).
    for body in sentry.bodies() {
        assert!(!String::from_utf8_lossy(&body).contains("a test killed the writer thread"), "the payload of the panic is in an envelope");
    }
}

/// V6: the DSN is on no disk and in no log, and the setup token is not in the database.
#[test]
fn no_secret_on_disk_or_in_the_log() {
    let app = example_copy();
    let data = data_dir();
    let sentry = SentryServer::start();
    let (server, stderr) = start_logged(&mut serve_command(app.path(), data.path()));
    let token_line = stderr.wait_for(&[ferrobase_auth::setup::SETUP_LINE_PREFIX]);
    let token = token_line.rsplit(": ").next().unwrap().trim().to_owned();
    assert!(token.starts_with(ferrobase_auth::setup::SETUP_PREFIX), "{token_line}");
    set_dsn(data.path(), &sentry.dsn("key-v6"));
    stderr.wait_for(&["sentry_client_changed", "on=true"]);
    let log = stop(server, &stderr);
    assert!(!log.contains("key-v6"), "the DSN is on stderr");
    let mut files = 0;
    for entry in std::fs::read_dir(data.path().join("db")).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        files += 1;
        assert!(!bytes.windows(6).any(|window| window == b"key-v6"), "the DSN is in a file of db/");
    }
    assert!(files >= 2, "the data database and the log database were read");
    let rows = rows(data.path());
    assert!(!any_row_has(&rows, &token), "the setup token is in the log database");
}

/// V7: a plain DSN for another host is refused with one line, and the server runs.
#[test]
fn a_refused_dsn_does_not_stop_the_server() {
    let app = example_copy();
    let data = data_dir();
    let (server, stderr) = start_logged(with_dsn(&mut serve_command(app.path(), data.path()), "http://key-v7@a.example/1"));
    let log = stop(server, &stderr);
    assert!(log.contains("sentry_dsn_refused") && log.contains("plain_http"), "{log}");
    assert!(!log.contains("key-v7"), "{log}");
}

/// V8: `ferrobase logs` reads the file beside a running server, and the start flushed its lines before the ready line.
#[test]
fn logs_beside_a_running_server() {
    let app = example_copy();
    let data = data_dir();
    let (server, stderr) = start_logged(&mut serve_command(app.path(), data.path()));
    let names = || {
        let mut names: Vec<_> =
            std::fs::read_dir(data.path().join("db")).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    let before = names();
    let logs = |grep: &str| {
        let mut command = ferrobase(&["logs", "--data", data.path().to_str().unwrap(), "--grep", grep]);
        exit_output(&mut command)
    };
    let found = logs("listening");
    assert_eq!(found.status.code(), Some(0), "{}", String::from_utf8_lossy(&found.stderr));
    assert!(String::from_utf8_lossy(&found.stdout).contains("listening"), "{}", String::from_utf8_lossy(&found.stdout));
    let none = logs("no-such-marker-v8");
    assert_eq!(none.status.code(), Some(0), "{}", String::from_utf8_lossy(&none.stderr));
    assert!(none.stdout.is_empty(), "{}", String::from_utf8_lossy(&none.stdout));
    assert_eq!(names(), before, "`logs` made no file");
    stop(server, &stderr);
}

/// The log database opens after `secure_data_dir`. An old log file that the group can read is closed by
/// `secure_data_dir` first (its warning is on stderr), so the open finds it private and has nothing to fix. With the
/// open first, the open would fix the file itself and write `log_file_mode_fixed`, and `secure_data_dir` would find
/// nothing to close under `db/`.
#[test]
fn the_database_opens_after_the_data_directory_is_secured() {
    use ferrobase_log::database::DatabaseConfig;
    let app = example_copy();
    let data = data_dir();
    let (delivery, _parts) = ferrobase_log::layer::Delivery::new(std::sync::Arc::new(ferrobase_data::SystemClock));
    delivery.open_database(data.path(), DatabaseConfig { level: tracing::level_filters::LevelFilter::INFO, keep_days: 14 }).unwrap();
    delivery.stop();
    let set = |path: &Path, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    set(&data.path().join("db/logs.sqlite"), 0o644);
    set(&data.path().join("db"), 0o755);
    set(data.path(), 0o755);
    let (server, stderr) = start_logged(&mut serve_command(app.path(), data.path()));
    let log = stop(server, &stderr);
    assert!(log.contains("removed the group and other bits"), "secure_data_dir closed the old file: {log}");
    assert!(!log.contains("log_file_mode_fixed"), "the open found the file private already: {log}");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(data.path()), 0o700);
    assert_eq!(mode(&data.path().join("db")) & 0o077, 0, "db/ is private");
    assert_eq!(mode(&data.path().join("db/logs.sqlite")) & 0o077, 0, "the log file is private");
}
