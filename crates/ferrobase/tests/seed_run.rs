//! The seed run in the binary (plan 4d, Task 6): `ferrobase-test seed-run` makes a fresh database or seeds the database of a
//! directory in place. The fixture `tests/fixtures/seed` has the packages `demo` and `extra`. No test sleeps or bounds a
//! time; a process that does not end fails at the hang guard of `common::seed::run`.
use crate::common;

use std::path::Path;

use common::seed::{column, db_of, dump, fixture_app, meta, report_of, run, seed_command, stderr_of, table};
use ferrobase_data::seed::{SEED_EPOCH_MS, seed_row_id, seed_user_id};
use serde_json::json;

const DEMO_SERVER: &str = "packages/demo/server/index.ts";
const EXTRA_SEED: &str = "packages/extra/seed.ts";

/// A fresh run of the fixture `app` into `dir`, with the environment `env`.
fn fresh(app: &Path, dir: &Path, env: &str) -> std::process::Output {
    run(&mut seed_command(app, dir, env, &[]))
}

/// The `seed_ran` lines of a log, in order.
fn seed_ran(text: &str) -> Vec<&str> {
    text.lines().filter(|line| line.contains("seed_ran")).collect()
}

/// R1: two fresh runs of one fixture give equal dumps, and the dump holds what the seeds wrote.
#[test]
fn two_fresh_runs_give_equal_dumps() {
    let app = fixture_app();
    let (one, two) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let report = report_of(&fresh(app.path(), one.path(), "test"));
    assert_eq!(report["seeded"], json!(["demo", "extra"]), "{report}");
    assert_eq!(report["state"], "done", "{report}");
    assert_eq!(report["run"], 1, "{report}");
    let again = report_of(&fresh(app.path(), two.path(), "test"));
    assert_eq!(report, again, "the report is the same");
    let (first, second) = (dump(&db_of(one.path())), dump(&db_of(two.path())));
    assert!(!first.is_empty());
    assert_eq!(first, second, "the dumps of two runs are equal");

    let db = db_of(one.path());
    let users = table(&db, "users");
    assert_eq!(column(&users, "id"), [seed_user_id("ann@example.test")]);
    let notes = table(&db, "demo_notes");
    let mut want = vec![
        seed_row_id("demo", "test", "n1").unwrap(),
        seed_row_id("demo", "test", "n2").unwrap(),
        seed_row_id("extra", "test", "e1").unwrap(),
    ];
    want.sort();
    assert_eq!(column(&notes, "id"), want);
    for note in &notes {
        let stamp = note["stamp"].as_i64().unwrap();
        assert!((SEED_EPOCH_MS..=SEED_EPOCH_MS + 1000).contains(&stamp), "{note:?}");
    }
    let titles: Vec<String> = column(&notes, "title");
    assert!(titles.contains(&"second".to_string()), "the asset is the title of n2: {titles:?}");
    let logs = table(&db, "demo_logs");
    assert_eq!(logs.len(), 3);
    assert!(logs.iter().all(|log| log["file"].is_string()), "{logs:?}");
    assert!(table(&db, "_jobs").is_empty(), "each job ended");
    assert_eq!(table(&db, "_seeded").len(), 5, "3 notes, and the user that demo and extra marked");
    assert_eq!(meta(&db, "dev"), Some(1));
    let runs = table(&db, "_seed_runs");
    assert_eq!((runs[0]["env"].as_str(), runs[0]["run"].as_i64(), runs[0]["state"].as_str()), (Some("test"), Some(1), Some("done")));
}

/// R2: the seeds run in the order of the peers, not of the names.
#[test]
fn the_order_follows_the_peers() {
    let app = fixture_app();
    let dir = ferrobase_testlog::private_tempdir();
    let stderr = stderr_of(&fresh(app.path(), dir.path(), "test"));
    let ran = seed_ran(&stderr);
    assert_eq!(ran.len(), 2, "{stderr}");
    assert!(ran[0].contains("package=demo") && ran[1].contains("package=extra"), "{stderr}");

    let renamed = fixture_app();
    std::fs::rename(renamed.path().join("packages/extra"), renamed.path().join("packages/aextra")).unwrap();
    let manifest = renamed.path().join("packages/aextra/manifest.ts");
    std::fs::write(&manifest, std::fs::read_to_string(&manifest).unwrap().replace("name: 'extra'", "name: 'aextra'")).unwrap();
    let other = ferrobase_testlog::private_tempdir();
    let stderr = stderr_of(&fresh(renamed.path(), other.path(), "test"));
    let ran = seed_ran(&stderr);
    assert_eq!(ran.len(), 2, "{stderr}");
    assert!(ran[0].contains("package=demo") && ran[1].contains("package=aextra"), "{stderr}");
}

/// R3: a seed that throws stops the run with the package, the message and the file.
#[test]
fn a_seed_that_throws() {
    let app = fixture_app();
    std::fs::write(app.path().join(EXTRA_SEED), "export default async () => { throw new Error('broken seed') }\n").unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let output = fresh(app.path(), dir.path(), "test");
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    for needle in ["seed_failed", "extra", "broken seed", "packages/extra/seed.ts"] {
        assert!(stderr.contains(needle), "{needle}: {stderr}");
    }
    assert!(!stderr.contains("seed_done"), "{stderr}");
    let runs = table(&db_of(dir.path()), "_seed_runs");
    assert_eq!(runs[0]["state"], "failed", "{runs:?}");
}

/// R4: a job that fails at its last attempt fails the run and names the job. The twin is R1.
#[test]
fn a_job_that_fails() {
    let app = fixture_app();
    let server = "import { hooks, jobs } from 'ferrobase:server'\n\
        hooks.after('demo/notes', 'create', async ({ record }) => { await jobs.enqueue('log', { title: record.title }) })\n\
        jobs.define('log', async () => { throw new Error('job broken') }, { attempts: 1 })\n";
    std::fs::write(app.path().join(DEMO_SERVER), server).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let output = fresh(app.path(), dir.path(), "test");
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    assert!(stderr.contains("seed_job_failed") && stderr.contains("demo/log"), "{stderr}");
    let jobs = table(&db_of(dir.path()), "_jobs");
    assert!(jobs.iter().all(|job| job["state"] == "failed" && job["attempts"] == 1), "{jobs:?}");
}

/// R5: `seed.clock = today` starts `Date` at UTC noon of the day of the system; the ids do not change.
#[test]
fn today_dates() {
    let app = fixture_app();
    let (fixed, today) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    report_of(&fresh(app.path(), fixed.path(), "test"));
    let mut command = seed_command(app.path(), today.path(), "test", &["--test-system-now-ms", "1799000123456"]);
    command.env("FERROBASE_SEED_CLOCK", "today");
    report_of(&run(&mut command));
    let notes = table(&db_of(today.path()), "demo_notes");
    for note in &notes {
        let stamp = note["stamp"].as_i64().unwrap();
        assert!((1_798_977_600_000..=1_798_977_601_000).contains(&stamp), "{note:?}");
    }
    assert_eq!(column(&notes, "id"), column(&table(&db_of(fixed.path()), "demo_notes"), "id"));
    assert_eq!(column(&table(&db_of(today.path()), "users"), "id"), column(&table(&db_of(fixed.path()), "users"), "id"));
}

/// R11: a timer in a job of a fresh run moves the seed clock and ends the run; the text of each log is the same at each run.
#[test]
fn timers_in_a_fresh_run() {
    let app = fixture_app();
    let text = std::fs::read_to_string(app.path().join(DEMO_SERVER)).unwrap();
    let server = text.replace("    const stored", "    await new Promise((resolve) => setTimeout(resolve, 60000))\n    const stored");
    assert_ne!(text, server, "the job awaits a timer");
    std::fs::write(app.path().join(DEMO_SERVER), server).unwrap();
    let (one, two) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let report = report_of(&fresh(app.path(), one.path(), "test"));
    assert_eq!(report["state"], "done", "{report}");
    report_of(&fresh(app.path(), two.path(), "test"));
    let (first, second) = (table(&db_of(one.path()), "demo_logs"), table(&db_of(two.path()), "demo_logs"));
    assert_eq!(first.len(), 3);
    assert_eq!(column(&first, "text"), column(&second, "text"));
}

const DEMO_SEED: &str = "packages/demo/seed.ts";

/// Q4 (fact B4): the password of the fixture seeds passes the rules of `user_create`, and `password` does not. The run of R1
/// verifies it in the other direction: a second run sets no password (R10), so `Hasher::verify` accepts the stored hash.
#[test]
fn the_spec_seed_password_passes_the_rules() {
    let dir = ferrobase_testlog::private_tempdir();
    let args = ["create-user", "--email", "ann@example.test", "--role", "member", "--password-stdin"];
    let weak = common::auth_json(dir.path(), &args, "password\n");
    assert_eq!(weak["error"]["code"], "weak_password", "{weak}");
    let good = common::auth_json(dir.path(), &args, "seed-password\n");
    assert_eq!(good["ok"], true, "{good}");
}

