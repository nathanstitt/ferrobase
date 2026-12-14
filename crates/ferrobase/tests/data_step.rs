//! The TypeScript data step of a migration (plan 1 of part 3b, Task 10b; ruling 2): `packages/<package>/migrations/
//! NNNN_<name>.data.ts` beside its SQL file, run right after the SQL of its migration, in the one migration
//! transaction, on a write runtime of the pool, with `sql` only.
//!
//! The tests run the real binary on a copy of `tests/fixtures/data-step`: the package `notes`, whose migration 0001 makes
//! `notes_notes` with two rows and whose migration 0002 adds the column `slug`, which its data step fills from the title.
//! No test sleeps or bounds a time; a process that does not end fails at the hang guard of `exit_output`.
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;

use std::path::Path;

use common::{PUBLIC_URL, copy_dir, exit_output, ferrobase, serve_command, serve_command_public, start_app, wait_guarded};
use ferrobase_sync::test_support::HANG_GUARD;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/data-step");
const MIGRATIONS: &str = "packages/notes/migrations";
const STEP: &str = "packages/notes/migrations/0002_titles.data.ts";

/// A copy of the fixture with a link to the example's `node_modules` (the schema imports `@ferrobase/client/schema`).
fn fixture_app() -> tempfile::TempDir {
    let app = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), app.path());
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    app
}

const SCHEMA: &str = "packages/notes/schema.ts";

/// The copy of the fixture with migration 0001 only: the second migration, its data step and the field `slug` of the
/// schema are not there yet (`held` has them).
fn app_with_the_first_migration_only() -> (tempfile::TempDir, tempfile::TempDir) {
    let app = fixture_app();
    let held = tempfile::tempdir().unwrap();
    for name in ["0002_titles.sql", "0002_titles.data.ts"] {
        std::fs::rename(app.path().join(MIGRATIONS).join(name), held.path().join(name)).unwrap();
    }
    let schema = std::fs::read_to_string(app.path().join(SCHEMA)).unwrap();
    std::fs::write(held.path().join("schema.ts"), &schema).unwrap();
    std::fs::write(app.path().join(SCHEMA), schema.replace("            slug: text(),\n", "")).unwrap();
    (app, held)
}

/// Puts the second migration and the field `slug` back, with the text `step` as the data step (`None`: the fixture's own).
fn put_the_second_migration_back(app: &Path, held: &Path, step: Option<&str>) {
    std::fs::rename(held.join("schema.ts"), app.join(SCHEMA)).unwrap();
    std::fs::rename(held.join("0002_titles.sql"), app.join(MIGRATIONS).join("0002_titles.sql")).unwrap();
    match step {
        Some(text) => std::fs::write(app.join(STEP), text).unwrap(),
        None => std::fs::rename(held.join("0002_titles.data.ts"), app.join(STEP)).unwrap(),
    }
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap()
}

