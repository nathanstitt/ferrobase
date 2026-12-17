//! The seed run in the binary (plan 4d, Task 6): `ferrobase-test seed-run` makes a fresh database or seeds the database of a
//! directory in place. The fixture `tests/fixtures/seed` has the packages `demo` and `extra`. No test sleeps or bounds a
//! time; a process that does not end fails at the hang guard of `exit_output`.
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;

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
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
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
    let dir = tempfile::tempdir().unwrap();
    let stderr = stderr_of(&fresh(app.path(), dir.path(), "test"));
    let ran = seed_ran(&stderr);
    assert_eq!(ran.len(), 2, "{stderr}");
    assert!(ran[0].contains("package=demo") && ran[1].contains("package=extra"), "{stderr}");

    let renamed = fixture_app();
    std::fs::rename(renamed.path().join("packages/extra"), renamed.path().join("packages/aextra")).unwrap();
    let manifest = renamed.path().join("packages/aextra/manifest.ts");
    std::fs::write(&manifest, std::fs::read_to_string(&manifest).unwrap().replace("name: 'extra'", "name: 'aextra'")).unwrap();
    let other = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
    let output = fresh(app.path(), dir.path(), "test");
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    assert!(stderr.contains("seed_job_failed") && stderr.contains("demo/log"), "{stderr}");
    let jobs = table(&db_of(dir.path()), "_jobs");
    assert!(jobs.iter().all(|job| job["state"] == "failed" && job["attempts"] == 1), "{jobs:?}");
}

/// R5: `seed.clock = today` starts `Date` at the midnight of the day of the system; the ids do not change.
#[test]
fn today_dates() {
    let app = fixture_app();
    let (fixed, today) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    report_of(&fresh(app.path(), fixed.path(), "test"));
    let mut command = seed_command(app.path(), today.path(), "test", &["--test-system-now-ms", "1799000123456"]);
    command.env("FERROBASE_SEED_CLOCK", "today");
    report_of(&run(&mut command));
    let notes = table(&db_of(today.path()), "demo_notes");
    for note in &notes {
        let stamp = note["stamp"].as_i64().unwrap();
        assert!((1_798_934_400_000..=1_798_934_401_000).contains(&stamp), "{note:?}");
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
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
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
    let dir = tempfile::tempdir().unwrap();
    let args = ["create-user", "--email", "ann@example.test", "--role", "member", "--password-stdin"];
    let weak = common::auth_json(dir.path(), &args, "password\n");
    assert_eq!(weak["error"]["code"], "weak_password", "{weak}");
    let good = common::auth_json(dir.path(), &args, "seed-password\n");
    assert_eq!(good["ok"], true, "{good}");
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
    let dir = tempfile::tempdir().unwrap();
    report_of(&fresh(app.path(), dir.path(), "test"));
    (app, dir)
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
    assert!(stderr.contains("seed_failed") && stderr.contains("partly re-seeded"), "{stderr}");
    let n1 = seed_row_id("demo", "test", "n1").unwrap();
    assert_eq!(row(&db, "demo_notes", &n1).unwrap()["title"], "first-b");
    assert_eq!(table(&db, "demo_notes").len(), 3, "nothing is deleted");
    assert!(table(&db, "_seed_runs").iter().any(|run| run["run"] == 2 && run["state"] == "failed"));

    std::fs::write(app.path().join(EXTRA_SEED), extra).unwrap();
    let report = report_of(&in_place(app.path(), dir.path(), "test"));
    assert_eq!((report["run"].as_i64(), report["state"].as_str()), (Some(3), Some("done")), "{report}");

    let reference = tempfile::tempdir().unwrap();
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
    }
    let mut command = seed_command(app.path(), dir.path(), "test", &["--in-place"]);
    command.env("RUST_LOG", "debug");
    let output = run(&mut command);
    report_of(&output);
    assert_eq!(row(&db, "users", &ann).unwrap()["email"], "ann@example.test");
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
    let dir = tempfile::tempdir().unwrap();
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