/// The fixture after a fresh run, with the roles `owner` (the first role), `member` and `guest` for the next runs: the
/// default first role is the first of `auth.roles`, and a demo user cannot have it.
fn seeded_with_guests() -> (tempfile::TempDir, tempfile::TempDir) {
    let (app, dir) = seeded();
    common::seed::write_private(&dir.path().join("ferrobase.toml"), "[auth]\nroles = [\"owner\", \"member\", \"guest\"]\n");
    (app, dir)
}

/// The text of a seed of the package `demo` that runs each call of `calls` (a `ctx.users.create` argument) and records
/// `c:ok` or `c:` with the code and the message of the refusal ([`report_lines`] finds the note by its `:`).
fn demo_creating_seed(calls: &[&str]) -> String {
    let lines: String = calls
        .iter()
        .map(|call| {
            format!(
                "    try {{ await ctx.users.create({call}); out.push('c:ok') }} catch (error) {{ const e = error as {{ code?: string, message?: string }}; out.push('c:' + String(e.code) + ' ' + String(e.message)) }}\n"
            )
        })
        .collect();
    format!(
        "import {{ defineSeed }} from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {{\n\
            const out: string[] = []\n\
        {lines}    await ctx.put('demo/notes', {{ id: ctx.id('r'), title: out.join('\\n') }})\n\
        }})\n"
    )
}

/// The `user.demo_set` events, as (user, actor, package).
fn demo_set_events(db: &Path) -> Vec<(String, String, String)> {
    table(db, "_auth_events")
        .into_iter()
        .filter(|row| row["event"] == "user.demo_set")
        .map(|row| {
            let detail: serde_json::Value = serde_json::from_str(row["detail"].as_str().unwrap()).unwrap();
            let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
            (text(&row["user"]), text(&row["actor"]), text(&detail["package"]))
        })
        .collect()
}

/// The package-sessions design, R10: `ctx.users.create({..., demo: true})` marks the user with the seed's own package;
/// a `demo` that is not a boolean is `invalid_request`. One event `user.demo_set`, with the actor `system`.
#[test]
fn a_seed_marks_its_own_package() {
    let (app, dir) = seeded_with_guests();
    let db = db_of(dir.path());
    let seed = demo_creating_seed(&[
        "{ email: 'gus@example.test', role: 'guest', password: 'seed-password', demo: true }",
        "{ email: 'oz@example.test', role: 'guest', password: 'seed-password', demo: 'other' }",
    ]);
    std::fs::write(app.path().join(DEMO_SEED), seed).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    let lines = report_lines(&db);
    assert_eq!(lines[0], "c:ok", "{lines:?}");
    assert!(lines[1].starts_with("c:invalid_request ") && lines[1].contains("demo is true or false"), "{lines:?}");
    let gus = seed_user_id("gus@example.test");
    assert_eq!(row(&db, "users", &gus).unwrap()["demo_package"], "demo");
    assert!(row(&db, "users", &seed_user_id("oz@example.test")).is_none(), "the refused user is not made");
    assert_eq!(demo_set_events(&db), [(gus.clone(), "system".to_string(), "demo".to_string())]);
    // A rerun changes nothing: no second event.
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(demo_set_events(&db).len(), 1, "a rerun writes no event");
}

/// The package-sessions design, R10 (controller ruling): with `demo: true` a seed may give no password. The user has no
/// password and the mark `package_made_at`, so it is not a pending invite: `create-user --invite` with its values gives
/// no invite token. With no `demo`, the password is still required (`invalid_request`).
#[test]
fn a_demo_seed_user_needs_no_password() {
    let (app, dir) = seeded_with_guests();
    let db = db_of(dir.path());
    let seed = demo_creating_seed(&[
        "{ email: 'gus@example.test', role: 'guest', name: 'Gus', demo: true }",
        "{ email: 'oz@example.test', role: 'guest', name: 'Oz' }",
    ]);
    std::fs::write(app.path().join(DEMO_SEED), seed).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    let lines = report_lines(&db);
    assert_eq!(lines[0], "c:ok", "{lines:?}");
    assert!(lines[1].starts_with("c:invalid_request "), "{lines:?}");
    let gus = seed_user_id("gus@example.test");
    assert_eq!(row(&db, "users", &gus).unwrap()["demo_package"], "demo");
    let credentials = table(&db, "_credentials").into_iter().find(|row| row["user"] == gus.as_str()).unwrap();
    assert!(credentials["password"].is_null(), "{credentials:?}");
    assert!(credentials["package_made_at"].as_i64().is_some(), "{credentials:?}");
    assert!(row(&db, "users", &seed_user_id("oz@example.test")).is_none());
    assert_eq!(demo_set_events(&db).len(), 1);
    let again = common::auth_json(
        dir.path(),
        &["create-user", "--id", &gus, "--email", "gus@example.test", "--name", "Gus", "--role", "guest", "--invite"],
        "",
    );
    assert_eq!((again["ok"].as_bool(), again["result"]["created"].as_bool()), (Some(true), Some(false)), "{again}");
    assert!(again["result"].get("invite").is_none(), "an active user gets no invite token: {again}");
    // A rerun of the seed keeps the user as it is: no password, no second event.
    report_of(&in_place(app.path(), dir.path(), "test"));
    let credentials = table(&db, "_credentials").into_iter().find(|row| row["user"] == gus.as_str()).unwrap();
    assert!(credentials["password"].is_null(), "{credentials:?}");
    assert_eq!(demo_set_events(&db).len(), 1, "a rerun writes no event");
}

/// The `user.demo_cleared` events, as (user, actor, package).
fn demo_cleared_events(db: &Path) -> Vec<(String, String, String)> {
    table(db, "_auth_events")
        .into_iter()
        .filter(|row| row["event"] == "user.demo_cleared")
        .map(|row| {
            let detail: serde_json::Value = serde_json::from_str(row["detail"].as_str().unwrap()).unwrap();
            let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
            (text(&row["user"]), text(&row["actor"]), text(&detail["package"]))
        })
        .collect()
}

/// Fix round 1, item 1 (ruling): a seed rerun with no `demo` clears the marker of its own package, with one
/// `user.demo_cleared` of the actor `system`; the marker of another package stays. Fix round 2, item 1: the clear comes
/// before the reset of the values, so the same rerun can give the user the first role.
#[test]
fn a_seed_rerun_without_demo_clears_its_own_marker() {
    let (app, dir) = seeded_with_guests();
    let db = db_of(dir.path());
    let first = demo_creating_seed(&[
        "{ email: 'gus@example.test', role: 'guest', password: 'seed-password', demo: true }",
        "{ email: 'ivy@example.test', role: 'guest', password: 'seed-password' }",
    ]);
    std::fs::write(app.path().join(DEMO_SEED), first).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    let (gus, ivy) = (seed_user_id("gus@example.test"), seed_user_id("ivy@example.test"));
    let other = common::auth_json(dir.path(), &["set-demo", "--user", &ivy, "--package", "other"], "");
    assert_eq!(other["ok"], true, "{other}");

    let second = demo_creating_seed(&[
        "{ email: 'gus@example.test', role: 'owner', password: 'seed-password' }",
        "{ email: 'ivy@example.test', role: 'guest', password: 'seed-password' }",
    ]);
    std::fs::write(app.path().join(DEMO_SEED), second).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report_lines(&db), ["c:ok", "c:ok"]);
    let gus_row = row(&db, "users", &gus).unwrap();
    assert!(gus_row["demo_package"].is_null(), "the own marker goes");
    assert_eq!(gus_row["role"], "owner", "the same rerun gives the first role");
    assert_eq!(row(&db, "users", &ivy).unwrap()["demo_package"], "other", "the marker of another package stays");
    assert_eq!(demo_cleared_events(&db), [(gus.clone(), "system".to_string(), "demo".to_string())]);
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(demo_cleared_events(&db).len(), 1, "a rerun with no marker writes no event");
}

/// A seed run loads the server code under `serverCode.loadedMemoryMaxMb` of its layers (G148).
#[test]
fn a_seed_run_loads_under_the_loaded_memory_max_of_its_layers() {
    let app = fixture_app();
    crate::common::keep_80_mib_at_load(&app.path().join(DEMO_SERVER));
    let dir = ferrobase_testlog::private_tempdir();
    let mut command = seed_command(app.path(), dir.path(), "test", &[]);
    report_of(&run(command.env("FERROBASE_SERVER_CODE_LOADED_MEMORY_MAX_MB", "128")));
}

/// The pool of a fresh run and the pool of an in-place run each have a public URL (the fixed one of this command): a
/// `before` hook of the seeded notes writes `publicUrl()` into the title.
#[test]
fn a_seed_pool_has_the_public_url() {
    let app = fixture_app();
    let server = std::fs::read_to_string(app.path().join(DEMO_SERVER)).unwrap();
    let changed = server
        .replace("record.stamp = Date.now()", "record.stamp = Date.now()\n    record.title = `url:${publicUrl()}`")
        .replace("files, hooks, jobs, newId, routes", "files, hooks, jobs, newId, publicUrl, routes");
    assert_eq!(changed.matches("publicUrl").count(), 2, "{changed}");
    std::fs::write(app.path().join(DEMO_SERVER), changed).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let want = "url:http://127.0.0.1:1/";

    report_of(&fresh(app.path(), dir.path(), "test"));
    let titles = column(&table(&db_of(dir.path()), "demo_notes"), "title");
    assert_eq!(titles, [want; 3], "the fresh run");

    // A new note, so that the in-place run creates a row.
    let seed = std::fs::read_to_string(app.path().join(EXTRA_SEED)).unwrap();
    let put = "    await ctx.put('demo/notes', { id: ctx.id('e1'), title: 'extra', owner: ann.id })\n";
    assert!(seed.contains(put));
    std::fs::write(app.path().join(EXTRA_SEED), seed.replace(put, &format!("{put}{}", put.replace("'e1'", "'e2'")))).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    let added = row(&db_of(dir.path()), "demo_notes", &seed_row_id("extra", "test", "e2").unwrap()).unwrap();
    assert_eq!(added["title"], json!(want), "the in-place run");
}