/// The `(id, title, slug)` of each note, in id order.
fn notes(data: &Path) -> Vec<(String, String, Option<String>)> {
    database(data)
        .prepare("SELECT id, title, slug FROM notes_notes ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn titles(data: &Path) -> Vec<String> {
    database(data)
        .prepare("SELECT title FROM notes_notes ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn applied(data: &Path) -> Vec<String> {
    database(data)
        .prepare("SELECT name FROM _migrations WHERE package = 'notes' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn columns(data: &Path) -> Vec<String> {
    database(data)
        .prepare("SELECT name FROM pragma_table_info('notes_notes') ORDER BY cid")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn database_id(data: &Path) -> i64 {
    database(data).query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |row| row.get(0)).unwrap()
}

/// Starts the server on `app` and `data`, and stops it in order (SIGTERM), which keeps the database id.
fn start_and_stop(app: &Path, data: &Path) {
    let mut server = start_app(app, data);
    let pid = nix::unistd::Pid::from_raw(i32::try_from(server.child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    let status = wait_guarded(&mut server.child).unwrap_or_else(|message| panic!("{message}"));
    assert!(status.success(), "SIGTERM ends serve with success: {status:?}");
}

/// The stderr of a start that must fail, and the exit code 1.
fn start_fails(app: &Path, data: &Path) -> String {
    let output = exit_output(&mut serve_command(app, data));
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    stderr
}

/// D1: the step reads the rows that the SQL of the same migration left and fills the new column, in the one migration
/// transaction.
#[test]
fn a_data_step_fills_a_column_in_the_migration_transaction() {
    let app = fixture_app();
    let data = tempfile::tempdir().unwrap();
    start_and_stop(app.path(), data.path());
    assert_eq!(
        notes(data.path()),
        [
            ("0000000000000000000000000A".to_string(), "Hello World".to_string(), Some("hello-world".to_string())),
            ("0000000000000000000000000B".to_string(), "  A  Second Note! ".to_string(), Some("a-second-note".to_string())),
        ]
    );
    assert_eq!(applied(data.path()), ["0001_init.sql", "0002_titles.sql"]);
}

/// D2: a step that throws after one update rolls the whole start back: the SQL of its migration too.
#[test]
fn a_data_step_that_throws_rolls_the_whole_start_back() {
    let (app, held) = app_with_the_first_migration_only();
    let data = tempfile::tempdir().unwrap();
    start_and_stop(app.path(), data.path());
    assert_eq!(columns(data.path()), ["id", "title", "_version", "_seq"]);
    let throwing = "export default {
    async up({ sql }) {
        await sql`UPDATE notes_notes SET title = 'changed' WHERE id = '0000000000000000000000000A'`
        throw new Error('the step broke')
    },
}
";
    put_the_second_migration_back(app.path(), held.path(), Some(throwing));
    let stderr = start_fails(app.path(), data.path());
    for needle in ["notes", "0002_titles.data.ts", "the step broke"] {
        assert!(stderr.contains(needle), "missing {needle:?} in: {stderr}");
    }
    assert_eq!(columns(data.path()), ["id", "title", "_version", "_seq"], "the SQL of the migration rolled back too");
    assert_eq!(applied(data.path()), ["0001_init.sql"]);
    assert_eq!(titles(data.path())[0], "Hello World", "the update of the step rolled back");
}

/// D3: a step has `sql` only. `db`, `kv` and `fetch` refuse with `unavailable_here`; DDL through `sql` is `forbidden_sql`;
/// a table whose name starts with `_` is `forbidden_sql` too.
#[test]
fn a_data_step_has_sql_only_and_no_ddl() {
    let (app, held) = app_with_the_first_migration_only();
    let data = tempfile::tempdir().unwrap();
    start_and_stop(app.path(), data.path());
    let probing = "import { db, kv } from 'ferrobase:server'

export default {
    async up({ sql }) {
        const seen: string[] = []
        const tries: [string, () => Promise<unknown>][] = [
            ['db.get', () => db.get('notes/notes', '0000000000000000000000000A')],
            ['kv.get', () => kv.get('key')],
            ['fetch', () => fetch('http://127.0.0.1:9/')],
            ['ddl', () => sql`CREATE TABLE notes_other (a TEXT)`],
            ['internal', () => sql`SELECT * FROM _migrations`],
        ]
        for (const [name, run] of tries) {
            try {
                await run()
                seen.push(`${name}: allowed`)
            } catch (error) {
                seen.push(`${name}: ${(error as { code?: string }).code ?? String(error)}`)
            }
        }
        throw new Error(seen.join('; '))
    },
}
";
    put_the_second_migration_back(app.path(), held.path(), Some(probing));
    let stderr = start_fails(app.path(), data.path());
    for needle in
        ["db.get: unavailable_here", "kv.get: unavailable_here", "fetch: unavailable_here", "ddl: forbidden_sql", "internal: forbidden_sql"]
    {
        assert!(stderr.contains(needle), "missing {needle:?} in: {stderr}");
    }
}

/// D4: a start that ran a data step gives the database a new id, so each client takes new snapshots; a start with no
/// pending migration keeps it (an orderly stop keeps the id).
#[test]
fn a_start_that_ran_a_data_step_has_a_new_database_id_and_a_start_with_none_keeps_it() {
    let (app, held) = app_with_the_first_migration_only();
    let data = tempfile::tempdir().unwrap();
    start_and_stop(app.path(), data.path());
    let before = database_id(data.path());
    start_and_stop(app.path(), data.path());
    assert_eq!(database_id(data.path()), before, "a start with nothing pending keeps the id");

    put_the_second_migration_back(app.path(), held.path(), None);
    start_and_stop(app.path(), data.path());
    let after = database_id(data.path());
    assert_ne!(after, before, "a start that ran a data step writes a new id");
    start_and_stop(app.path(), data.path());
    assert_eq!(database_id(data.path()), after, "the twin: a start with nothing pending keeps the id");
}

/// The sealed sets of `<data>/backups/pre-migration`, and the `owner` of each manifest.
fn pre_migration_owners(data: &Path) -> Vec<String> {
    let sets = data.join("backups/pre-migration/sets");
    let mut owners: Vec<(String, String)> = std::fs::read_dir(&sets)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|set| set.join("seal").is_file())
        .map(|set| {
            let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(set.join("manifest.json")).unwrap()).unwrap();
            (set.file_name().unwrap().to_string_lossy().into_owned(), manifest["owner"].as_str().unwrap().to_string())
        })
        .collect();
    owners.sort();
    owners.into_iter().map(|(_, owner)| owner).collect()
}

/// Ruling 1 of the final review of 1e-6: a start that ran a data step gives the database a new id and keeps its backup
/// owner id, so the next migrating start makes its pre-migration set on the same target (it was `other_owner` when the
/// owner was the database id).
#[test]
fn a_migrating_start_after_a_data_step_still_owns_its_backups() {
    let (app, held) = app_with_the_first_migration_only();
    let data = tempfile::tempdir().unwrap();
    start_and_stop(app.path(), data.path());
    put_the_second_migration_back(app.path(), held.path(), None);
    let before = database_id(data.path());
    start_and_stop(app.path(), data.path());
    assert_ne!(database_id(data.path()), before, "the data step gave the database a new id");
    assert_eq!(pre_migration_owners(data.path()).len(), 1, "the start of the data step made a set first");

    let third = "-- ferrobase migration, format 1\n-- up\nINSERT INTO _meta (key, value) VALUES ('mk_third', 1);\n-- down\nDELETE FROM _meta WHERE key = 'mk_third';\n";
    std::fs::write(app.path().join(MIGRATIONS).join("0003_third.sql"), third).unwrap();
    start_and_stop(app.path(), data.path());
    let owners = pre_migration_owners(data.path());
    assert_eq!(owners.len(), 2, "the next migrating start made its set: {owners:?}");
    assert_eq!(owners[0], owners[1], "both sets have the one backup owner id");
}

/// D5: the checksum covers the data step: a change of an applied data step stops the start as a change of an applied
/// SQL file does.
#[test]
fn a_changed_data_step_of_an_applied_migration_stops_the_start() {
    let app = fixture_app();
    let data = tempfile::tempdir().unwrap();
    start_and_stop(app.path(), data.path());
    let path = app.path().join(STEP);
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("// a change\n");
    std::fs::write(&path, text).unwrap();
    let stderr = start_fails(app.path(), data.path());
    for needle in ["notes", "0002_titles.sql", "changed"] {
        assert!(stderr.contains(needle), "missing {needle:?} in: {stderr}");
    }
}

fn migrate_down(app: &Path, data: &Path, to: &str) -> std::process::Output {
    ferrobase(&["migrate", "down", "--app", app.to_str().unwrap(), "--data", data.to_str().unwrap(), "--package", "notes", "--to", to])
        .output()
        .unwrap()
}

/// D6: `migrate down` runs the `down` of the step before the SQL down section of its migration, and stops at a step with
/// no `down` with nothing changed.
#[test]
fn migrate_down_runs_the_down_of_the_step_and_stops_at_a_step_with_no_down() {
    // A step with no `down`: the migration cannot be reversed.
    let (app, held) = app_with_the_first_migration_only();
    let data = tempfile::tempdir().unwrap();
    start_and_stop(app.path(), data.path());
    let no_down = "export default {
    async up({ sql }) {
        await sql`UPDATE notes_notes SET slug = 'x' WHERE slug IS NULL`
    },
}
";
    put_the_second_migration_back(app.path(), held.path(), Some(no_down));
    start_and_stop(app.path(), data.path());
    let refused = migrate_down(app.path(), data.path(), "0001_init");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    for needle in ["notes", "0002_titles.data.ts", "down"] {
        assert!(stderr.contains(needle), "missing {needle:?} in: {stderr}");
    }
    assert_eq!(columns(data.path()), ["id", "title", "_version", "_seq", "slug"], "nothing changed");
    assert_eq!(applied(data.path()), ["0001_init.sql", "0002_titles.sql"]);

    // The step of the fixture has a `down`: it runs, then the SQL down section.
    let app = fixture_app();
    let data = tempfile::tempdir().unwrap();
    start_and_stop(app.path(), data.path());
    let reversed = migrate_down(app.path(), data.path(), "0001_init");
    assert_eq!(reversed.status.code(), Some(0), "{}", String::from_utf8_lossy(&reversed.stderr));
    assert_eq!(columns(data.path()), ["id", "title", "_version", "_seq"]);
    assert_eq!(applied(data.path()), ["0001_init.sql"]);
    assert_eq!(titles(data.path()), ["Hello World (down)", "  A  Second Note!  (down)"], "the down of the step ran before the SQL");
}

/// D8: the flag `--migration-step-limit-ms` reaches the pool of the start. The limit is the least one (1 ms), and the
/// statement of the step needs far more time on any machine (it counts to a billion): it is stopped, and the start fails
/// with the limit. The test asserts no time; the limit itself (a held clock, a statement with no end) is tested in
/// `ferrobase-js/tests/migration_step.rs`.
#[test]
fn the_flag_of_the_step_limit_reaches_the_pool_of_the_start() {
    let (app, held) = app_with_the_first_migration_only();
    let data = tempfile::tempdir().unwrap();
    start_and_stop(app.path(), data.path());
    let forever = "export default {
    async up({ sql }) {
        await sql`WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000000000) SELECT count(*) AS n FROM c`
    },
}
";
    put_the_second_migration_back(app.path(), held.path(), Some(forever));
    let mut command = serve_command_public(app.path(), data.path(), PUBLIC_URL);
    command.args(["--migration-step-limit-ms", "1"]);
    let output = exit_output(&mut command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr} (guard {HANG_GUARD:?})");
    for needle in ["notes", "0002_titles.data.ts", "--migration-step-limit-ms", "limit of 1 ms"] {
        assert!(stderr.contains(needle), "missing {needle:?} in: {stderr}");
    }
    assert_eq!(columns(data.path()), ["id", "title", "_version", "_seq"], "the SQL of the migration rolled back");
}
