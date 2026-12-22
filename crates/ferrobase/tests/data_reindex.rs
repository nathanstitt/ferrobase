//! `ferrobase data reindex --app <app> --data <dir> [--collection <address>] [--check] [--json]`: the check and the
//! repair of the search indexes (spec section 7.4). The check compares each index with the compiled schema (its
//! virtual table, its shadow tables and its triggers) and then with its rows; the repair makes every object again
//! from the schema and fills the index.
use crate::common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use common::{connect_as, example_copy, exit_output, ferrobase, start_app};
use ferrobase_data::{connection, engine, test_id};
use serde_json::{Value as Json, json};

const NOTES: &str = "notes_notes";
const AUTHORS: &str = "notes_authors";

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn file(data: &Path) -> PathBuf {
    data.join("db/data.sqlite")
}

/// A copy of the example and a data directory that a server made, with 20 notes of alice. No server holds it.
struct Fixture {
    app: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    fn app(&self) -> &Path {
        self.app.path()
    }

    fn data(&self) -> &Path {
        self.data.path()
    }

    /// Runs `statements` on a connection of its own, as another tool would.
    fn sql(&self, statements: &str) {
        connection::open(file(self.data())).unwrap().execute_batch(statements).unwrap_or_else(|e| panic!("{statements}: {e}"));
    }

    /// Gives the note `name` the title `title`, with bound values, as another tool would.
    fn retitle(&self, name: &str, title: &str) {
        let statement = r#"UPDATE "notes_notes" SET "title" = ?1 WHERE "id" = ?2"#;
        connection::open(file(self.data())).unwrap().execute(statement, [title, &test_id(name)]).unwrap();
    }

    fn reindex(&self, more: &[&str]) -> Run {
        reindex(self.app(), self.data(), more)
    }
}

fn fixture_of(app: tempfile::TempDir) -> Fixture {
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    // The owner of the rows below: a plain connection cannot write `users` (its triggers need the auth scope).
    let alice = test_id("alice");
    let created = common::auth_json(
        data.path(),
        &["create-user", "--id", &alice, "--email", "alice@example.test", "--role", "member", "--password-stdin"],
        "a long password of a test user\n",
    );
    assert_eq!(created["ok"], true, "{created}");
    let conn = connection::open(file(data.path())).unwrap();
    for n in 0..20 {
        conn.execute(
            r#"INSERT INTO "notes_notes" ("id", "owner", "private", "title") VALUES (?1, ?2, 0, ?3)"#,
            [test_id(&format!("n{n}")), test_id("alice"), format!("note {n} apple")],
        )
        .unwrap();
    }
    conn.execute(r#"INSERT INTO "notes_authors" ("id", "name", "user") VALUES (?1, 'Alice Liddell', ?1)"#, [test_id("alice")]).unwrap();
    Fixture { app, data }
}

/// The example: one search index, on `notes_notes`.
fn fixture() -> Fixture {
    fixture_of(example_copy())
}

/// The example with a second index, on the names of `notes_authors`, made by a generated migration.
fn two_indexes() -> Fixture {
    let app = example_copy();
    let schema = app.path().join("packages/notes/schema.ts");
    let source = std::fs::read_to_string(&schema).unwrap();
    let anchor = "            delete: (author) => eq(author.user, user.id),\n        },\n";
    assert!(source.contains(anchor), "the authors rules of the example");
    std::fs::write(&schema, source.replace(anchor, &format!("{anchor}        search: {{ fields: ['name'] }},\n"))).unwrap();
    let generated =
        exit_output(&mut ferrobase(&["migrate", "generate", "--app", text(app.path()), "--package", "notes", "--name", "author_search"]));
    assert_eq!(generated.status.code(), Some(0), "{}", String::from_utf8_lossy(&generated.stderr));
    fixture_of(app)
}

/// The result of one run of the command.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Json {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\n{}", self.stdout, self.stderr))
    }

    #[track_caller]
    fn assert(&self, code: i32, stdout: &str) {
        assert_eq!((self.code, self.stdout.as_str()), (Some(code), stdout), "stderr:\n{}", self.stderr);
    }
}