/// An in-place run of `app` on the database of `dir`.
fn in_place(app: &Path, dir: &Path, env: &str) -> std::process::Output {
    run(&mut seed_command(app, dir, env, &["--in-place"]))
}

/// The first row of `table` whose `id` is `id`.
fn row(db: &Path, name: &str, id: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    table(db, name).into_iter().find(|row| row["id"] == id)
}

/// A fresh run of the fixture, and the data directory of it.
fn seeded() -> (tempfile::TempDir, tempfile::TempDir) {
    let app = fixture_app();
    let dir = ferrobase_testlog::private_tempdir();
    report_of(&fresh(app.path(), dir.path(), "test"));
    (app, dir)
}

/// An in-place run starts its backend with the default settings, and its seed pool uses the operator's server-code
/// settings: so it logs no `server_code_settings` event (and no `fetch_allow_cidr_sensitive` warn) of the backend's
/// defaults, which would name values that the run does not use. Only a backend start of `dev` logs them (g105 Task 9).
#[test]
fn an_in_place_run_logs_no_settings_of_server_code() {
    let (app, dir) = seeded();
    let output = in_place(app.path(), dir.path(), "test");
    let stderr = stderr_of(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("database open"), "the run logs its start at info: {stderr}");
    for event in ["server_code_settings", "fetch_allow_cidr_sensitive"] {
        assert!(!stderr.contains(event), "the run logged {event}: {stderr}");
    }
}

/// R6: an in-place run sets back the rows that it seeded and the seeded user, deletes the row that it no longer seeds, and
/// leaves a note of a user. The visitor's edits are static writes to the file while no backend runs: the run is what is
/// tested, and a visitor's write through a server is the same row change.
#[test]
fn an_in_place_rerun_owns_only_its_rows() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let ann = seed_user_id("ann@example.test");
    let (n1, n2) = (seed_row_id("demo", "test", "n1").unwrap(), seed_row_id("demo", "test", "n2").unwrap());
    let own = "01J00000000000000000000U01";
    {
        let conn = ferrobase_data::connection::open(&db).unwrap();
        conn.execute("UPDATE demo_notes SET title = 'visitor' WHERE id = ?1", [&n1]).unwrap();
        conn.execute("INSERT INTO demo_notes (id, title, owner) VALUES (?1, 'mine', ?2)", [own, &ann]).unwrap();
        conn.execute("UPDATE users SET name = 'Visitor' WHERE id = ?1", [&ann]).unwrap();
    }
    let seed = std::fs::read_to_string(app.path().join(DEMO_SEED)).unwrap();
    let without_n2 = seed.replace("    await ctx.put('demo/notes', { id: ctx.id('n2'), title: titles, owner: ann.id })\n", "");
    assert_ne!(seed, without_n2);
    std::fs::write(app.path().join(DEMO_SEED), without_n2).unwrap();
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(
        (report["run"].as_i64(), report["deleted"].as_u64(), report["state"].as_str()),
        (Some(2), Some(1), Some("done")),
        "{report}"
    );
    assert_eq!(row(&db, "demo_notes", &n1).unwrap()["title"], "first");
    assert!(row(&db, "demo_notes", &n2).is_none(), "n2 is no longer seeded");
    assert!(table(&db, "_tombstones").iter().any(|tombstone| tombstone["id"] == n2.as_str()), "the delete of n2 is a tombstone");
    assert_eq!(row(&db, "demo_notes", own).unwrap()["title"], "mine", "a note of a user is not changed");
    assert_eq!(row(&db, "users", &ann).unwrap()["name"], "Ann");
    let runs = table(&db, "_seed_runs");
    assert!(runs.iter().any(|run| run["run"] == 2 && run["state"] == "done"), "{runs:?}");
}

/// R7: a seed that fails in the second run deletes nothing; the next good run gives what a fresh run of the fixed seeds gives.
#[test]
fn a_failed_rerun_deletes_nothing_and_converges() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let seed = std::fs::read_to_string(app.path().join(DEMO_SEED)).unwrap();
    std::fs::write(
        app.path().join(DEMO_SEED),
        seed.replace("title: 'first'", "title: 'first-b'").replace("title: 'first'", "title: 'first-b'"),
    )
    .unwrap();
    let extra = std::fs::read_to_string(app.path().join(EXTRA_SEED)).unwrap();
    std::fs::write(app.path().join(EXTRA_SEED), "export default async () => { throw new Error('broken seed') }\n").unwrap();
    let output = in_place(app.path(), dir.path(), "test");
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    assert!(stderr.contains("seed_failed") && stderr.contains("partly re-seeded; run the seed again: "), "{stderr}");
    let n1 = seed_row_id("demo", "test", "n1").unwrap();
    assert_eq!(row(&db, "demo_notes", &n1).unwrap()["title"], "first-b");
    assert_eq!(table(&db, "demo_notes").len(), 3, "nothing is deleted");
    assert!(table(&db, "_seed_runs").iter().any(|run| run["run"] == 2 && run["state"] == "failed"));

    std::fs::write(app.path().join(EXTRA_SEED), extra).unwrap();
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!((report["run"].as_i64(), report["state"].as_str()), (Some(3), Some("done")), "{report}");

    let reference = ferrobase_testlog::private_tempdir();
    report_of(&fresh(app.path(), reference.path(), "test"));
    let reference_db = db_of(reference.path());
    for (name, columns) in [("demo_notes", ["id", "title", "owner"]), ("users", ["id", "email", "name"])] {
        let pick = |db: &Path| -> Vec<Vec<serde_json::Value>> {
            table(db, name).iter().map(|row| columns.iter().map(|column| row[*column].clone()).collect()).collect()
        };
        assert_eq!(pick(&db), pick(&reference_db), "{name}");
    }
    let keys = |db: &Path| -> Vec<Vec<serde_json::Value>> {
        table(db, "_seeded")
            .iter()
            .map(|row| ["package", "env", "collection", "id"].iter().map(|key| row[*key].clone()).collect())
            .collect()
    };
    assert_eq!(keys(&db), keys(&reference_db));
}

/// R8: a second environment adds its own rows and a run of the first does not touch them.
#[test]
fn two_environments() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    report_of(&in_place(app.path(), dir.path(), "demo"));
    let ids: Vec<String> = column(&table(&db, "demo_notes"), "id");
    for (package, key) in [("demo", "n1"), ("demo", "n2"), ("demo", "n3"), ("extra", "e1")] {
        assert!(ids.contains(&seed_row_id(package, "demo", key).unwrap()), "{package}/{key}");
    }
    for (package, key) in [("demo", "n1"), ("demo", "n2"), ("extra", "e1")] {
        assert!(ids.contains(&seed_row_id(package, "test", key).unwrap()), "{package}/{key} of test");
    }
    let before = table(&db, "demo_notes").len();
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report["deleted"], 0, "{report}");
    assert_eq!(table(&db, "demo_notes").len(), before, "the rows of demo stay");
}

/// R9: a person's account is never adopted: the seed fails and the row and the password of the person are as they were.
#[test]
fn a_person_is_never_adopted() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let made = common::auth_json(
        dir.path(),
        &["create-user", "--email", "bob@example.test", "--role", "member", "--password-stdin"],
        "a long password of bob\n",
    );
    assert_eq!(made["ok"], true, "{made}");
    let bob = made["result"]["user"]["id"].as_str().unwrap().to_string();
    let (user, credentials) = (row(&db, "users", &bob).unwrap(), table(&db, "_credentials"));
    let seed = std::fs::read_to_string(app.path().join(DEMO_SEED)).unwrap();
    std::fs::write(app.path().join(DEMO_SEED), seed.replace("ann@example.test", "bob@example.test").replace("name: 'Ann'", "name: 'Bob'"))
        .unwrap();
    let output = in_place(app.path(), dir.path(), "test");
    assert!(!output.status.success());
    assert!(stderr_of(&output).contains("seed_user_not_seeded"), "{}", stderr_of(&output));
    assert_eq!(row(&db, "users", &bob).unwrap(), user, "the row of the person is as it was");
    assert_eq!(table(&db, "_credentials"), credentials, "the password of the person is as it was");
}

