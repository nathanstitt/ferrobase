//! `ferrobase seed` (plan 4d, Task 9): on a new data directory, on a directory with a database, and through the control
//! socket of a running server (the op `seed.run`). The fixture `tests/fixtures/seed` has the packages `demo` and `extra`.
//! No test sleeps or bounds a time: each wait is on a line, on a frame or on the end of a process, and `HANG_GUARD` is a
//! failure path only.
#![cfg(unix)]
use crate::common;

use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{ChildStdin, Command, Stdio},
    sync::mpsc::Receiver,
};

use common::{
    PUBLIC_URL, Server, auth_json, ferrobase, ferrobase_test,
    seed::{column, db_of, dump, fixture_app, meta, report_of, run, seed_command, stderr_of, table},
    serve_command, start_command,
};
use ferrobase_auth::secrets::SECRET_KEY_ENV;
use ferrobase_data::seed::{seed_row_id, seed_user_id};
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use serde_json::{Value, json};

const DEMO_SEED: &str = "packages/demo/seed.ts";
const EXTRA_SEED: &str = "packages/extra/seed.ts";
const DEMO_SERVER: &str = "packages/demo/server/index.ts";
const SEED_PASSWORD: &str = "seed-password";

/// `ferrobase seed --data <data> --app <app> --env <env> --json <more>`, with `info` lines on stderr. The public URL comes
/// from the environment of the process: the command has no flag for it.
fn seed_cli(app: &Path, data: &Path, env: &str, more: &[&str]) -> Command {
    let mut command = ferrobase(&["seed", "--data", data.to_str().unwrap(), "--app", app.to_str().unwrap(), "--env", env, "--json"]);
    command.args(more).env("FERROBASE_HTTP_PUBLIC_URL", PUBLIC_URL).env("RUST_LOG", "info");
    command
}

/// [`seed_cli`] with `--test-held-limits`: no hook limit comes by the clock, so that a test that is not about time does
/// not depend on the speed of the machine.
fn held_cli(app: &Path, data: &Path, env: &str, more: &[&str]) -> Command {
    let mut command = seed_cli(app, data, env, more);
    command.arg("--test-held-limits");
    command
}

/// A fixture copy, and a data directory that `ferrobase seed` made from it.
fn seeded() -> (tempfile::TempDir, tempfile::TempDir) {
    let app = fixture_app();
    let data = ferrobase_testlog::private_tempdir();
    report_of(&run(&mut held_cli(app.path(), data.path(), "test", &[])));
    (app, data)
}

/// The seed of `demo` that first deletes the visitors of the demo (ruling 36), then seeds as the fixture does.
fn demo_reset_seed(app: &Path) {
    let seed = std::fs::read_to_string(app.join(DEMO_SEED)).unwrap();
    let head = "export default defineSeed(async (ctx) => {\n";
    let guard = "    const visitors = ['visitor@example.test']\n    for (const user of await ctx.users.list({ seeded: false })) {\n        if (visitors.includes(user.email)) await ctx.users.delete(user.email)\n    }\n";
    assert!(seed.contains(head));
    std::fs::write(app.join(DEMO_SEED), seed.replace(head, &format!("{head}{guard}"))).unwrap();
}

/// The fixture seed of `demo` with no note `n2`.
fn without_n2(app: &Path) {
    let seed = std::fs::read_to_string(app.join(DEMO_SEED)).unwrap();
    let changed = seed.replace("    await ctx.put('demo/notes', { id: ctx.id('n2'), title: titles, owner: ann.id })\n", "");
    assert_ne!(seed, changed);
    std::fs::write(app.join(DEMO_SEED), changed).unwrap();
}

/// The fixture seed of `demo` with the note `n4` after `n1` (before `n2`).
fn with_n4(app: &Path) {
    let seed = std::fs::read_to_string(app.join(DEMO_SEED)).unwrap();
    let n2 = "    await ctx.put('demo/notes', { id: ctx.id('n2'), title: titles, owner: ann.id })\n";
    let n4 = "    await ctx.put('demo/notes', { id: ctx.id('n4'), title: 'fourth', owner: ann.id })\n";
    assert!(seed.contains(n2));
    std::fs::write(app.join(DEMO_SEED), seed.replace(n2, &format!("{n4}{n2}"))).unwrap();
}

/// The access token of the user `user` (an id or an email), from `ferrobase auth token`.
fn token_of(data: &Path, user: &str) -> String {
    let answer = auth_json(data, &["token", "--user", user], "");
    assert_eq!(answer["ok"], true, "{answer}");
    answer["result"]["accessToken"].as_str().unwrap().to_string()
}

/// The status that a sign-in of `email` with `password` gets.
fn sign_in_status(server: &Server, email: &str, password: &str) -> u16 {
    let body = json!({"name": email, "password": password}).to_string();
    match ureq::post(&format!("{}/api/auth/sign-in", server.url)).set("Content-Type", "application/json").send_string(&body) {
        Ok(answer) => answer.status(),
        Err(ureq::Error::Status(status, _)) => status,
        Err(error) => panic!("no answer to the sign-in: {error}"),
    }
}