fn reindex(app: &Path, data: &Path, more: &[&str]) -> Run {
    let mut args = vec!["data", "reindex", "--app", text(app), "--data", text(data)];
    args.extend_from_slice(more);
    let output = exit_output(&mut ferrobase(&args));
    Run {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The ids of the notes whose title holds `word`, by the `IN` form of spec 8.4.
fn found(data: &Path, word: &str) -> Vec<String> {
    let conn = connection::open(file(data)).unwrap();
    assert_eq!(engine().names(NOTES).index, "_notes_notes:fts", "the index name of the statement below");
    let sql = r#"SELECT "id" FROM "notes_notes" WHERE "_doc" IN (SELECT rowid FROM "_notes_notes:fts" WHERE "_notes_notes:fts" MATCH ?1) ORDER BY "id""#;
    conn.prepare(sql).unwrap().query_map([word], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// Each file of a directory, below it at any depth, with its bytes.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(files(&path));
        } else {
            all.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
    all
}

/// The statement of the engine that drops the shadow table `shadow`: the last of its `reset` list that names it (the
/// first statement of the list drops the config table too, and makes it again).
fn drop_of<'a>(reset: &'a [String], shadow: &str) -> &'a str {
    reset.iter().rev().find(|statement| statement.contains(shadow)).expect("a drop of the shadow table")
}

/// Drops the update trigger of the notes index and changes a title.
fn break_the_trigger(fixture: &Fixture) {
    fixture.sql(&engine().names(NOTES).drop[2]);
    fixture.retitle("n3", "zebra");
}

#[test]
fn check_passes_on_a_good_index() {
    fixture().reindex(&["--check"]).assert(0, "ok notes_notes\n");
}

/// The check writes nothing, also when a crash left a WAL with a committed change: the command does not checkpoint
/// it on close, and it makes no wal-index file. The data directory is byte-equal before and after.
#[test]
fn check_writes_nothing_beside_a_wal_that_a_crash_left() {
    let fixture = fixture();
    let crashed = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(crashed.path().join("db")).unwrap();
    // The lock file of the data directory: the command takes it, and it holds no bytes.
    std::fs::write(crashed.path().join("lock"), b"").unwrap();
    let open = connection::open(file(fixture.data())).unwrap();
    open.execute_batch("PRAGMA wal_autocheckpoint = 0;").unwrap();
    open.execute_batch(&engine().names(NOTES).drop[2]).unwrap();
    open.execute(r#"UPDATE "notes_notes" SET "title" = 'zebra' WHERE "id" = ?1"#, [test_id("n3")]).unwrap();
    // The image of a crash: the database file and its WAL while the connection is still open.
    for suffix in ["", "-wal"] {
        std::fs::copy(format!("{}{suffix}", file(fixture.data()).display()), format!("{}{suffix}", file(crashed.path()).display()))
            .unwrap();
    }
    drop(open);
    let before = files(crashed.path());
    assert!(before.keys().any(|path| path.to_string_lossy().ends_with("-wal")), "the image has its WAL");
    let check = reindex(fixture.app(), crashed.path(), &["--check"]);
    assert_eq!(check.code, Some(1), "{}", check.stderr);
    assert!(check.stdout.starts_with("differs notes_notes: "), "the check reads the WAL: {}", check.stdout);
    assert!(files(crashed.path()) == before, "the check changed the data directory");
}

#[test]
fn a_dropped_trigger_differs_and_the_repair_makes_it_again() {
    let fixture = fixture();
    break_the_trigger(&fixture);
    fixture.reindex(&["--check"]).assert(1, "differs notes_notes: the trigger _notes_notes:fts_au is missing\n");
    fixture.reindex(&[]).assert(0, "reindexed notes_notes\n");
    fixture.reindex(&["--check"]).assert(0, "ok notes_notes\n");
    assert_eq!(found(fixture.data(), "zebra"), [test_id("n3")]);
    // The trigger is back: a new title is in the index.
    fixture.retitle("n4", "yak");
    assert_eq!(found(fixture.data(), "yak"), [test_id("n4")]);
    fixture.reindex(&["--check"]).assert(0, "ok notes_notes\n");
}

#[test]
fn a_changed_trigger_differs_and_the_repair_makes_it_again() {
    let fixture = fixture();
    fixture.sql(&engine().names(NOTES).drop[0]);
    fixture.sql(r#"CREATE TRIGGER "_notes_notes:fts_ai" AFTER INSERT ON "notes_notes" BEGIN SELECT 1; END;"#);
    fixture.reindex(&["--check"]).assert(1, "differs notes_notes: the trigger _notes_notes:fts_ai differs from the schema\n");
    fixture.reindex(&[]).assert(0, "reindexed notes_notes\n");
    fixture.reindex(&["--check"]).assert(0, "ok notes_notes\n");
}

#[test]
fn each_dropped_shadow_table_differs_and_the_repair_makes_the_index_again() {
    let names = engine().names(NOTES);
    assert_eq!(names.shadow_tables.len(), 4, "{:?}", names.shadow_tables);
    for shadow in names.shadow_tables {
        let fixture = fixture();
        fixture.sql(drop_of(&names.reset, &shadow));
        fixture.reindex(&["--check"]).assert(1, &format!("differs notes_notes: the shadow table {shadow} is missing\n"));
        fixture.reindex(&[]).assert(0, "reindexed notes_notes\n");
        fixture.reindex(&["--check"]).assert(0, "ok notes_notes\n");
        assert_eq!(found(fixture.data(), "apple").len(), 20, "{shadow}");
    }
}

/// 40 fixed bytes that are not the engine's (the text "garbage" repeated). Random bytes (`randomblob(40)`) made the
/// test depend on the draw: for some bytes FTS5 reads a huge size in the structure record and answers "out of memory"
/// where the test wants the check to say "differs".
const GARBAGE_BLOCKS: &str = r#"UPDATE "_notes_notes:fts_data" SET "block" = x'67617262616765676172626167656761726261676567617262616765676172626167656761726261' WHERE "id" > 10;"#;

/// The FTS5 data table of the notes index, which the statements of the garbage tests name.
fn assert_data_table() {
    assert_eq!(engine().names(NOTES).shadow_tables[0], "_notes_notes:fts_data");
}

/// Bytes that are not the engine's: the blocks of the index, and the record that describes their structure (the
/// block with id 10 in FTS5's data table). The bytes are fixed, so each run checks the same index. The structure
/// record has a cookie of 0, 1 level, 1 segment, a write counter of 0, and a level with no segment to merge and
/// 2147483647 segments: FTS5 reserves memory for that count before it compares it with the count of segments.
#[test]
fn garbage_blocks_and_a_garbage_structure_record_differ_and_the_repair_makes_the_index_again() {
    assert_data_table();
    let cases = [
        (
            "blocks",
            r#"UPDATE "_notes_notes:fts_data" SET "block" = X'A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5' WHERE "id" > 10;"#,
        ),
        ("structure", r#"UPDATE "_notes_notes:fts_data" SET "block" = X'000000000101000087FFFFFF7F' WHERE "id" = 10;"#),
    ];
    for (case, statement) in cases {
        let fixture = fixture();
        fixture.sql(statement);
        let check = fixture.reindex(&["--check"]);
        assert_eq!(
            (check.code, check.stdout.as_str()),
            (Some(1), "differs notes_notes: the index differs from the rows\n"),
            "{case}: {}",
            check.stderr
        );
        let repaired = fixture.reindex(&[]);
        assert_eq!((repaired.code, repaired.stdout.as_str()), (Some(0), "reindexed notes_notes\n"), "{case}: {}", repaired.stderr);
        fixture.reindex(&["--check"]).assert(0, "ok notes_notes\n");
        assert_eq!(found(fixture.data(), "apple").len(), 20, "{case}");
    }
}

#[test]
fn an_index_whose_table_was_dropped_gets_a_line() {
    let fixture = fixture();
    fixture.sql(r#"DROP TABLE "notes_notes";"#);
    let line = "error notes_notes: the table notes_notes does not exist\n";
    fixture.reindex(&["--check"]).assert(1, line);
    fixture.reindex(&[]).assert(1, line);
}

/// One index that fails does not stop the others: each gets its line, and the exit code is that of the worst.
#[test]
fn one_index_that_fails_does_not_stop_the_others() {
    let fixture = two_indexes();
    fixture.reindex(&["--check"]).assert(0, "ok notes_authors\nok notes_notes\n");
    fixture.sql(r#"DROP TABLE "notes_notes";"#);
    fixture.sql(&engine().names(AUTHORS).drop[2]);
    fixture.reindex(&["--check"]).assert(
        1,
        "differs notes_authors: the trigger _notes_authors:fts_au is missing\nerror notes_notes: the table notes_notes does not exist\n",
    );
    let json = fixture.reindex(&["--check", "--json"]);
    assert_eq!(json.code, Some(1));
    assert_eq!(
        json.json(),
        json!({"status": "error", "indexes": [
            {"table": AUTHORS, "status": "differs", "reasons": ["the trigger _notes_authors:fts_au is missing"]},
            {"table": NOTES, "status": "error", "message": "the table notes_notes does not exist"},
        ]})
    );
    fixture.reindex(&[]).assert(1, "reindexed notes_authors\nerror notes_notes: the table notes_notes does not exist\n");
    fixture.reindex(&["--check", "--collection", "notes/authors"]).assert(0, "ok notes_authors\n");
}

/// An index in the database that the schema does not declare: the command does not decide about it (a migration
/// does), so it gets an error line in both modes.
#[test]
fn an_index_that_the_schema_does_not_declare_gets_a_line() {
    let fixture = two_indexes();
    let plain = example_copy();
    let line = "error notes_authors: the schema declares no search index on notes_authors\n";
    reindex(plain.path(), fixture.data(), &["--check"]).assert(1, &format!("{line}ok notes_notes\n"));
    reindex(plain.path(), fixture.data(), &[]).assert(1, &format!("{line}reindexed notes_notes\n"));
}

#[test]
fn one_collection_only() {
    let both = two_indexes();
    both.reindex(&["--collection", "notes/notes", "--check"]).assert(0, "ok notes_notes\n");
    both.reindex(&["--collection", "notes/notes"]).assert(0, "reindexed notes_notes\n");

    let plain = fixture();
    let no_index = plain.reindex(&["--collection", "notes/authors"]);
    assert_eq!(no_index.code, Some(1));
    assert!(no_index.stderr.lines().any(|l| l == "error: the collection notes/authors has no search index"), "{}", no_index.stderr);
    assert_eq!(no_index.stdout, "");

    let bad = plain.reindex(&["--collection", "Not An Address"]);
    assert_eq!(bad.code, Some(1));
    assert!(bad.stderr.lines().any(|l| l.starts_with("error: ") && l.contains("Not An Address")), "{}", bad.stderr);
    assert_eq!(bad.stdout, "");
}

#[test]
fn json_output() {
    let fixture = fixture();
    let ok = fixture.reindex(&["--check", "--json"]);
    assert_eq!(ok.code, Some(0), "{}", ok.stderr);
    assert_eq!(ok.json(), json!({"status": "ok", "indexes": [{"table": NOTES, "status": "ok"}]}));
    break_the_trigger(&fixture);
    let differs = fixture.reindex(&["--check", "--json"]);
    assert_eq!(differs.code, Some(1), "{}", differs.stderr);
    assert_eq!(
        differs.json(),
        json!({"status": "differs", "indexes": [{"table": NOTES, "status": "differs", "reasons": ["the trigger _notes_notes:fts_au is missing"]}]})
    );
    let repaired = fixture.reindex(&["--json"]);
    assert_eq!(repaired.code, Some(0), "{}", repaired.stderr);
    assert_eq!(repaired.json(), json!({"status": "reindexed", "indexes": [{"table": NOTES, "status": "reindexed"}]}));
    let error = fixture.reindex(&["--collection", "notes/authors", "--json"]);
    assert_eq!(error.code, Some(1));
    assert_eq!(error.json(), json!({"status": "error", "message": "the collection notes/authors has no search index"}));
}

/// A schema with no search index: no line, and exit 0.
#[test]
fn a_schema_with_no_index_exits_0_with_no_line() {
    let app = example_copy();
    let schema = app.path().join("packages/notes/schema.ts");
    let source = std::fs::read_to_string(&schema).unwrap();
    let without =
        source.replace("        // The search box of the page searches the titles.\n        search: { fields: ['title'] },\n", "");
    assert_ne!(without, source, "the example declares a search index");
    std::fs::write(&schema, without).unwrap();
    let generated =
        exit_output(&mut ferrobase(&["migrate", "generate", "--app", text(app.path()), "--package", "notes", "--name", "no_search"]));
    assert_eq!(generated.status.code(), Some(0), "{}", String::from_utf8_lossy(&generated.stderr));
    let fixture = fixture_of(app);
    fixture.reindex(&[]).assert(0, "");
    fixture.reindex(&["--check"]).assert(0, "");
    let json = fixture.reindex(&["--check", "--json"]);
    assert_eq!(json.json(), json!({"status": "ok", "indexes": []}));
}

#[tokio::test]
async fn the_command_is_refused_while_a_server_holds_the_directory() {
    let fixture = fixture();
    let server = start_app(fixture.app(), fixture.data());
    for more in [&[][..], &["--check"][..]] {
        let refused = fixture.reindex(more);
        assert_eq!(refused.code, Some(1), "{more:?}");
        assert!(refused.stderr.contains("another ferrobase server") && refused.stderr.contains(text(fixture.data())), "{}", refused.stderr);
        assert_eq!(refused.stdout, "");
    }
    // The server still serves: a client connects.
    drop(connect_as(server.port(), fixture.data(), "alice", None).await);
    drop(server);
    fixture.reindex(&["--check"]).assert(0, "ok notes_notes\n");
}

#[test]
fn a_directory_with_no_database_is_an_error() {
    let app = example_copy();
    let empty = ferrobase_testlog::private_tempdir();
    let missing = reindex(app.path(), empty.path(), &["--check"]);
    assert_eq!(missing.code, Some(1));
    assert!(missing.stderr.contains("db/data.sqlite"), "{}", missing.stderr);
    assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0, "the command makes nothing");
}

// ---- Damaged objects that the review of Task 22 found ----

/// The objects of the database (type, name, SQL), in name order.
fn objects(data: &Path) -> Vec<(String, String, Option<String>)> {
    let conn = connection::open(file(data)).unwrap();
    conn.prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The objects whose name holds `part`.
fn objects_of(data: &Path, part: &str) -> Vec<(String, String, Option<String>)> {
    objects(data).into_iter().filter(|(_, name, _)| name.contains(part)).collect()
}

/// After a check that does not pass, the repair makes the index again and the next check passes.
#[track_caller]
fn repaired(fixture: &Fixture, ok: &str, reindexed: &str) {
    let check = fixture.reindex(&["--check"]);
    assert_eq!(check.code, Some(1), "the damage must fail the check: {}\n{}", check.stdout, check.stderr);
    fixture.reindex(&[]).assert(0, reindexed);
    fixture.reindex(&["--check"]).assert(0, ok);
    assert_eq!(found(fixture.data(), "apple").len(), 20);
}

/// A config table with a wrong version, or with a wrong shape, does not keep FTS5 from dropping its table: the repair
/// makes the config table again before it drops the index.
#[test]
fn a_damaged_config_table_is_repaired() {
    assert_eq!(engine().names(NOTES).shadow_tables[3], "_notes_notes:fts_config");
    let version = two_indexes();
    version.sql(r#"UPDATE "_notes_notes:fts_config" SET "v" = 99 WHERE "k" = 'version';"#);
    repaired(&version, "ok notes_authors\nok notes_notes\n", "reindexed notes_authors\nreindexed notes_notes\n");
    let shape = fixture();
    shape.sql(r#"DROP TABLE "_notes_notes:fts_config"; CREATE TABLE "_notes_notes:fts_config"("x");"#);
    repaired(&shape, "ok notes_notes\n", "reindexed notes_notes\n");
}

/// An object of another type with the name of a shadow table (here a view) is removed by the repair.
#[test]
fn a_view_in_place_of_a_shadow_table_is_repaired() {
    let shadows = engine().names(NOTES).shadow_tables;
    let replaced = [
        r#"DROP TABLE "_notes_notes:fts_data"; CREATE VIEW "_notes_notes:fts_data" AS SELECT 1 AS "id";"#,
        r#"DROP TABLE "_notes_notes:fts_idx"; CREATE VIEW "_notes_notes:fts_idx" AS SELECT 1 AS "id";"#,
        r#"DROP TABLE "_notes_notes:fts_docsize"; CREATE VIEW "_notes_notes:fts_docsize" AS SELECT 1 AS "id";"#,
        r#"DROP TABLE "_notes_notes:fts_config"; CREATE VIEW "_notes_notes:fts_config" AS SELECT 1 AS "id";"#,
    ];
    assert_eq!(shadows.len(), replaced.len());
    for (shadow, statement) in shadows.iter().zip(replaced) {
        assert!(statement.contains(shadow.as_str()), "{shadow}");
        let fixture = fixture();
        fixture.sql(statement);
        fixture.reindex(&["--check"]).assert(1, &format!("differs notes_notes: the shadow table {shadow} is missing\n"));
        fixture.reindex(&[]).assert(0, "reindexed notes_notes\n");
        fixture.reindex(&["--check"]).assert(0, "ok notes_notes\n");
        assert!(objects_of(fixture.data(), shadow).iter().all(|(kind, _, _)| kind == "table"), "{shadow}");
    }
}

/// Two shadow tables gone at once, the config table among them.
#[test]
fn two_dropped_shadow_tables_are_repaired() {
    assert_eq!(engine().names(NOTES).index, "_notes_notes:fts");
    let fixture = fixture();
    fixture.sql(r#"DROP TABLE "_notes_notes:fts_config"; DROP TABLE "_notes_notes:fts_docsize";"#);
    fixture.reindex(&["--check"]).assert(
        1,
        "differs notes_notes: the shadow table _notes_notes:fts_docsize is missing; the shadow table _notes_notes:fts_config is missing\n",
    );
    repaired(&fixture, "ok notes_notes\n", "reindexed notes_notes\n");
}

/// A repair that fails in the middle (the trigger of the schema names a column that the table lost) rolls back the
/// objects of that index only, and the other index is made again.
#[test]
fn a_repair_that_fails_rolls_back_its_index_only() {
    let fixture = two_indexes();
    fixture.sql(r#"ALTER TABLE "notes_notes" RENAME COLUMN "title" TO "heading";"#);
    let before = objects_of(fixture.data(), NOTES);
    let repair = fixture.reindex(&[]);
    assert_eq!(repair.code, Some(1), "{}", repair.stderr);
    assert!(repair.stdout.starts_with("reindexed notes_authors\nerror notes_notes: "), "{}", repair.stdout);
    assert_eq!(objects_of(fixture.data(), NOTES), before, "the objects of notes_notes are as they were");
    fixture.reindex(&["--check", "--collection", "notes/authors"]).assert(0, "ok notes_authors\n");
}

/// The check writes nothing beside the WAL and the wal-index file of a crash, with an intact index and with garbage
/// blocks in the WAL only, also with `--json`.
#[test]
fn check_writes_nothing_beside_a_crash_image_with_its_wal_index() {
    let image = |fixture: &Fixture, statement: &str| {
        let crashed = ferrobase_testlog::private_tempdir();
        std::fs::create_dir_all(crashed.path().join("db")).unwrap();
        std::fs::write(crashed.path().join("lock"), b"").unwrap();
        let open = connection::open(file(fixture.data())).unwrap();
        open.execute_batch("PRAGMA wal_autocheckpoint = 0;").unwrap();
        open.execute_batch(statement).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let from = format!("{}{suffix}", file(fixture.data()).display());
            if Path::new(&from).exists() {
                std::fs::copy(&from, format!("{}{suffix}", file(crashed.path()).display())).unwrap();
            }
        }
        drop(open);
        crashed
    };
    let intact = fixture();
    let crashed = image(&intact, r#"UPDATE "notes_notes" SET "title" = 'walword' WHERE rowid = 3;"#);
    let before = files(crashed.path());
    assert!(before.keys().any(|path| path.to_string_lossy().ends_with("-shm")), "the image has its wal-index");
    reindex(intact.app(), crashed.path(), &["--check"]).assert(0, "ok notes_notes\n");
    assert!(files(crashed.path()) == before, "the check of an intact index changed the data directory");

    let garbage = fixture();
    assert_data_table();
    let crashed = image(&garbage, GARBAGE_BLOCKS);
    let before = files(crashed.path());
    reindex(garbage.app(), crashed.path(), &["--check"]).assert(1, "differs notes_notes: the index differs from the rows\n");
    assert!(files(crashed.path()) == before, "the check of a damaged index changed the data directory");
    assert_eq!(reindex(garbage.app(), crashed.path(), &["--check", "--json"]).code, Some(1));
    assert!(files(crashed.path()) == before, "the check with --json changed the data directory");
}