/// R10: a seeded user comes back after an email change, and a second run sets no password.
#[test]
fn a_seeded_user_comes_back_after_an_email_change() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let ann = seed_user_id("ann@example.test");
    {
        let conn = ferrobase_data::connection::open(&db).unwrap();
        conn.execute("UPDATE users SET email = 'visitor@example.test' WHERE id = ?1", [&ann]).unwrap();
        // A confirmed enrolment, as `/mfa/enrol/confirm` leaves it (the server flow needs a client; the reset is what is tested).
        conn.execute("INSERT INTO _totp (user, secret, last_step, confirmed_at) VALUES (?1, x'01', NULL, 1)", [&ann]).unwrap();
    }
    assert_eq!(table(&db, "_totp").len(), 1);
    let mut command = seed_command(app.path(), dir.path(), "test", &["--in-place"]);
    command.env("RUST_LOG", "debug");
    let output = run(&mut command);
    report_of(&output);
    assert_eq!(row(&db, "users", &ann).unwrap()["email"], "ann@example.test");
    assert!(table(&db, "_totp").is_empty(), "the MFA of a seeded user is reset");
    assert!(stderr_of(&output).contains("password_set=false"), "the password of the seed did not change: {}", stderr_of(&output));
}

/// Ruling 11: `ctx.assets.read` stays inside `packages/<p>/seed-assets/`.
#[test]
fn an_asset_stays_inside_its_directory() {
    let app = fixture_app();
    std::os::unix::fs::symlink("../../extra/manifest.ts", app.path().join("packages/demo/seed-assets/link-out")).unwrap();
    std::os::unix::fs::symlink("seed-titles.txt", app.path().join("packages/demo/seed-assets/link-in")).unwrap();
    let seed = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            const out: string[] = []\n\
            for (const path of ['../manifest.ts', '/etc/passwd', 'a//b', 'a/./b', 'link-out', 'missing.txt', 'link-in', 'seed-titles.txt']) {\n\
                try { await ctx.assets.read(path); out.push('ok') } catch (error) { out.push(String((error as { code?: string }).code)) }\n\
            }\n\
            await ctx.put('demo/notes', { id: ctx.id('r'), title: out.join('\\n') })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), seed).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    report_of(&fresh(app.path(), dir.path(), "test"));
    let notes = table(&db_of(dir.path()), "demo_notes");
    let title = notes.iter().map(|note| note["title"].as_str().unwrap()).find(|title| title.contains("seed_asset_path")).unwrap();
    let lines: Vec<&str> = title.lines().collect();
    assert_eq!(lines.len(), 8, "{title}");
    for refused in &lines[..5] {
        assert!(refused.contains("seed_asset_path"), "{title}");
    }
    assert!(lines[5].contains("not_found"), "{title}");
    assert_eq!((lines[6], lines[7]), ("ok", "ok"), "a link inside the directory is fine: {title}");
}

/// Ruling 36: `ctx.users.list` and `ctx.users.delete`: a person's account can go, a user that another package seeded cannot.
#[test]
fn a_seed_lists_and_deletes_users() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let made = common::auth_json(
        dir.path(),
        &["create-user", "--email", "bob@example.test", "--role", "member", "--password-stdin"],
        "a long password of bob\n",
    );
    assert_eq!(made["ok"], true, "{made}");
    let seed = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            const out: string[] = []\n\
            const unseeded = await ctx.users.list({ seeded: false })\n\
            out.push('unseeded:' + unseeded.map((user) => user.email).join('|'))\n\
            const seeded = await ctx.users.list({ seeded: true })\n\
            out.push('seeded:' + seeded.map((user) => user.email).join('|'))\n\
            out.push('bob:' + (await ctx.users.delete('bob@example.test')))\n\
            out.push('nobody:' + (await ctx.users.delete('nobody@example.test')))\n\
            try { await ctx.users.delete('ann@example.test'); out.push('ann:deleted') } catch (error) { out.push('ann:' + String((error as { code?: string }).code)) }\n\
            await ctx.put('demo/notes', { id: ctx.id('r'), title: out.join('\\n') })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), seed).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    let notes = table(&db, "demo_notes");
    let title = notes.iter().map(|note| note["title"].as_str().unwrap()).find(|title| title.starts_with("unseeded:")).unwrap();
    let lines: Vec<&str> = title.lines().collect();
    assert_eq!(lines[0], "unseeded:bob@example.test", "{title}");
    assert_eq!(lines[1], "seeded:ann@example.test", "{title}");
    assert_eq!(lines[2], "bob:true", "{title}");
    assert_eq!(lines[3], "nobody:false", "{title}");
    assert!(lines[4].contains("seed_user_seeded_by_other"), "{title}");
    assert_eq!(column(&table(&db, "users"), "email"), ["ann@example.test"]);
}

/// Core spec 6a: `ctx.users.delete` removes a seeded user that an admin deleted. The admin delete freed the address, so
/// the seed finds the row by the id that it derives from the address: the row and the mark of this package go, and the
/// answer is true. A deleted row that another package also seeded is `seed_user_seeded_by_other`; the clean-up of that
/// package then purges it.
#[test]
fn a_seed_deletes_a_user_that_an_admin_deleted() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let (zoe, ann) = (seed_user_id("zoe@example.test"), seed_user_id("ann@example.test"));
    let creating = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            await ctx.users.create({ email: 'zoe@example.test', role: 'member', name: 'Zoe', password: 'seed-password' })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), creating).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    admin_delete(app.path(), dir.path(), &db, &[&zoe, &ann]);
    let deleting = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            const out: string[] = []\n\
            out.push('zoe:' + (await ctx.users.delete('zoe@example.test')))\n\
            try { out.push('ann:' + (await ctx.users.delete('ann@example.test'))) } catch (error) { out.push('ann:' + String((error as { code?: string }).code)) }\n\
            await ctx.put('demo/notes', { id: ctx.id('r'), title: out.join('\\n') })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), deleting).unwrap();
    // extra no longer seeds ann: its clean-up at the end of the run purges her deleted row.
    std::fs::write(
        app.path().join(EXTRA_SEED),
        "import { defineSeed } from '@ferrobase/client/seed'\n\nexport default defineSeed(async () => {})\n",
    )
    .unwrap();
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report["kept"].as_u64(), Some(0), "{report}");
    assert_eq!(report_lines(&db), ["zoe:true", "ann:seed_user_seeded_by_other"]);
    let marks: Vec<String> = column(&table(&db, "_seeded"), "id");
    for (name, id) in [("zoe", &zoe), ("ann", &ann)] {
        assert!(row(&db, "users", id).is_none(), "the row of {name} is purged");
        assert!(!marks.contains(id), "no mark of {name}: {marks:?}");
    }
}

/// A ULID that a seed gives as the id of a user (not the id that comes from the address).
const GIVEN_ID: &str = "01J000000000000000000YAN01";

/// The text of a seed that makes `zoe` (the id from the address) and `yan` (the id [`GIVEN_ID`]).
fn zoe_and_yan_seed() -> String {
    format!(
        "import {{ defineSeed }} from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {{\n\
            await ctx.users.create({{ email: 'zoe@example.test', role: 'member', name: 'Zoe', password: 'seed-password' }})\n\
            await ctx.users.create({{ id: '{GIVEN_ID}', email: 'yan@example.test', role: 'member', name: 'Yan', password: 'seed-password' }})\n\
        }})\n"
    )
}

/// An admin delete of each user of `ids` (`ferrobase auth delete-user`); each row stays in the state "deleted". The delete
/// runs the offboard of the packages, so a server of `app` runs for it (plan offboard, F7); it stops before the return.
fn admin_delete(app: &Path, dir: &Path, db: &Path, ids: &[&str]) {
    let server = common::start_app(app, dir);
    for id in ids {
        let deleted = common::auth_json(dir, &["delete-user", "--user", id], "");
        assert_eq!(deleted["ok"], true, "{deleted}");
        assert_eq!(row(db, "users", id).unwrap()["deleted"], 1, "the admin delete keeps the row");
    }
    drop(server);
}

/// Core spec 6a: a seed rerun after an admin delete makes the user again. `ctx.users.create` finds its id held by a deleted
/// row that only this package and environment seeded, purges it and creates the user with the same id: for an id that
/// comes from the address and for a given id.
#[test]
fn a_seed_rerun_makes_a_user_that_an_admin_deleted_again() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let zoe = seed_user_id("zoe@example.test");
    std::fs::write(app.path().join(DEMO_SEED), zoe_and_yan_seed()).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    admin_delete(app.path(), dir.path(), &db, &[zoe.as_str(), GIVEN_ID]);
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report["state"], "done", "{report}");
    for (id, email) in [(zoe.as_str(), "zoe@example.test"), (GIVEN_ID, "yan@example.test")] {
        let user = row(&db, "users", id).unwrap();
        assert_eq!((&user["deleted"], &user["disabled"], &user["email"]), (&json!(0), &json!(0), &json!(email)), "{user:?}");
    }
    let marks: Vec<String> = column(&table(&db, "_seeded"), "id");
    assert!(marks.contains(&zoe) && marks.contains(&GIVEN_ID.to_string()), "{marks:?}");
}