/// A client of a running server that follows the notes and the logs of the demo.
struct Watch {
    client: Client,
    notes: BTreeMap<String, Value>,
    logs: BTreeMap<String, Value>,
    answers: usize,
}

impl Watch {
    /// Connects with `token`, and waits for the snapshots of `demo/notes` and `demo/logs`.
    async fn connect(server: &Server, token: &str) -> Watch {
        let (mut client, ready) = Client::connect_with_token(server.port(), token).await;
        assert_eq!(ready["t"], "ready", "{ready}");
        client.send(json!({"t": "sub", "id": "notes", "collection": "demo/notes", "where": null})).await;
        client.send(json!({"t": "sub", "id": "logs", "collection": "demo/logs", "where": null})).await;
        let mut watch = Watch { client, notes: BTreeMap::new(), logs: BTreeMap::new(), answers: 0 };
        watch.until(|watch| watch.answers == 2).await;
        watch
    }

    fn apply(&mut self, frame: &Value) {
        let rows = match frame["sub"].as_str() {
            Some("notes") => &mut self.notes,
            Some("logs") => &mut self.logs,
            _ => return,
        };
        let id_of = |row: &Value| row["id"].as_str().unwrap_or_default().to_string();
        match frame["t"].as_str() {
            Some("snapshot") => {
                *rows = frame["rows"].as_array().unwrap().iter().map(|row| (id_of(row), row.clone())).collect();
                self.answers += 1;
            }
            Some("delta") => {
                rows.extend(frame["rows"].as_array().unwrap().iter().map(|row| (id_of(row), row.clone())));
                for id in frame["deletes"].as_array().unwrap() {
                    rows.remove(id.as_str().unwrap());
                }
                self.answers += 1;
            }
            Some("change") => match frame["event"].as_str() {
                Some("insert" | "update") => {
                    rows.insert(id_of(&frame["row"]), frame["row"].clone());
                }
                Some("delete") => {
                    rows.remove(frame["id"].as_str().unwrap());
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Reads frames until `done` holds. A frame that never comes ends at the hang guard of the client.
    async fn until(&mut self, done: impl Fn(&Watch) -> bool) {
        while !done(self) {
            let frame = self.client.next().await;
            self.apply(&frame);
        }
    }

    /// The title of the note `id`.
    fn title(&self, id: &str) -> Option<&str> {
        self.notes.get(id).and_then(|row| row["title"].as_str())
    }
}

/// The lines of the stderr of a child, on a channel.
fn lines_of(stderr: std::process::ChildStderr) -> Receiver<String> {
    let (sent, lines) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if sent.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

/// The next line of `lines` that holds `needle`. `HANG_GUARD` is a failure path only.
fn wait_line(lines: &Receiver<String>, needle: &str) -> String {
    loop {
        match lines.recv_timeout(HANG_GUARD) {
            Ok(line) if line.contains(needle) => return line,
            Ok(_) => {}
            Err(error) => panic!("no line with {needle:?} on stderr in {HANG_GUARD:?}: {error}"),
        }
    }
}

/// `ferrobase-test serve` of `app` on `data` with `more`: the server, its stdin, and the lines of its stderr. It has
/// `--test-held-limits`: a seed with a server up uses the server's timer.
fn start_test_server(app: &Path, data: &Path, more: &[&str]) -> (Server, ChildStdin, Receiver<String>) {
    let mut command = ferrobase_test(&[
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
    ]);
    command.args(more).env("RUST_LOG", "info").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let (stdin, stderr) = (child.stdin.take().unwrap(), child.stderr.take().unwrap());
    let lines = lines_of(stderr);
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let Ok(ready) = serde_json::from_str::<Value>(&line) else {
        let ended = child.wait().unwrap();
        let log: Vec<String> = lines.try_iter().collect();
        panic!("no ready line: {line:?}; the server ended with {ended}: {}", log.join("\n"));
    };
    assert_eq!(ready["event"], "ready");
    (Server { child, url: ready["url"].as_str().unwrap().to_string() }, stdin, lines)
}

/// A person with `ferrobase auth create-user`: the id.
fn person(data: &Path, email: &str, role: &str, superuser: bool) -> String {
    let mut args = vec!["create-user", "--email", email, "--role", role, "--password-stdin"];
    if superuser {
        args.push("--superuser");
    }
    let made = auth_json(data, &args, "a long password of a person\n");
    assert_eq!(made["ok"], true, "{made}");
    made["result"]["user"]["id"].as_str().unwrap().to_string()
}

/// P1: a new data directory gets the seeds, the same rows as a run of the seed command of the tests, and a server of the
/// directory starts and signs the seeded user in. Its twin is P9, the directory with a key in the environment.
#[test]
fn seed_a_new_data_directory() {
    let app = fixture_app();
    let (data, reference) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let report = report_of(&run(&mut held_cli(app.path(), data.path(), "test", &[])));
    assert_eq!(report["seeded"], json!(["demo", "extra"]), "{report}");
    assert_eq!((report["run"].as_i64(), report["state"].as_str()), (Some(1), Some("done")), "{report}");
    report_of(&run(&mut seed_command(app.path(), reference.path(), "test", &[])));
    let (made, want) = (dump(&db_of(data.path())), dump(&db_of(reference.path())));
    assert!(!made.is_empty());
    assert_eq!(made, want, "the dump of the seeded directory is the dump of a fresh run");
    assert!(!data.path().join("seed-run").exists(), "the scratch directory is gone");
    let server = start_command(&mut serve_command(app.path(), data.path()));
    assert_eq!(sign_in_status(&server, "ann@example.test", SEED_PASSWORD), 200);
}

/// P2 (review focus 1): the nightly demo reset on a running server. A visitor changed a seeded note, made a note, changed the
/// name and the password of the demo user and made an account; the run sets the seeded rows back, keeps the visitor's note,
/// removes the visitor's account, and the connected client sees each change. The twin is P1 (the same seed with nothing to set
/// back).
#[tokio::test]
async fn the_demo_reset_on_a_running_server() {
    let app = fixture_app();
    demo_reset_seed(app.path());
    let data = ferrobase_testlog::private_tempdir();
    let report = report_of(&run(&mut held_cli(app.path(), data.path(), "test", &[])));
    assert_eq!(report["run"], 1, "{report}");
    let server = start_command(&mut serve_command(app.path(), data.path()));
    let ann = seed_user_id("ann@example.test");
    let n1 = seed_row_id("demo", "test", "n1").unwrap();
    let mut watch = Watch::connect(&server, &token_of(data.path(), &ann)).await;
    assert_eq!(watch.title(&n1), Some("first"));

    // The visitor's changes: a client write, then the account.
    let own = test_id("u1");
    let ops = json!([
        {"op": "update", "collection": "demo/notes", "id": n1, "set": {"title": "visitor"}},
        {"op": "insert", "collection": "demo/notes", "row": {"id": own, "title": "mine", "owner": ann}},
    ]);
    let written = watch.client.write("w1", ops).await;
    assert_eq!(written["ok"], true, "{written}");
    watch.until(|watch| watch.title(&n1) == Some("visitor") && watch.title(&own) == Some("mine")).await;
    person(data.path(), "root@example.test", "member", true);
    let root = token_of(data.path(), "root@example.test");
    let patched = ureq::request("PATCH", &format!("{}/api/auth/admin/users/{ann}", server.url))
        .set("Authorization", &format!("Bearer {root}"))
        .set("Content-Type", "application/json")
        .send_string(&json!({"name": "Visitor"}).to_string())
        .unwrap();
    assert_eq!(patched.status(), 200);
    person(data.path(), "visitor@example.test", "member", false);

    let report = report_of(&run(&mut held_cli(app.path(), data.path(), "test", &[])));
    assert_eq!((report["run"].as_i64(), report["state"].as_str()), (Some(2), Some("done")), "{report}");
    // The client that was open all along gets the change of the run.
    watch.until(|watch| watch.title(&n1) == Some("first")).await;
    assert_eq!(watch.title(&own), Some("mine"), "the note of the visitor is not changed");
    let db = db_of(data.path());
    let users = table(&db, "users");
    assert_eq!(column(&users, "email"), ["ann@example.test", "root@example.test"].map(String::from), "the visitor's account is gone");
    let ann_row = users.iter().find(|row| row["id"] == ann.as_str()).unwrap();
    assert_eq!(ann_row["name"], "Ann", "the name of the demo user is set back");
    assert_eq!(table(&db, "demo_notes").iter().find(|row| row["id"] == own.as_str()).unwrap()["title"], "mine");

    // The password of the visitor: the next run sets the seed password back.
    let changed = auth_json(data.path(), &["set-password", "--user", &ann, "--password-stdin"], "a long password of the visitor\n");
    assert_eq!(changed["ok"], true, "{changed}");
    assert_eq!(sign_in_status(&server, "ann@example.test", SEED_PASSWORD), 401, "the password is the visitor's now");
    report_of(&run(&mut held_cli(app.path(), data.path(), "test", &[])));
    assert_eq!(sign_in_status(&server, "ann@example.test", SEED_PASSWORD), 200, "the seed password works again");
}

/// P3: after a run, the seed no longer writes `n2`: the next run deletes it, reports one row deleted, and the client gets the
/// delete.
#[tokio::test]
async fn a_seed_that_no_longer_writes_a_row() {
    let (app, data) = seeded();
    // The server runs the seed code of its start: the change comes before it.
    without_n2(app.path());
    let server = start_command(&mut serve_command(app.path(), data.path()));
    let mut watch = Watch::connect(&server, &token_of(data.path(), &seed_user_id("ann@example.test"))).await;
    let n2 = seed_row_id("demo", "test", "n2").unwrap();
    assert!(watch.notes.contains_key(&n2));
    let report = report_of(&run(&mut held_cli(app.path(), data.path(), "test", &[])));
    assert_eq!((report["run"].as_i64(), report["deleted"].as_u64()), (Some(2), Some(1)), "{report}");
    watch.until(|watch| !watch.notes.contains_key(&n2)).await;
}

/// `ferrobase seed` on a directory with a database starts a backend of its own, whose pool runs the `after` hooks of the
/// rows that the run writes: it has the configured public URL.
#[test]
fn an_after_hook_of_the_command_has_the_public_url() {
    let (app, data) = seeded();
    let server = std::fs::read_to_string(app.path().join(DEMO_SERVER)).unwrap();
    let changed = server
        .replace(
            "async ({ record }) => {\n    await jobs.enqueue",
            "async ({ record, db }) => {\n    await db.create('demo/logs', { id: newId(), text: `url:${publicUrl()}` })\n    await jobs.enqueue",
        )
        .replace("files, hooks, jobs, newId, routes", "files, hooks, jobs, newId, publicUrl, routes");
    assert_eq!(changed.matches("publicUrl").count(), 2, "{changed}");
    std::fs::write(app.path().join(DEMO_SERVER), changed).unwrap();
    with_n4(app.path());
    report_of(&run(&mut seed_cli(app.path(), data.path(), "test", &[])));
    let logs = column(&table(&db_of(data.path()), "demo_logs"), "text");
    let urls: Vec<&String> = logs.iter().filter(|text| text.starts_with("url:")).collect();
    assert_eq!(urls, [&format!("url:{PUBLIC_URL}/")], "{logs:?}");
}

/// Q7 (fact B7): the second pool of the run writes to the live database: its `before` hook ran (the stamp), the pool of the
/// server ran the `after` hook and its job (the log row), and the hub sent both changes to the client.
#[tokio::test]
async fn a_second_pool_writes_to_a_live_database() {
    let (app, data) = seeded();
    // The server runs the seed code of its start: the change comes before it.
    with_n4(app.path());
    let server = start_command(&mut serve_command(app.path(), data.path()));
    let mut watch = Watch::connect(&server, &token_of(data.path(), &seed_user_id("ann@example.test"))).await;
    report_of(&run(&mut held_cli(app.path(), data.path(), "test", &[])));
    let n4 = seed_row_id("demo", "test", "n4").unwrap();
    let logged = |watch: &Watch| watch.logs.values().any(|log| log["text"].as_str().is_some_and(|text| text.starts_with("log:fourth:")));
    watch.until(|watch| watch.notes.contains_key(&n4) && logged(watch)).await;
    assert!(watch.notes[&n4]["stamp"].is_i64(), "the before hook ran on the second pool: {}", watch.notes[&n4]);
}

/// P4: a directory with no dev mark needs the flag, and the check is read-only: the database file is as it was. With the
/// flag the run goes, with one `production_seed` line, and the database id and the key are those of before.
#[test]
fn a_production_directory_needs_the_flag() {
    let app = fixture_app();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_command(&mut serve_command(app.path(), data.path())));
    let db = db_of(data.path());
    let (key, id) = (std::fs::read(data.path().join("secret.key")).unwrap(), meta(&db, "database_id"));
    assert!(meta(&db, "dev").is_none(), "a start of serve writes no dev mark");
    let before = std::fs::read(&db).unwrap();

    let refused = run(&mut held_cli(app.path(), data.path(), "test", &[]));
    assert!(!refused.status.success());
    assert!(stderr_of(&refused).contains("production_seed_needed"), "{}", stderr_of(&refused));
    assert_eq!(std::fs::read(&db).unwrap(), before, "a refusal changes no byte");

    let output = run(&mut held_cli(app.path(), data.path(), "test", &["--production-seed"]));
    let report = report_of(&output);
    assert_eq!(report["seeded"], json!(["demo", "extra"]), "{report}");
    let stderr = stderr_of(&output);
    assert_eq!(stderr.lines().filter(|line| line.contains("production_seed")).count(), 1, "{stderr}");
    assert_eq!(column(&table(&db, "users"), "email"), ["ann@example.test"]);
    assert_eq!(meta(&db, "database_id"), id, "the database keeps its id");
    assert_eq!(std::fs::read(data.path().join("secret.key")).unwrap(), key, "the key is the same");
    assert!(meta(&db, "dev").is_none(), "a run on a production directory does not make it a development directory");
}

/// P5: one run at a time. The first op waits (the hidden flag holds it after it took the lock of the run); the second answers
/// `seed_running` at once; when the first is let go it ends `done`.
#[test]
fn one_run_at_a_time() {
    let (app, data) = seeded();
    let (_server, mut stdin, lines) = start_test_server(app.path(), data.path(), &["--test-hold-seed"]);
    let mut first = held_cli(app.path(), data.path(), "test", &[]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    wait_line(&lines, "seed_run_held");
    let second = run(&mut held_cli(app.path(), data.path(), "test", &[]));
    assert!(!second.status.success());
    assert!(stderr_of(&second).contains("seed_running"), "{}", stderr_of(&second));
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    first.stdin.take();
    let output = first.wait_with_output().unwrap();
    let report = report_of(&output);
    assert_eq!((report["run"].as_i64(), report["state"].as_str()), (Some(2), Some("done")), "{report}");
}

/// A second migration of `demo` that the database has not applied.
fn add_pending_migration(app: &Path) {
    let migration =
        "-- ferrobase migration, format 1\n-- up\nUPDATE demo_notes SET title = title;\n-- down\nUPDATE demo_notes SET title = title;\n";
    std::fs::write(app.join("packages/demo/migrations/0002_more.sql"), migration).unwrap();
}

/// P7: a pending migration is refused before any open: the database file is as it was. The twin is P1. The refusal of a
/// dev-marked database names the start of `dev` with the paths of the command (ruling 10 of the plan dev-fixes).
#[test]
fn pending_migrations_are_refused() {
    let (app, data) = seeded();
    add_pending_migration(app.path());
    let db = db_of(data.path());
    let before = std::fs::read(&db).unwrap();
    let refused = run(&mut held_cli(app.path(), data.path(), "test", &[]));
    assert!(!refused.status.success());
    let stderr = stderr_of(&refused);
    assert!(stderr.contains("seed_migrations_pending"), "{stderr}");
    let command = format!("ferrobase dev --app {} --data {}", app.path().display(), data.path().display());
    assert!(stderr.contains(&command), "{stderr}");
    assert!(!stderr.contains("ferrobase serve"), "{stderr}");
    assert_eq!(std::fs::read(&db).unwrap(), before, "a refusal changes no byte");
}

/// The twin of P7 on a database with no dev mark (with `--production-seed`): the refusal names the start of `serve`, which
/// makes the pre-migration backup.
#[test]
fn pending_migrations_of_a_production_database_name_serve() {
    let app = fixture_app();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_command(&mut serve_command(app.path(), data.path())));
    add_pending_migration(app.path());
    let db = db_of(data.path());
    assert!(meta(&db, "dev").is_none(), "a start of serve writes no dev mark");
    let before = std::fs::read(&db).unwrap();
    let refused = run(&mut held_cli(app.path(), data.path(), "test", &["--production-seed"]));
    assert!(!refused.status.success());
    let stderr = stderr_of(&refused);
    assert!(stderr.contains("seed_migrations_pending"), "{stderr}");
    let command = format!("ferrobase serve --app {} --data {}", app.path().display(), data.path().display());
    assert!(stderr.contains(&command), "{stderr}");
    assert!(!stderr.contains("ferrobase dev"), "{stderr}");
    assert_eq!(std::fs::read(&db).unwrap(), before, "a refusal changes no byte");
}

/// M4 of the review of Task 13: a seed run on a data directory whose app lost a package is refused with
/// `package_removed`, and its hint names no flag of `serve` (`ferrobase seed` has none).
#[test]
fn a_lost_package_refuses_the_seed_with_a_seed_hint() {
    let (app, data) = seeded();
    std::fs::remove_dir_all(app.path().join("packages/extra")).unwrap();
    let refused = run(&mut held_cli(app.path(), data.path(), "test", &[]));
    assert!(!refused.status.success());
    let stderr = stderr_of(&refused);
    assert!(stderr.contains("package_removed") && stderr.contains("extra"), "{stderr}");
    assert!(!stderr.contains("--allow-"), "the hint of a seed run names no flag of serve: {stderr}");
    assert!(stderr.contains("a seed run changes no package"), "{stderr}");
}

/// P8: after a reload the op is held; a new start of the same directory gives `done`.
#[test]
fn a_reload_holds_the_seed_op() {
    let (app, data) = seeded();
    let (server, _stdin, lines) = start_test_server(app.path(), data.path(), &[]);
    let path = app.path().join(DEMO_SERVER);
    let code = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{code}\n// a change of the reload test\n")).unwrap();
    let pid = nix::unistd::Pid::from_raw(i32::try_from(server.child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGHUP).unwrap();
    wait_line(&lines, "reloaded");
    let refused = run(&mut held_cli(app.path(), data.path(), "test", &[]));
    assert!(!refused.status.success());
    assert!(stderr_of(&refused).contains("seed_reload_pending"), "{}", stderr_of(&refused));
    drop(server);

    let (_again, _stdin, _lines) = start_test_server(app.path(), data.path(), &[]);
    let report = report_of(&run(&mut held_cli(app.path(), data.path(), "test", &[])));
    assert_eq!(report["state"], "done", "{report}");
}

/// P6: a seed that fails on a new directory leaves the directory with no database and no scratch directory.
#[test]
fn a_failed_new_directory_stays_empty() {
    let app = fixture_app();
    std::fs::write(app.path().join(EXTRA_SEED), "export default async () => { throw new Error('broken seed') }\n").unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let output = run(&mut held_cli(app.path(), data.path(), "test", &[]));
    assert!(!output.status.success());
    assert!(stderr_of(&output).contains("seed_failed"), "{}", stderr_of(&output));
    assert!(!data.path().join("db").exists(), "no database");
    assert!(!data.path().join("seed-run").exists(), "no scratch directory");
}

/// The fixture `before` hook of `demo/notes` with a loop of 2,000,000 steps: its CPU time is far above a record limit of
/// 1 ms on any machine (a forced slow hook, as a slow CPU clock under load makes it).
fn with_slow_before_hook(app: &Path) {
    let server = std::fs::read_to_string(app.join(DEMO_SERVER)).unwrap();
    let stamp = "    record.stamp = Date.now()\n";
    let slow = "    let sum = 0\n    for (let step = 0; step < 2_000_000; step++) sum += step\n    record.stamp = Date.now() + (sum < 0 ? 1 : 0)\n";
    assert!(server.contains(stamp));
    std::fs::write(app.join(DEMO_SERVER), server.replace(stamp, slow)).unwrap();
}

/// The record limit of 1 ms, through the environment of the process.
const RECORD_LIMIT_1_MS: (&str, &str) = ("FERROBASE_SERVER_CODE_HOOK_LIMIT_MS", "1");

/// The seam of the seed harnesses (g105 Task 9): with no seam, a hook past its record limit fails the seed
/// (`hook_timeout`); with `--test-held-limits`, no hook limit comes by the clock, on a fresh run and on an in-place run, so
/// that a test that is not about time does not depend on the speed of the machine.
#[test]
fn held_limits_hold_the_hook_limits_of_a_seed() {
    let app = fixture_app();
    with_slow_before_hook(app.path());
    let data = ferrobase_testlog::private_tempdir();
    let output = run(seed_cli(app.path(), data.path(), "test", &[]).env(RECORD_LIMIT_1_MS.0, RECORD_LIMIT_1_MS.1));
    assert!(!output.status.success(), "the slow hook passed its record limit: {}", stderr_of(&output));
    assert!(stderr_of(&output).contains("hook_timeout"), "{}", stderr_of(&output));

    let held = || {
        let mut command = seed_cli(app.path(), data.path(), "test", &["--test-held-limits"]);
        command.env(RECORD_LIMIT_1_MS.0, RECORD_LIMIT_1_MS.1);
        command
    };
    let fresh = report_of(&run(&mut held()));
    assert_eq!((fresh["run"].as_i64(), fresh["state"].as_str()), (Some(1), Some("done")), "{fresh}");
    let in_place = report_of(&run(&mut held()));
    assert_eq!((in_place["run"].as_i64(), in_place["state"].as_str()), (Some(2), Some("done")), "{in_place}");
}

/// With no public URL the run stops with a message that names the setting and the ways that `seed` can get it. `seed` has
/// no `--public-url` flag, so the message does not tell the operator to give one. The twin is `seed_a_new_data_directory`
/// (the variable gives it).
#[test]
fn no_public_url_names_the_setting() {
    let app = fixture_app();
    let data = ferrobase_testlog::private_tempdir();
    let output = run(held_cli(app.path(), data.path(), "test", &[]).env_remove("FERROBASE_HTTP_PUBLIC_URL"));
    assert_eq!(output.status.code(), Some(1));
    let stderr = stderr_of(&output);
    for part in ["http.publicUrl", "FERROBASE_HTTP_PUBLIC_URL", "[http]"] {
        assert!(stderr.contains(part), "{part}: {stderr}");
    }
    assert!(!stderr.contains("give --public-url"), "{stderr}");
}

/// P9: a master key in the environment is the key of the new directory: no key file, and a server with the same key starts.
/// The twin: with no key in the environment the directory has a key file (0600).
#[test]
fn a_new_directory_keeps_its_env_key() {
    let app = fixture_app();
    let key = data_encoding::BASE64URL_NOPAD.encode(&[7_u8; 32]);
    let data = ferrobase_testlog::private_tempdir();
    report_of(&run(held_cli(app.path(), data.path(), "test", &[]).env(SECRET_KEY_ENV, &key)));
    assert!(!data.path().join("secret.key").exists(), "the key is in the environment only");
    let server = start_command(serve_command(app.path(), data.path()).env(SECRET_KEY_ENV, &key));
    assert_eq!(sign_in_status(&server, "ann@example.test", SEED_PASSWORD), 200);
    drop(server);

    let plain = ferrobase_testlog::private_tempdir();
    report_of(&run(&mut held_cli(app.path(), plain.path(), "test", &[])));
    let mode = std::fs::metadata(plain.path().join("secret.key")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

/// A data directory that a restore left cut in the middle of its switch: the marker, the restored key and a restored file,
/// and no database.
fn cut_restore_directory() -> tempfile::TempDir {
    let data = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(data.path().join("restore")).unwrap();
    std::fs::write(data.path().join("restore/switching"), "set1\nreplace=false\nfrom=target\n").unwrap();
    std::fs::write(data.path().join("secret.key"), "restored key").unwrap();
    std::fs::create_dir_all(data.path().join("files")).unwrap();
    std::fs::write(data.path().join("files/keep"), "restored file").unwrap();
    data
}

/// A directory with a cut restore is refused before any removal: the restored key and files stay, and no database is made.
#[test]
fn a_cut_restore_is_refused_before_any_removal() {
    let app = fixture_app();
    let data = cut_restore_directory();
    let refused = run(&mut held_cli(app.path(), data.path(), "test", &[]));
    assert!(!refused.status.success(), "{}", stderr_of(&refused));
    assert!(stderr_of(&refused).contains("cut in the middle"), "{}", stderr_of(&refused));
    assert_eq!(std::fs::read_to_string(data.path().join("secret.key")).unwrap(), "restored key");
    assert_eq!(std::fs::read_to_string(data.path().join("files/keep")).unwrap(), "restored file");
    assert!(!data.path().join("db").exists(), "no database");
    assert!(!data.path().join("seed-run").exists(), "no scratch directory");
}

/// A setting that the run refuses stops it before any removal: the key and the files of a directory with no database stay.
#[test]
fn a_bad_setting_is_refused_before_any_removal() {
    let app = fixture_app();
    let data = ferrobase_testlog::private_tempdir();
    std::fs::write(data.path().join("secret.key"), "a key").unwrap();
    std::fs::create_dir_all(data.path().join("files")).unwrap();
    std::fs::write(data.path().join("files/keep"), "a file").unwrap();
    let refused = run(&mut held_cli(app.path(), data.path(), "Bad_Name", &[]));
    assert!(!refused.status.success(), "{}", stderr_of(&refused));
    assert!(stderr_of(&refused).contains("seed_env_name"), "{}", stderr_of(&refused));
    assert_eq!(std::fs::read_to_string(data.path().join("secret.key")).ok().as_deref(), Some("a key"));
    assert_eq!(std::fs::read_to_string(data.path().join("files/keep")).ok().as_deref(), Some("a file"));
}

/// P4 through the op: a server on a directory that no development run marked refuses the seed without the flag, and runs it
/// with the flag.
#[test]
fn the_op_needs_the_production_flag() {
    let app = fixture_app();
    let data = ferrobase_testlog::private_tempdir();
    let _server = start_command(&mut serve_command(app.path(), data.path()));
    let refused = run(&mut held_cli(app.path(), data.path(), "test", &[]));
    assert!(!refused.status.success());
    assert!(stderr_of(&refused).contains("production_seed_needed"), "{}", stderr_of(&refused));
    assert!(table(&db_of(data.path()), "users").is_empty(), "a refusal seeds nothing");
    let report = report_of(&run(&mut held_cli(app.path(), data.path(), "test", &["--production-seed"])));
    assert_eq!(report["state"], "done", "{report}");
    assert_eq!(column(&table(&db_of(data.path()), "users"), "email"), ["ann@example.test"]);
}

/// Through the socket the app of the command must be the app of the server: another app is refused, and nothing is seeded.
#[test]
fn the_op_refuses_another_app() {
    let (app, data) = seeded();
    let _server = start_command(&mut serve_command(app.path(), data.path()));
    let other = fixture_app();
    let before = dump(&db_of(data.path()));
    let refused = run(&mut held_cli(other.path(), data.path(), "test", &[]));
    assert!(!refused.status.success());
    assert!(stderr_of(&refused).contains("seed_app_mismatch"), "{}", stderr_of(&refused));
    assert_eq!(dump(&db_of(data.path())), before, "a refusal seeds nothing");
}

/// A reload while a run holds the one-run mutex (ruling 50 of plan 4c): the reload waits for the run, so the run goes on
/// with the code of its start and ends `done` (a reload in the middle of it would end it with `seed_reload_pending`). The
/// reload runs after it, and the next run is refused with `seed_reload_pending`: the code now serves from a newer build
/// than the inputs of a seed.
#[test]
fn a_reload_during_a_run_waits_for_the_run() {
    let (app, data) = seeded();
    let (server, mut stdin, lines) = start_test_server(app.path(), data.path(), &["--test-hold-seed"]);
    let mut first = held_cli(app.path(), data.path(), "test", &[]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    wait_line(&lines, "seed_run_held");
    let path = app.path().join(DEMO_SERVER);
    let code = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{code}\n// a change during the run\n")).unwrap();
    let pid = nix::unistd::Pid::from_raw(i32::try_from(server.child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGHUP).unwrap();
    wait_line(&lines, "reload_requested");
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    first.stdin.take();
    let output = first.wait_with_output().unwrap();
    let report = report_of(&output);
    assert_eq!(report["state"], "done", "the reload waited for the run: {report}");
    wait_line(&lines, "reloaded");
    let refused = run(&mut held_cli(app.path(), data.path(), "test", &[]));
    assert!(!refused.status.success());
    assert!(stderr_of(&refused).contains("seed_reload_pending"), "{}", stderr_of(&refused));
}

/// Each input of `seed.clock` of `ferrobase seed` (it has no `--set`): the process env, `<data>/.env`, `<data>/ferrobase.toml`
/// and `ferrobase.seed.clock` of the app's `package.json`. A day starts the seed clock at its UTC noon.
mod clock_inputs {
    use super::*;
    use common::seed::{CLOCK_DAY, CLOCK_DAY_NOON_MS, assert_notes_start_at, set_package_clock, write_private};

    /// `ferrobase seed` on a new data directory, with more variables in its environment; the run must succeed.
    fn seed_with(app: &Path, data: &Path, env: &[(&str, &str)]) {
        let mut command = held_cli(app, data, "test", &[]);
        command.envs(env.iter().copied());
        report_of(&run(&mut command));
    }

    #[test]
    fn the_env() {
        let (app, data) = (fixture_app(), ferrobase_testlog::private_tempdir());
        seed_with(app.path(), data.path(), &[("FERROBASE_SEED_CLOCK", CLOCK_DAY)]);
        assert_notes_start_at(data.path(), CLOCK_DAY_NOON_MS);
    }

    #[test]
    fn the_env_file() {
        let (app, data) = (fixture_app(), ferrobase_testlog::private_tempdir());
        write_private(&data.path().join(".env"), &format!("FERROBASE_SEED_CLOCK={CLOCK_DAY}\n"));
        seed_with(app.path(), data.path(), &[]);
        assert_notes_start_at(data.path(), CLOCK_DAY_NOON_MS);
    }

    #[test]
    fn the_config_file() {
        let (app, data) = (fixture_app(), ferrobase_testlog::private_tempdir());
        write_private(&data.path().join("ferrobase.toml"), &format!("[seed]\nclock = \"{CLOCK_DAY}\"\n"));
        seed_with(app.path(), data.path(), &[]);
        assert_notes_start_at(data.path(), CLOCK_DAY_NOON_MS);
    }

    #[test]
    fn the_package_json() {
        let (app, data) = (fixture_app(), ferrobase_testlog::private_tempdir());
        set_package_clock(app.path(), CLOCK_DAY);
        seed_with(app.path(), data.path(), &[]);
        assert_notes_start_at(data.path(), CLOCK_DAY_NOON_MS);
    }

    /// The order of the README: the env wins over `.env`, `.env` over the configuration file, and the file over
    /// `package.json`. Each step drops the input that won the step before it.
    #[test]
    fn the_order() {
        let day = |n: i64| format!("2026-03-{n}");
        let noon = |n: i64| CLOCK_DAY_NOON_MS + (n - 15) * 86_400_000;
        let app = fixture_app();
        set_package_clock(app.path(), &day(18));
        let files = |data: &Path, with_env_file: bool| {
            if with_env_file {
                write_private(&data.join(".env"), &format!("FERROBASE_SEED_CLOCK={}\n", day(16)));
            }
            write_private(&data.join("ferrobase.toml"), &format!("[seed]\nclock = \"{}\"\n", day(17)));
        };
        let data = ferrobase_testlog::private_tempdir();
        files(data.path(), true);
        seed_with(app.path(), data.path(), &[("FERROBASE_SEED_CLOCK", &day(15))]);
        assert_notes_start_at(data.path(), noon(15));
        let data = ferrobase_testlog::private_tempdir();
        files(data.path(), true);
        seed_with(app.path(), data.path(), &[]);
        assert_notes_start_at(data.path(), noon(16));
        let data = ferrobase_testlog::private_tempdir();
        files(data.path(), false);
        seed_with(app.path(), data.path(), &[]);
        assert_notes_start_at(data.path(), noon(17));
        let data = ferrobase_testlog::private_tempdir();
        seed_with(app.path(), data.path(), &[]);
        assert_notes_start_at(data.path(), noon(18));
    }
}

/// The seed dates of `n1` (plan seed dates, Task 4) through `ferrobase seed`.
mod dates {
    use super::*;
    use common::seed::{DUE_APRIL_2_MINUS_300, DUE_APRIL_2_PLUS_60, DUE_MARCH_15_PLUS_60, dates_of, with_seed_clock};

    /// The direct path, fresh and then in place, takes the clock and the offset of its own environment (ruling 15). Then,
    /// while a server holds the directory, the command goes through the op `seed.run`, which takes the clock and the offset
    /// of the server's start, not of the command's environment (ruling 19).
    #[test]
    fn the_op_takes_the_clock_of_the_server() {
        let app = fixture_app();
        let data = ferrobase_testlog::private_tempdir();
        let db = db_of(data.path());
        report_of(&run(with_seed_clock(&mut held_cli(app.path(), data.path(), "test", &[]), "2026-03-15", "60")));
        let (due, start, anchor, first) = dates_of(&db);
        assert_eq!((due, start.as_str(), anchor.as_str()), (DUE_MARCH_15_PLUS_60, "2025-12-01", "2026-03-15"));

        // The direct run in place, on the seeded directory, with the later day of its own environment.
        let report = report_of(&run(with_seed_clock(&mut held_cli(app.path(), data.path(), "test", &[]), "2026-04-02", "60")));
        assert_eq!((report["run"].as_i64(), report["state"].as_str()), (Some(2), Some("done")), "{report}");
        let (due, start, anchor, in_place) = dates_of(&db);
        // Three months before April 2026 is January 2026, day 1.
        assert_eq!((due, start.as_str(), anchor.as_str()), (DUE_APRIL_2_PLUS_60, "2026-01-01", "2026-04-02"), "the direct run in place");
        assert!(in_place > first, "a new version: {first} then {in_place}");

        let _server = start_command(with_seed_clock(&mut serve_command(app.path(), data.path()), "2026-04-02", "-300"));
        let report = report_of(&run(with_seed_clock(&mut held_cli(app.path(), data.path(), "test", &[]), "2026-03-15", "60")));
        assert_eq!((report["run"].as_i64(), report["state"].as_str()), (Some(3), Some("done")), "{report}");
        let (due, start, anchor, second) = dates_of(&db);
        // Three months before April 2026 is January 2026, day 1.
        assert_eq!((due, start.as_str(), anchor.as_str()), (DUE_APRIL_2_MINUS_300, "2026-01-01", "2026-04-02"), "the clock of the server");
        assert!(second > in_place, "a new version: {in_place} then {second}");
    }
}