/// Core spec 6a (fix ruling I1): a deleted user that two packages seed comes back. `ann` is seeded by `demo` and by
/// `extra`: the create of `demo` (one of the owners) purges the deleted row and makes her again; the mark of `extra`
/// stays, and the create of `extra` sets her back. The run succeeds.
#[test]
fn a_deleted_user_of_two_packages_comes_back() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let ann = seed_user_id("ann@example.test");
    admin_delete(app.path(), dir.path(), &db, &[&ann]);
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report["state"], "done", "{report}");
    let user = row(&db, "users", &ann).unwrap();
    assert_eq!((&user["deleted"], &user["email"]), (&json!(0), &json!("ann@example.test")), "{user:?}");
    let marks: std::collections::BTreeSet<(String, String)> = table(&db, "_seeded")
        .iter()
        .filter(|mark| mark["collection"] == "users" && mark["id"] == ann.as_str())
        .map(|mark| (mark["package"].as_str().unwrap().to_string(), mark["env"].as_str().unwrap().to_string()))
        .collect();
    let both = [("demo", "test"), ("extra", "test")].map(|(package, env)| (package.to_string(), env.to_string()));
    assert_eq!(marks, std::collections::BTreeSet::from(both));
}

/// Core spec 6a: `ctx.users.create` does not purge a deleted row that only another (package, env) seeded
/// (`seed_user_seeded_by_other`). `zoe` is seeded by `demo` in the env `demo` only, and `xa` by `extra` in the env `test`
/// only; in the env `test`, `demo` creates both. `zoe` tests the environment half of the guard, `xa` the package half.
#[test]
fn a_seed_does_not_make_again_a_deleted_user_of_another_pair() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let (zoe, xa) = (seed_user_id("zoe@example.test"), seed_user_id("xa@example.test"));
    let zoe_in_demo = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            if (ctx.env === 'demo') {\n\
                await ctx.users.create({ email: 'zoe@example.test', role: 'member', name: 'Zoe', password: 'seed-password' })\n\
            }\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), zoe_in_demo).unwrap();
    let xa_seed = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            if (ctx.env === 'test') {\n\
                await ctx.users.create({ email: 'xa@example.test', role: 'member', name: 'Xa', password: 'seed-password' })\n\
            }\n\
        })\n";
    std::fs::write(app.path().join(EXTRA_SEED), xa_seed).unwrap();
    report_of(&in_place(app.path(), dir.path(), "demo"));
    report_of(&in_place(app.path(), dir.path(), "test"));
    admin_delete(app.path(), dir.path(), &db, &[&zoe, &xa]);
    let creating = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            const out: string[] = []\n\
            for (const name of ['zoe', 'xa']) {\n\
                try { await ctx.users.create({ email: name + '@example.test', role: 'member', name, password: 'seed-password' }); out.push(name + ':made') } catch (error) { out.push(name + ':' + String((error as { code?: string }).code)) }\n\
            }\n\
            await ctx.put('demo/notes', { id: ctx.id('r'), title: out.join('\\n') })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), creating).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report_lines(&db), ["zoe:seed_user_seeded_by_other", "xa:seed_user_seeded_by_other"]);
    assert_eq!(row(&db, "users", &zoe).unwrap()["deleted"], 1, "the row of zoe stays deleted");
}

/// Core spec 6a: a deleted row that no seed made is never purged by a seed. `ctx.users.delete` answers false and
/// `ctx.users.create` is `seed_user_deleted`; the row stays. The marks of `zoe` are removed by a static write while no
/// backend runs, so the row holds the id that the seed derives from the address and no seed owns it.
#[test]
fn a_seed_does_not_purge_a_deleted_user_that_no_seed_made() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let zoe = seed_user_id("zoe@example.test");
    std::fs::write(app.path().join(DEMO_SEED), zoe_and_yan_seed()).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    {
        let conn = ferrobase_data::connection::open(&db).unwrap();
        assert_eq!(conn.execute("DELETE FROM _seeded WHERE collection = 'users' AND id = ?1", [&zoe]).unwrap(), 1);
    }
    admin_delete(app.path(), dir.path(), &db, &[&zoe]);
    let seed = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            const out: string[] = []\n\
            out.push('zoe:' + (await ctx.users.delete('zoe@example.test')))\n\
            try { await ctx.users.create({ email: 'zoe@example.test', role: 'member', name: 'Zoe', password: 'seed-password' }); out.push('create:made') } catch (error) { out.push('create:' + String((error as { code?: string }).code)) }\n\
            await ctx.put('demo/notes', { id: ctx.id('r'), title: out.join('\\n') })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), seed).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report_lines(&db), ["zoe:false", "create:seed_user_deleted"]);
    assert_eq!(row(&db, "users", &zoe).unwrap()["deleted"], 1, "the row stays deleted");
}

/// Ruling (Task 5): `ctx.users.delete(email)` does not find a deleted user that a seed made with a given id. The admin
/// delete cleared the address, and only the id that comes from the address ties the address to a row; it answers false.
/// The run no longer marks the user, so the clean-up at the end of the same run purges the row and its mark.
#[test]
fn a_seed_delete_leaves_a_deleted_user_of_a_given_id_to_the_clean_up() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    std::fs::write(app.path().join(DEMO_SEED), zoe_and_yan_seed()).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    admin_delete(app.path(), dir.path(), &db, &[GIVEN_ID]);
    let seed = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            await ctx.put('demo/notes', { id: ctx.id('r'), title: 'yan:' + (await ctx.users.delete('yan@example.test')) })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), seed).unwrap();
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report["kept"].as_u64(), Some(0), "{report}");
    assert_eq!(report_lines(&db), ["yan:false"]);
    assert!(row(&db, "users", GIVEN_ID).is_none(), "the clean-up purges the row");
    assert!(!column(&table(&db, "_seeded"), "id").contains(&GIVEN_ID.to_string()), "no mark of yan");
}

/// README contract of `ctx.users.delete`: "`false` when there is none". The id that comes from the address holds no
/// deleted row, so the answer is false, also when another (package, env) marked that id. `zoe` is seeded by `demo` in the
/// env `demo` and her address then changed (a live row); `xa` has only a mark of `extra` in the env `demo` and no row.
/// The marks and the row of zoe stay.
#[test]
fn a_seed_delete_of_a_live_or_absent_row_of_another_pair_is_false() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let (zoe, xa) = (seed_user_id("zoe@example.test"), seed_user_id("xa@example.test"));
    let zoe_in_demo = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            if (ctx.env === 'demo') {\n\
                await ctx.users.create({ email: 'zoe@example.test', role: 'member', name: 'Zoe', password: 'seed-password' })\n\
            }\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), zoe_in_demo).unwrap();
    report_of(&in_place(app.path(), dir.path(), "demo"));
    {
        let conn = ferrobase_data::connection::open(&db).unwrap();
        assert_eq!(conn.execute("UPDATE users SET email = 'zoe.new@example.test' WHERE id = ?1", [&zoe]).unwrap(), 1);
        let mark = "INSERT INTO _seeded (package, env, collection, id, run) VALUES ('extra', 'demo', 'users', ?1, 1)";
        assert_eq!(conn.execute(mark, [&xa]).unwrap(), 1);
    }
    let deleting = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            const out: string[] = []\n\
            for (const name of ['zoe', 'xa']) {\n\
                try { out.push(name + ':' + (await ctx.users.delete(name + '@example.test'))) } catch (error) { out.push(name + ':' + String((error as { code?: string }).code)) }\n\
            }\n\
            await ctx.put('demo/notes', { id: ctx.id('r'), title: out.join('\\n') })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), deleting).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report_lines(&db), ["zoe:false", "xa:false"]);
    assert_eq!(row(&db, "users", &zoe).unwrap()["email"], "zoe.new@example.test", "the live row of zoe stays");
    let marks: Vec<String> = column(&table(&db, "_seeded"), "id");
    assert!(marks.contains(&zoe) && marks.contains(&xa), "the marks of the other pairs stay: {marks:?}");
}

/// A person (`ferrobase auth create-user`): the id of the new account.
fn person(dir: &Path, email: &str, role: &str, superuser: bool) -> String {
    let mut args = vec!["create-user", "--email", email, "--role", role, "--password-stdin"];
    if superuser {
        args.push("--superuser");
    }
    let made = common::auth_json(dir, &args, "a long password of a person\n");
    assert_eq!(made["ok"], true, "{made}");
    made["result"]["user"]["id"].as_str().unwrap().to_string()
}

/// The lines of the title of the note `r` that a test seed writes (`out.join('\n')`).
fn report_lines(db: &Path) -> Vec<String> {
    let notes = table(db, "demo_notes");
    let title = notes.iter().map(|note| note["title"].as_str().unwrap()).find(|title| title.contains(':')).unwrap();
    title.lines().map(str::to_string).collect()
}

/// The text of a seed that deletes each email of `emails` and records the answer or the code of the refusal.
fn deleting_seed(emails: &[&str]) -> String {
    let list = emails.iter().map(|email| format!("'{email}'")).collect::<Vec<_>>().join(", ");
    format!(
        "import {{ defineSeed }} from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {{\n\
            const out: string[] = []\n\
            for (const email of [{list}]) {{\n\
                try {{ out.push(email + ':' + (await ctx.users.delete(email))) }} catch (error) {{ out.push(email + ':' + String((error as {{ code?: string }}).code)) }}\n\
            }}\n\
            await ctx.users.create({{ email: 'tmp@example.test', role: 'admin', superuser: true, password: 'seed-password' }})\n\
            try {{ out.push('tmp:' + (await ctx.users.delete('tmp@example.test'))) }} catch (error) {{ out.push('tmp:' + String((error as {{ code?: string }}).code)) }}\n\
            await ctx.put('demo/notes', {{ id: ctx.id('r'), title: out.join('\\n') }})\n\
        }})\n"
    )
}

/// Ruling 36 (fix round): a seed deletes a visitor's account, and a seeded account, but not the account of a person with
/// power: a superuser, an owner or an admin that no seed owns (`seed_user_protected`).
#[test]
fn a_seed_cannot_delete_the_account_of_a_person_with_power() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let settings = dir.path().join("ferrobase.toml");
    std::fs::write(&settings, "[auth]\nroles = [\"member\", \"owner\", \"admin\"]\n").unwrap();
    std::fs::set_permissions(&settings, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    for (email, role, superuser) in [
        ("root@example.test", "member", true),
        ("boss@example.test", "owner", false),
        ("adm@example.test", "admin", false),
        ("vis@example.test", "member", false),
    ] {
        person(dir.path(), email, role, superuser);
    }
    let emails = ["root@example.test", "boss@example.test", "adm@example.test", "vis@example.test"];
    std::fs::write(app.path().join(DEMO_SEED), deleting_seed(&emails)).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(
        report_lines(&db),
        [
            "root@example.test:seed_user_protected",
            "boss@example.test:seed_user_protected",
            "adm@example.test:seed_user_protected",
            "vis@example.test:true",
            "tmp:true"
        ]
    );
    let left = column(&table(&db, "users"), "email");
    for email in ["root@example.test", "boss@example.test", "adm@example.test"] {
        assert!(left.contains(&email.to_string()), "{email} stays: {left:?}");
    }
    assert!(!left.contains(&"vis@example.test".to_string()));
}

/// Ruling 36 (final fix pass): `seed_user_protected` also covers each role of `auth.managerRoles`, and a superuser who is not
/// the last one. The twin is a role that is not in the list: its account goes.
#[test]
fn a_seed_cannot_delete_a_manager_or_a_second_superuser() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let settings = dir.path().join("ferrobase.toml");
    std::fs::write(&settings, "[auth]\nroles = [\"admin\", \"editor\", \"member\", \"viewer\"]\nmanagerRoles = [\"editor\"]\n").unwrap();
    std::fs::set_permissions(&settings, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    for (email, role, superuser) in [
        ("root@example.test", "member", true),
        ("second@example.test", "member", true),
        ("ed@example.test", "editor", false),
        ("view@example.test", "viewer", false),
    ] {
        person(dir.path(), email, role, superuser);
    }
    let emails = ["second@example.test", "ed@example.test", "view@example.test"];
    std::fs::write(app.path().join(DEMO_SEED), deleting_seed(&emails)).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(
        report_lines(&db),
        ["second@example.test:seed_user_protected", "ed@example.test:seed_user_protected", "view@example.test:true", "tmp:true"]
    );
    let left = column(&table(&db, "users"), "email");
    for email in ["root@example.test", "second@example.test", "ed@example.test"] {
        assert!(left.contains(&email.to_string()), "{email} stays: {left:?}");
    }
    assert!(!left.contains(&"view@example.test".to_string()));
}

/// Ruling 45 (fix round): an in-place report counts the jobs of its own run only, and the jobs of the server's runner are not
/// its jobs. The run of `demo` makes 4 notes, whose `after` hooks enqueue jobs on the live backend.
#[test]
fn an_in_place_report_counts_no_job_of_the_server() {
    let (app, dir) = seeded();
    for _ in 0..2 {
        let report = report_of(&in_place(app.path(), dir.path(), "demo"));
        assert_eq!(report["jobsRun"], 0, "{report}");
    }
}

/// Fix round: a user that the run only lets go (another seed still owns it) is not a deleted user; it has its own count.
#[test]
fn a_released_user_is_not_a_deleted_one() {
    let (app, dir) = seeded();
    let seed = std::fs::read_to_string(app.path().join(DEMO_SEED)).unwrap();
    let without_ann = seed
        .replace("    const ann = await ctx.users.create({ email: 'ann@example.test', role: 'member', name: 'Ann', password: 'seed-password' })\n", "")
        .replace(", owner: ann.id", "");
    assert_ne!(seed, without_ann);
    std::fs::write(app.path().join(DEMO_SEED), without_ann).unwrap();
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!((report["deleted"].as_u64(), report["released"].as_u64(), report["kept"].as_u64()), (Some(0), Some(1), Some(0)), "{report}");
    assert_eq!(column(&table(&db_of(dir.path()), "users"), "email"), ["ann@example.test"], "extra still owns ann");
}

/// Core spec 6a: the clean-up purges a seeded user that an admin deleted. The delete op answers `not_found` for the
/// deleted row (ruling 5), and the clean-up goes on to the purge: no row is left, and the user is not kept.
#[test]
fn the_clean_up_purges_a_user_that_an_admin_deleted() {
    let (app, dir) = seeded();
    let db = db_of(dir.path());
    let ann = seed_user_id("ann@example.test");
    admin_delete(app.path(), dir.path(), &db, &[&ann]);
    let seed = std::fs::read_to_string(app.path().join(DEMO_SEED)).unwrap();
    let without_ann = seed
        .replace("    const ann = await ctx.users.create({ email: 'ann@example.test', role: 'member', name: 'Ann', password: 'seed-password' })\n", "")
        .replace(", owner: ann.id", "");
    assert_ne!(seed, without_ann);
    std::fs::write(app.path().join(DEMO_SEED), without_ann).unwrap();
    std::fs::write(
        app.path().join(EXTRA_SEED),
        "import { defineSeed } from '@ferrobase/client/seed'\n\nexport default defineSeed(async () => {})\n",
    )
    .unwrap();
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!((report["kept"].as_u64(), report["state"].as_str()), (Some(0), Some("done")), "{report}");
    assert!(row(&db, "users", &ann).is_none(), "the row is purged: {:?}", table(&db, "users"));
}

/// The offboard hook of the seed test: it refuses the delete of `rex`, and logs each other delete with the leaver's address
/// and the target. The leaver's address comes from the users row, so a log entry shows that the hook ran before the purge.
const CREW_SEED_HOOK: &str = "import { hooks, reject } from 'ferrobase:server'\n\
    hooks.offboard(async (ctx) => {\n\
        if (ctx.user.email === 'rex@example.test') throw reject('keep_rex', 'rex stays')\n\
        await ctx.db.create('crew/log', { entry: `${ctx.user.email}>${ctx.to === null ? 'kept' : ctx.to.id}` })\n\
    })\n";

/// Plan offboard, D4: a seed user delete runs the offboard of the packages in Keep mode. `ctx.users.delete` and the
/// clean-up each run the hook with `ctx.to` null before the purge, and a refusal of the hook fails the seed step: the user
/// stays live.
#[test]
fn a_seed_user_delete_runs_the_offboard_in_keep_mode() {
    let app = fixture_app();
    let crew = app.path().join("packages/crew");
    common::copy_dir(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/offboard/packages/crew")), &crew);
    std::fs::write(crew.join("server/index.ts"), CREW_SEED_HOOK).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    report_of(&fresh(app.path(), dir.path(), "test"));
    let db = db_of(dir.path());
    person(dir.path(), "bob@example.test", "member", false);
    let rex = person(dir.path(), "rex@example.test", "member", false);
    // demo deletes bob, and no package seeds ann any more: the clean-up deletes her.
    let deleting = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            await ctx.users.delete('bob@example.test')\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), deleting).unwrap();
    std::fs::write(
        app.path().join(EXTRA_SEED),
        "import { defineSeed } from '@ferrobase/client/seed'\n\nexport default defineSeed(async () => {})\n",
    )
    .unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    let mut log = column(&table(&db, "crew_log"), "entry");
    log.sort();
    assert_eq!(log, ["ann@example.test>kept", "bob@example.test>kept"]);
    assert_eq!(column(&table(&db, "users"), "email"), ["rex@example.test"], "bob and ann are purged");
    let refused = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            await ctx.users.delete('rex@example.test')\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), refused).unwrap();
    let output = in_place(app.path(), dir.path(), "test");
    assert!(!output.status.success(), "the refusal fails the seed step");
    assert!(stderr_of(&output).contains("offboard_refused"), "{}", stderr_of(&output));
    assert_eq!(row(&db, "users", &rex).unwrap()["deleted"], 0, "rex stays live");
    assert_eq!(table(&db, "crew_log").len(), 2, "the refused delete logs nothing");
}

/// The package `pin` of the restrict test: `holds.owner` is a relation to `users` with `onDelete: 'restrict'`.
fn add_pin_package(app: &Path) {
    let pin = app.join("packages/pin");
    std::fs::create_dir_all(pin.join("migrations")).unwrap();
    let manifest = "import { defineManifest } from '@ferrobase/client/manifest'\n\n\
        export default defineManifest({ name: 'pin', version: '1.0.0', description: 'A restrict relation to users', peerVersions: { ferrobase: '*' } })\n";
    let schema = "import { and, collection, defineSchema, relation } from '@ferrobase/client/schema'\n\n\
        export default defineSchema({\n\
            holds: collection({\n\
                fields: { owner: relation('users', { onDelete: 'restrict' }) },\n\
                rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },\n\
            }),\n\
        })\n";
    let migration = "-- ferrobase migration, format 1\n-- up\n\
        CREATE TABLE \"pin_holds\" (\n\
        \x20   \"id\" TEXT PRIMARY KEY NOT NULL,\n\
        \x20   \"owner\" TEXT REFERENCES \"users\"(\"id\") ON DELETE RESTRICT,\n\
        \x20   \"_version\" INTEGER NOT NULL DEFAULT 1,\n\
        \x20   \"_seq\" INTEGER NOT NULL DEFAULT 0\n\
        ) STRICT;\n\
        CREATE INDEX \"ix_pin_holds:_seq\" ON \"pin_holds\" (\"_seq\");\n\
        -- down\n-- This step loses the data of: pin_holds\nDROP TABLE \"pin_holds\";\n";
    std::fs::write(pin.join("manifest.ts"), manifest).unwrap();
    std::fs::write(pin.join("schema.ts"), schema).unwrap();
    std::fs::write(pin.join("migrations/0001_init.sql"), migration).unwrap();
}

/// A row of `pin/holds` that points to `user`. It is a static write while no backend runs: the restrict row is the
/// state under test, and a write through a server gives the same row.
fn hold(db: &Path, id: &str, user: &str) {
    let conn = ferrobase_data::connection::open(db).unwrap();
    assert_eq!(conn.execute("INSERT INTO pin_holds (id, owner) VALUES (?1, ?2)", [id, user]).unwrap(), 1);
}

/// A seed that deletes `email` with no catch: a refusal fails the seed step.
fn bare_delete_seed(email: &str) -> String {
    format!(
        "import {{ defineSeed }} from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {{\n\
            await ctx.users.delete('{email}')\n\
        }})\n"
    )
}

/// Small-fixes-7, Task 5: a row with a relation of `onDelete: 'restrict'` to the user fails `ctx.users.delete` with
/// `user_referenced`, and the seed step fails; the user stays in the state "deleted". A user that this package seeded keeps
/// its mark, and a later run that deletes the row first purges it (`true`). A user that no seed made is `false` at that
/// run and stays deleted. At the clean-up, a restrict row keeps the user deleted and marked, the run ends done and logs
/// `seed_clean_kept`; the next clean-up after the row goes purges the user.
#[test]
fn a_restrict_row_fails_a_seed_user_delete_with_user_referenced() {
    let app = fixture_app();
    add_pin_package(app.path());
    let creating = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            await ctx.users.create({ email: 'zoe@example.test', role: 'member', name: 'Zoe', password: 'seed-password' })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), creating).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    report_of(&fresh(app.path(), dir.path(), "test"));
    let db = db_of(dir.path());
    let zoe = seed_user_id("zoe@example.test");
    let bob = person(dir.path(), "bob@example.test", "member", false);
    hold(&db, "h1", &zoe);
    hold(&db, "h2", &bob);
    for (email, id) in [("zoe@example.test", &zoe), ("bob@example.test", &bob)] {
        std::fs::write(app.path().join(DEMO_SEED), bare_delete_seed(email)).unwrap();
        let output = in_place(app.path(), dir.path(), "test");
        let stderr = stderr_of(&output);
        assert!(!output.status.success(), "{email}: the refusal fails the seed step");
        assert!(stderr.contains("user_referenced") && !stderr.contains("sessions cannot"), "{email}: {stderr}");
        assert_eq!(row(&db, "users", id).unwrap()["deleted"], 1, "{email} stays deleted");
    }
    let marks: Vec<String> = column(&table(&db, "_seeded"), "id");
    assert!(marks.contains(&zoe), "zoe keeps the mark of demo: {marks:?}");
    {
        let conn = ferrobase_data::connection::open(&db).unwrap();
        assert_eq!(conn.execute("DELETE FROM pin_holds", []).unwrap(), 2);
    }
    let deleting = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            const out: string[] = []\n\
            out.push('zoe:' + (await ctx.users.delete('zoe@example.test')))\n\
            out.push('bob:' + (await ctx.users.delete('bob@example.test')))\n\
            await ctx.put('demo/notes', { id: ctx.id('r'), title: out.join('\\n') })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), deleting).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report_lines(&db), ["zoe:true", "bob:false"]);
    assert!(row(&db, "users", &zoe).is_none(), "the row of zoe is purged");
    assert_eq!(row(&db, "users", &bob).unwrap()["deleted"], 1, "no seed purges bob");
    // The clean-up: a restrict row keeps a user that demo no longer seeds; the run ends done and logs `seed_clean_kept`.
    // The next clean-up after the row goes purges the user.
    let sam = seed_user_id("sam@example.test");
    let creating_sam = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            await ctx.users.create({ email: 'sam@example.test', role: 'member', name: 'Sam', password: 'seed-password' })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), creating_sam).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    hold(&db, "h3", &sam);
    std::fs::write(
        app.path().join(DEMO_SEED),
        "import { defineSeed } from '@ferrobase/client/seed'\n\nexport default defineSeed(async () => {})\n",
    )
    .unwrap();
    let kept = in_place(app.path(), dir.path(), "test");
    let stderr = stderr_of(&kept);
    assert!(kept.status.success(), "the clean-up does not fail the run: {stderr}");
    assert!(stderr.contains("seed_clean_kept") && stderr.contains("onDelete restrict"), "{stderr}");
    assert_eq!(row(&db, "users", &sam).unwrap()["deleted"], 1, "sam stays deleted");
    assert!(column(&table(&db, "_seeded"), "id").contains(&sam), "sam keeps the mark of demo");
    {
        let conn = ferrobase_data::connection::open(&db).unwrap();
        assert_eq!(conn.execute("DELETE FROM pin_holds", []).unwrap(), 1);
    }
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert!(row(&db, "users", &sam).is_none(), "the next clean-up purges sam");
}

/// Ruling 9 (fix round): the check of the jobs is in each drain, so the seeds after the failed job do not run, and the error
/// names each failed job.
#[test]
fn a_failed_job_stops_the_run_before_the_next_seed() {
    let app = fixture_app();
    let server = "import { hooks, jobs } from 'ferrobase:server'\n\
        hooks.after('demo/notes', 'create', async ({ record }) => { await jobs.enqueue('log', { title: record.title }) })\n\
        jobs.define('log', async () => { throw new Error('job broken') }, { attempts: 1 })\n";
    std::fs::write(app.path().join(DEMO_SERVER), server).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let output = fresh(app.path(), dir.path(), "test");
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    let error = &stderr[stderr.find("seed_job_failed").unwrap()..];
    assert_eq!(error.matches("demo/log (after").count(), 2, "both failed jobs are named: {error}");
    assert!(seed_ran(&stderr).iter().all(|line| !line.contains("package=extra")), "{stderr}");
    let ids = column(&table(&db_of(dir.path()), "demo_notes"), "id");
    assert!(!ids.contains(&seed_row_id("extra", "test", "e1").unwrap()), "the seed of extra did not run");
}

/// A job whose end the writer refuses fails the run: its row stays `running`, so it is no failed job.
#[test]
fn a_refused_end_of_a_job_fails_the_run() {
    let app = fixture_app();
    let server = "import { hooks, jobs } from 'ferrobase:server'\n\
        hooks.after('demo/notes', 'create', async ({ record }) => { await jobs.enqueue('log', { title: record.title }) })\n\
        jobs.define('log', async () => {})\n";
    std::fs::write(app.path().join(DEMO_SERVER), server).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let output = run(seed_command(app.path(), dir.path(), "test", &[]).env("FERROBASE_TEST_REFUSE_JOB_ENDS", "1"));
    let stderr = stderr_of(&output);
    assert!(!output.status.success(), "{stderr}");
    let error = &stderr[stderr.find("seed_job_failed").unwrap_or_else(|| panic!("no seed_job_failed: {stderr}"))..];
    assert!(error.contains("demo/log (the end of its run was not stored"), "{error}");
}

/// Fix round: the server-code settings of the operator reach the seed pool (here a runtime memory of 1 MiB, which a hook
/// that makes 4 MiB on a write runtime does not fit). The twin is the run with the default memory.
#[test]
fn the_server_code_settings_reach_the_seed_pool() {
    let app = fixture_app();
    let path = app.path().join("packages/demo/server/index.ts");
    let code = std::fs::read_to_string(&path).unwrap();
    let large = code.replace("record.stamp = Date.now()", "record.stamp = Date.now() + 0 * 'x'.repeat(4 << 20).length");
    assert_ne!(large, code);
    std::fs::write(&path, large).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let output = run(&mut seed_command(app.path(), dir.path(), "test", &["--test-runtime-memory-mb", "1"]));
    let stderr = stderr_of(&output).to_lowercase();
    assert!(!output.status.success(), "{stderr}");
    assert!(!stderr.contains("unexpected argument"), "the flag is a flag of the command: {stderr}");
    assert!(stderr.contains("out_of_memory"), "the seed call does not fit in 1 MiB: {stderr}");
    let dir = ferrobase_testlog::private_tempdir();
    let output = run(&mut seed_command(app.path(), dir.path(), "test", &[]));
    assert!(output.status.success(), "{}", stderr_of(&output));
}

/// Fix round: the mark is written before the user, so a stop between the two cannot leave a seed user that no seed owns. A
/// seed whose user is refused leaves the mark (a mark of a user that is not there does no harm).
#[test]
fn the_mark_of_a_user_comes_before_the_user() {
    let app = fixture_app();
    let seed = std::fs::read_to_string(app.path().join(DEMO_SEED)).unwrap();
    std::fs::write(app.path().join(DEMO_SEED), seed.replace("seed-password", "password")).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let output = fresh(app.path(), dir.path(), "test");
    assert!(!output.status.success());
    assert!(stderr_of(&output).contains("weak_password"), "{}", stderr_of(&output));
    let db = db_of(dir.path());
    assert!(table(&db, "users").is_empty(), "the user was refused");
    let ann = seed_user_id("ann@example.test");
    assert!(
        table(&db, "_seeded").iter().any(|mark| mark["collection"] == "users" && mark["id"] == ann.as_str()),
        "the mark of the user is there"
    );
    // The next good run works, although the mark is there and the user is not.
    std::fs::write(app.path().join(DEMO_SEED), seed).unwrap();
    report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(column(&table(&db, "users"), "id"), [ann]);
}

/// The set of the packages that a seed report names.
fn seeded_set(report: &serde_json::Value) -> std::collections::BTreeSet<String> {
    let seeded = report["seeded"].as_array().unwrap_or_else(|| panic!("no seeded list: {report}"));
    seeded.iter().map(|name| name.as_str().unwrap_or_else(|| panic!("{report}")).to_string()).collect()
}

/// The packages of the example app that have a seed.
fn example_seeds() -> std::collections::BTreeSet<String> {
    ["calendar", "contacts", "notes", "drive"].map(String::from).into()
}

/// X1: the seed of the example app runs in the environment `test` (3 notes) and in `dev` (10 more). The seed of `notes`
/// makes Ann; the seeds of `drive`, `calendar` and `contacts` make Ann with the same values, and Bob; `drive` makes Carl
/// too.
#[test]
fn the_example_seeds() {
    let app = common::example_copy();
    let test_dir = ferrobase_testlog::private_tempdir();
    let report = report_of(&fresh(app.path(), test_dir.path(), "test"));
    assert_eq!(seeded_set(&report), example_seeds(), "{report}");
    let db = db_of(test_dir.path());
    let mut users = column(&table(&db, "users"), "id");
    users.sort();
    let mut seeded = ["ann", "bob", "carl"].map(|name| seed_user_id(&format!("{name}@example.test")));
    seeded.sort();
    assert_eq!(users, seeded);
    let notes = table(&db, "notes_notes");
    assert_eq!(notes.len(), 3, "{notes:?}");
    assert!(notes.iter().all(|note| note["owner"] == json!(seed_user_id("ann@example.test"))), "{notes:?}");

    let dev_dir = ferrobase_testlog::private_tempdir();
    let report = report_of(&fresh(app.path(), dev_dir.path(), "dev"));
    assert_eq!(seeded_set(&report), example_seeds(), "{report}");
    assert_eq!(table(&db_of(dev_dir.path()), "notes_notes").len(), 13);
}

/// Fix round: a fresh run refuses a directory that holds a database already.
#[test]
fn a_fresh_run_refuses_a_directory_with_a_database() {
    let app = fixture_app();
    let dir = ferrobase_testlog::private_tempdir();
    report_of(&fresh(app.path(), dir.path(), "test"));
    let before = dump(&db_of(dir.path()));
    let output = fresh(app.path(), dir.path(), "test");
    assert!(!output.status.success());
    assert!(stderr_of(&output).contains("seed_dir_not_empty"), "{}", stderr_of(&output));
    assert_eq!(dump(&db_of(dir.path())), before, "the database is not changed");
}

/// Fix round: an asset that is no regular file (a FIFO) is refused with no open, which would block.
#[test]
fn an_asset_that_is_no_regular_file_is_refused() {
    let app = fixture_app();
    nix::unistd::mkfifo(&app.path().join("packages/demo/seed-assets/fifo"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    let seed = "import { defineSeed } from '@ferrobase/client/seed'\n\
        export default defineSeed(async (ctx) => {\n\
            let code = 'ok'\n\
            try { await ctx.assets.read('fifo') } catch (error) { code = String((error as { code?: string }).code) }\n\
            await ctx.put('demo/notes', { id: ctx.id('r'), title: 'asset:' + code })\n\
        })\n";
    std::fs::write(app.path().join(DEMO_SEED), seed).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    report_of(&fresh(app.path(), dir.path(), "test"));
    let titles = column(&table(&db_of(dir.path()), "demo_notes"), "title");
    assert!(titles.contains(&"asset:seed_asset_path".to_string()), "{titles:?}");
}

/// The demo seed with the title of `n1` from `convert.text` of the HTML `<p><word></p>`.
fn converting_seed(seed: &str, word: &str) -> String {
    let import = "import { defineSeed } from '@ferrobase/client/seed'\n";
    let converted = seed.replacen(import, &format!("{import}import {{ convert }} from 'ferrobase:server'\n"), 1).replacen(
        "title: 'first'",
        &format!("title: (await convert.text(new TextEncoder().encode('<p>{word}</p>'), {{ format: 'html' }})).text.trim()"),
        1,
    );
    assert!(converted.contains("convert.text") && converted.contains("import { convert }"), "the seed changed: {converted}");
    converted
}

/// Plan 2d-4: a seed may convert, as a job may. The fresh run and the in-place run each attach a convert service, so the
/// title of `n1` comes from `convert.text` in both. A run whose seed throws (`unavailable_here`) fails `report_of`.
#[test]
fn a_seed_converts_in_a_fresh_and_an_in_place_run() {
    let app = fixture_app();
    let dir = ferrobase_testlog::private_tempdir();
    let seed = std::fs::read_to_string(app.path().join(DEMO_SEED)).unwrap();
    let n1 = seed_row_id("demo", "test", "n1").unwrap();
    std::fs::write(app.path().join(DEMO_SEED), converting_seed(&seed, "fresh")).unwrap();
    report_of(&fresh(app.path(), dir.path(), "test"));
    let db = db_of(dir.path());
    assert_eq!(row(&db, "demo_notes", &n1).unwrap()["title"], "fresh");
    std::fs::write(app.path().join(DEMO_SEED), converting_seed(&seed, "placed")).unwrap();
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!(report["state"], "done", "{report}");
    assert_eq!(row(&db, "demo_notes", &n1).unwrap()["title"], "placed");
}

/// The seed dates of `n1` (plan seed dates, Task 4): the fixture seed puts `due: ctx.clock.at('+1d10m')`,
/// `start: ctx.clock.dayAt({ months: -3, day: 1 })` and `anchor: ctx.clock.day`.
mod dates {
    use super::*;
    use common::seed::{DUE_APRIL_2_MINUS_300, DUE_APRIL_2_PLUS_60, DUE_MARCH_15_PLUS_60, dates_of, with_seed_clock};

    /// A run of `ferrobase-test seed-run` with `seed.clock = day` and `seed.utcOffsetMinutes = offset` in its environment.
    fn run_with(app: &Path, dir: &Path, more: &[&str], day: &str, offset: &str) {
        report_of(&run(with_seed_clock(&mut seed_command(app, dir, "test", more), day, offset)));
    }

    /// Requirement 6 and ruling 15: an in-place run with a later clock rewrites the dated row (a new `_version`), a run with
    /// the same clock changes nothing, and a run with another offset moves the moment and leaves the days.
    #[test]
    fn a_later_clock_rewrites_the_dated_rows() {
        let app = fixture_app();
        let dir = ferrobase_testlog::private_tempdir();
        let db = db_of(dir.path());
        run_with(app.path(), dir.path(), &[], "2026-03-15", "60");
        let (due, start, anchor, first) = dates_of(&db);
        // Three months before March 2026 is December 2025, day 1.
        assert_eq!((due, start.as_str(), anchor.as_str()), (DUE_MARCH_15_PLUS_60, "2025-12-01", "2026-03-15"));

        run_with(app.path(), dir.path(), &["--in-place"], "2026-04-02", "60");
        let (due, start, anchor, second) = dates_of(&db);
        // Three months before April 2026 is January 2026, day 1.
        assert_eq!((due, start.as_str(), anchor.as_str()), (DUE_APRIL_2_PLUS_60, "2026-01-01", "2026-04-02"));
        assert!(second > first, "the later clock gives a new version: {first} then {second}");

        run_with(app.path(), dir.path(), &["--in-place"], "2026-04-02", "60");
        let same = (DUE_APRIL_2_PLUS_60, "2026-01-01".to_string(), "2026-04-02".to_string(), second);
        assert_eq!(dates_of(&db), same, "the same clock changes nothing");

        run_with(app.path(), dir.path(), &["--in-place"], "2026-04-02", "-300");
        let (due, start, anchor, third) = dates_of(&db);
        assert_eq!(due - DUE_APRIL_2_PLUS_60, 6 * 3_600_000, "the offset moves the moment by 6 h");
        assert_eq!((due, start.as_str(), anchor.as_str()), (DUE_APRIL_2_MINUS_300, "2026-01-01", "2026-04-02"));
        assert!(third > second, "the other offset gives a new version: {second} then {third}");
    }
}
