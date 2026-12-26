//! The commands `migrate generate | check | status | down` and `schema print`, run as the real binary
//! on copies of the example app. Exit codes: 0 success, 1 failure, 2 a usage error (clap), 3 a change
//! that needs a decision.
use crate::common;

use std::path::Path;

use common::{EXAMPLE, connect_as, example_copy, exit_output, ferrobase, manifest::write_manifest, start_app, start_app_with, token_for};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

/// The result of one run of the binary.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The one JSON document on stdout.
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\n{}", self.stdout, self.stderr))
    }

    fn assert_code(&self, code: i32) -> &Run {
        assert_eq!(self.code, Some(code), "stdout:\n{}\nstderr:\n{}", self.stdout, self.stderr);
        self
    }
}

fn run(args: &[&str]) -> Run {
    let output = ferrobase(args).output().unwrap();
    Run { code: output.status.code(), stdout: String::from_utf8(output.stdout).unwrap(), stderr: String::from_utf8(output.stderr).unwrap() }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The entry of the package `notes` in the JSON of `migrate status`. The example has more packages (`calendar`,
/// `contacts`, `drive` and their peer `dav`), so the place of `notes` in the list is not fixed.
fn notes_status(status: &Value) -> &Value {
    let packages = status["packages"].as_array().unwrap_or_else(|| panic!("no packages: {status}"));
    packages.iter().find(|entry| entry["package"] == "notes").unwrap_or_else(|| panic!("no notes: {status}"))
}

/// Reverses each migration of `drive` in `data`. `drive` requires `notes` (it gives an entry to the slot `notes.cards`
/// and imports the emoji normalizer of `notes`), so a `down` of `notes` is refused with `package_required_by` while
/// `drive` has applied migrations.
fn reverse_drive(app: &Path, data: &Path) {
    migrate("down", app, &["--data", text(data), "--package", "drive", "--to", "none"]).assert_code(0);
}

/// `migrate <command> --app <app>` and the other arguments.
fn migrate(command: &str, app: &Path, args: &[&str]) -> Run {
    let mut all = vec!["migrate", command, "--app", text(app)];
    all.extend_from_slice(args);
    run(&all)
}

fn generate(app: &Path, args: &[&str]) -> Run {
    let mut all = vec!["--package", "notes"];
    all.extend_from_slice(args);
    migrate("generate", app, &all)
}

const SCHEMA: &str = "packages/notes/schema.ts";
const MIGRATIONS: &str = "packages/notes/migrations";

/// Replaces `from` with `to` in the notes schema of `app`; `from` must be there.
fn edit_schema(app: &Path, from: &str, to: &str) {
    let path = app.join(SCHEMA);
    let source = std::fs::read_to_string(&path).unwrap();
    assert!(source.contains(from), "{from:?} is not in {SCHEMA}");
    std::fs::write(&path, source.replace(from, to)).unwrap();
}

const PRIVATE: &str = "private: bool({ required: true }),";

/// The first words of the import line of the notes schema: a test adds a field builder after them. The schema imports
/// `int` already (the field `note_count` of plan 2, Task 8).
const IMPORT: &str = "import { and, bool,";

/// The released migration files of the example's notes package, in order.
const RELEASED: [&str; 5] = ["0001_init.sql", "0002_seq.sql", "0003_authors.sql", "0004_search.sql", "0005_author_note_count.sql"];

/// The last released migration of the example's notes package, with no `.sql`.
const LAST: &str = "0005_author_note_count";

fn add_pinned(app: &Path) {
    edit_schema(app, PRIVATE, &format!("{PRIVATE}\n            pinned: bool({{ default: false }}),"));
}

/// The file names in the notes migrations directory of `app`, sorted.
fn migration_files(app: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(app.join(MIGRATIONS)).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// A note of alice through the WebSocket, with the test id of `id`.
async fn write_note(port: u16, data: &Path, id: &str, title: &str) {
    let (mut alice, _) = connect_as(port, data, "alice", None).await;
    let row = json!({"id": test_id(id), "title": title, "private": false, "owner": test_id("alice")});
    let ok = alice.write("w1", json!([{"op": "insert", "collection": "notes/notes", "row": row}])).await;
    assert_eq!(ok["ok"], true, "{ok}");
}

/// The rows of `notes/notes` that bob reads through the WebSocket.
async fn read_notes(port: u16, data: &Path) -> Vec<Value> {
    let (mut bob, _) = connect_as(port, data, "bob", None).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    loop {
        let message = bob.next().await;
        if message["t"] == "snapshot" {
            return message["rows"].as_array().unwrap().clone();
        }
    }
}

// ---- generate ----

#[test]
fn generate_on_the_unchanged_example_prints_no_changes_and_writes_nothing() {
    let app = example_copy();
    let before = migration_files(app.path());
    let plain = generate(app.path(), &["--name", "nothing"]);
    plain.assert_code(0);
    assert_eq!(plain.stdout, "no changes\n");
    assert_eq!(plain.stderr, "", "the log is quiet on success");
    let json = generate(app.path(), &["--name", "nothing", "--json"]);
    json.assert_code(0);
    assert_eq!(json.json(), json!({"status": "no_changes"}));
    assert_eq!(migration_files(app.path()), before);
}

#[test]
fn generate_writes_the_next_migration_and_prints_its_path() {
    let app = example_copy();
    add_pinned(app.path());
    let written = generate(app.path(), &["--name", "add_pinned", "--json"]);
    written.assert_code(0);
    assert_eq!(
        written.json(),
        json!({
            "status": "written",
            "path": "packages/notes/migrations/0006_add_pinned.sql",
            "statements": 1,
            "losesOnUp": [],
            "losesOnDown": ["notes_notes.pinned"],
            "down": "written",
            "downOmittedReason": null,
            "fills": [],
            // The down rebuilds `notes_notes` to drop the column, which fills its search index again.
            "downFills": ["notes_notes"],
        })
    );
    assert_eq!(written.stderr, "");
    let file = std::fs::read_to_string(app.path().join(MIGRATIONS).join("0006_add_pinned.sql")).unwrap();
    assert!(file.starts_with("-- ferrobase migration, format 1\n-- up\nALTER TABLE \"notes_notes\" ADD COLUMN \"pinned\""), "{file}");

    // The next one gets 0007; the path is printed relative to the app.
    edit_schema(app.path(), "pinned: bool({ default: false }),", "pinned: bool({ default: false }),\n            stars: int(),");
    let plain = generate(app.path(), &["--name", "add_stars"]);
    plain.assert_code(0);
    assert_eq!(plain.stdout, "packages/notes/migrations/0007_add_stars.sql\n");
    assert_eq!(migration_files(app.path()), [&RELEASED[..], &["0006_add_pinned.sql", "0007_add_stars.sql"]].concat());
}

/// The example's `notes` has a search, made by its migration `0004_search.sql`. Without that file (and the file after
/// it, so that the numbers have no gap), the command writes the index, its triggers and its fill again, and names the
/// fill. The note is on stderr with the other warnings of `generate`: stdout holds only the path.
#[test]
fn generate_writes_the_search_index_and_names_its_fill() {
    let fill = "fills the search index of notes_notes: it reads every row of the table";
    let with_search = |app: &Path| {
        for file in ["0004_search.sql", "0005_author_note_count.sql"] {
            std::fs::remove_file(app.join(MIGRATIONS).join(file)).unwrap();
        }
    };

    let app = example_copy();
    with_search(app.path());
    let plain = generate(app.path(), &["--name", "search"]);
    plain.assert_code(0);
    assert_eq!(plain.stdout, "packages/notes/migrations/0004_search.sql\n");
    assert!(plain.stderr.lines().any(|line| line.ends_with(fill)), "{}", plain.stderr);
    let file = std::fs::read_to_string(app.path().join(MIGRATIONS).join("0004_search.sql")).unwrap();
    assert!(file.contains("CREATE VIRTUAL TABLE \"_notes_notes:fts\""), "{file}");
    migrate("check", app.path(), &[]).assert_code(0);

    let app = example_copy();
    with_search(app.path());
    let json = generate(app.path(), &["--name", "search", "--json"]);
    json.assert_code(0);
    assert_eq!(json.json()["fills"], json!(["notes_notes"]));
    // The down removes the index: it fills nothing.
    assert_eq!(json.json()["downFills"], json!([]));
    assert_eq!(json.stderr, "");
    migrate("check", app.path(), &[]).assert_code(0);
}

/// The schema check of the server refuses a search on a field with a read rule. The file adds the search to
/// the compiled form after `defineSchema`, so that the builder's own check (which refuses the same) does not
/// run: the refusal comes from the server.
#[test]
fn serve_refuses_a_schema_whose_search_names_a_field_with_a_read_rule() {
    let app = example_copy();
    let source = r#"import { collection, defineSchema, eq, text, user } from '@ferrobase/client/schema'

const schema = defineSchema({
    notes: collection({
        fields: { title: text({ required: true }), secret: text() },
        fieldRules: { secret: { read: () => eq(user.role, 'admin') } },
    }),
})
Object.assign(schema.compiled.collections.notes ?? {}, { search: { fields: ['title', 'secret'], analyzer: 'words', prefixIndex: true } })
export default schema
"#;
    std::fs::write(app.path().join(SCHEMA), source).unwrap();
    let refused = migrate("check", app.path(), &[]);
    refused.assert_code(1);
    assert!(
        refused.stderr.contains("packages/notes/schema.ts")
            && refused.stderr.contains("collection \"notes/notes\", field \"secret\"")
            && refused.stderr.contains("a search index cannot hold one"),
        "{}",
        refused.stderr
    );
}

#[test]
fn generate_dry_run_prints_the_file_and_writes_nothing() {
    let app = example_copy();
    add_pinned(app.path());
    let dry = generate(app.path(), &["--name", "add_pinned", "--dry-run"]);
    dry.assert_code(0);
    assert!(dry.stdout.starts_with("-- ferrobase migration, format 1\n-- up\nALTER TABLE"), "{}", dry.stdout);
    let json = generate(app.path(), &["--name", "add_pinned", "--dry-run", "--json"]).json();
    assert_eq!(json["status"], "dry_run");
    assert_eq!(json["path"], "packages/notes/migrations/0006_add_pinned.sql");
    assert_eq!(json["text"], dry.stdout.as_str());
    assert_eq!(migration_files(app.path()), RELEASED);
}

#[test]
fn generate_refuses_a_name_that_is_not_lower_case_letters_digits_and_underscores() {
    let app = example_copy();
    add_pinned(app.path());
    for name in ["Add_Pinned", "add-pinned", "", "a b", "pinned.sql"] {
        let refused = generate(app.path(), &["--name", name]);
        refused.assert_code(1);
        assert!(refused.stderr.contains("--name") && refused.stderr.contains("[a-z0-9_]+"), "{name:?}: {}", refused.stderr);
        assert_eq!(refused.stdout, "");
        let json = generate(app.path(), &["--name", name, "--json"]);
        json.assert_code(1);
        assert_eq!(json.json()["status"], "error");
        assert!(json.json()["message"].as_str().unwrap().contains("--name"));
    }
    assert_eq!(migration_files(app.path()), RELEASED);
}

#[test]
fn generate_refuses_the_core_package_and_a_package_that_is_not_there() {
    let core = migrate("generate", Path::new(EXAMPLE), &["--package", "ferrobase", "--name", "x"]);
    core.assert_code(1);
    assert!(core.stderr.contains("the built-in package ferrobase"), "{}", core.stderr);
    let missing = migrate("generate", Path::new(EXAMPLE), &["--package", "tasks", "--name", "x"]);
    missing.assert_code(1);
    assert!(missing.stderr.contains("packages/tasks"), "{}", missing.stderr);
}

/// A package named `core` (the ops fixture `core`) is a package like any other: `migrate generate --package core` writes
/// its next migration, and no literal `core` skips it as the built-in package.
#[test]
fn generate_writes_a_migration_for_a_package_named_core() {
    let app = example_copy();
    let core = app.path().join("packages/core");
    common::copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/core"), &core);
    let schema = core.join("schema.ts");
    let source = std::fs::read_to_string(&schema).unwrap();
    let from = "name: text({ required: true }),";
    assert!(source.contains(from), "{from:?} is not in the schema of core");
    std::fs::write(&schema, source.replace(from, &format!("{from}\n            note: text(),"))).unwrap();
    let written = migrate("generate", app.path(), &["--package", "core", "--name", "add_note", "--json"]);
    written.assert_code(0);
    let json = written.json();
    assert_eq!(
        (json["status"].as_str(), json["path"].as_str()),
        (Some("written"), Some("packages/core/migrations/0002_add_note.sql")),
        "{json}"
    );
    let file = std::fs::read_to_string(core.join("migrations/0002_add_note.sql")).unwrap();
    assert!(file.contains("ALTER TABLE \"core_things\" ADD COLUMN \"note\""), "{file}");
}

#[test]
fn a_usage_error_keeps_the_exit_code_of_clap() {
    let usage = run(&["migrate", "generate", "--app", EXAMPLE, "--name", "x"]);
    usage.assert_code(2);
    assert!(usage.stderr.contains("--package"), "{}", usage.stderr);
}

#[test]
fn generate_refuses_a_decision_flag_of_the_wrong_form_or_one_that_matches_nothing() {
    let app = example_copy();
    add_pinned(app.path());
    for (flag, value, needle) in [
        ("--rename", "notes.title", "write --rename old:new"),
        ("--rename", "notes.title:notes", "rename a field to a field"),
        ("--backfill", "notes.title", "collection.field=value"),
        ("--allow-cast", "notes", "name a field"),
        ("--allow-drop", "notes.nothing", "matches nothing"),
    ] {
        let refused = generate(app.path(), &["--name", "x", flag, value]);
        refused.assert_code(1);
        assert!(refused.stderr.contains(needle), "{flag} {value}: {}", refused.stderr);
    }
    let twice = generate(app.path(), &["--name", "x", "--allow-drop", "notes.title", "--allow-drop", "notes.title"]);
    twice.assert_code(1);
    assert!(twice.stderr.contains("given twice"), "{}", twice.stderr);
    assert_eq!(migration_files(app.path()), RELEASED);
}

#[test]
fn a_new_required_field_needs_a_backfill_that_fills_the_rows() {
    let app = example_copy();
    edit_schema(app.path(), PRIVATE, &format!("{PRIVATE}\n            priority: int({{ required: true }}),"));
    let needs = generate(app.path(), &["--name", "add_priority"]);
    needs.assert_code(3);
    assert!(needs.stderr.lines().any(|l| l.trim() == "--backfill 'notes.priority=<value>'"), "{}", needs.stderr);
    // One alternative for each decision: the complete command, with the value to fill in quoted for a shell.
    let command = format!(
        "ferrobase migrate generate --app {} --package notes --name add_priority --backfill 'notes.priority=<value>'",
        text(app.path())
    );
    assert!(needs.stderr.lines().any(|l| l == format!("run: {command}")), "{}", needs.stderr);
    assert_eq!(needs.stdout, "");
    let written = generate(app.path(), &["--name", "add_priority", "--backfill", "notes.priority=0"]);
    written.assert_code(0);
    let file = std::fs::read_to_string(app.path().join(MIGRATIONS).join("0006_add_priority.sql")).unwrap();
    assert!(file.contains("0"), "{file}");
    migrate("check", app.path(), &[]).assert_code(0);
}

#[test]
fn a_type_change_that_loses_values_needs_allow_cast_and_allow_lossy() {
    let app = example_copy();
    edit_schema(app.path(), "title: text({ required: true }),", "title: int({ required: true }),");
    // An int field cannot be in a search index: the search goes with the change. The schema imports `int` already.
    edit_schema(app.path(), "        search: { fields: ['title'] },\n", "");
    let needs = generate(app.path(), &["--name", "title_int", "--json"]);
    needs.assert_code(3);
    let json = needs.json();
    assert_eq!(json["status"], "needs_decision");
    assert_eq!(json["decisions"][0]["path"], "notes.title");
    assert_eq!(json["decisions"][0]["alternatives"][0]["flags"], json!(["--allow-cast notes.title", "--allow-lossy notes.title"]));
    let written = generate(app.path(), &["--name", "title_int", "--allow-cast", "notes.title", "--allow-lossy", "notes.title"]);
    written.assert_code(0);
    // The plain mode warns about the data that the up step replaces.
    assert!(written.stderr.contains("notes_notes.title"), "{}", written.stderr);
    migrate("check", app.path(), &[]).assert_code(0);
}

#[test]
fn the_last_collections_of_a_package_can_be_dropped() {
    let app = example_copy();
    std::fs::write(app.path().join(SCHEMA), "import { defineSchema } from '@ferrobase/client/schema'\n\nexport default defineSchema({})\n")
        .unwrap();
    let check = migrate("check", app.path(), &[]);
    check.assert_code(1);
    assert!(check.stderr.contains("notes_notes") && check.stderr.contains("notes_authors"), "{}", check.stderr);
    let needs = generate(app.path(), &["--name", "drop_all"]);
    needs.assert_code(3);
    for flag in ["--allow-drop notes", "--allow-drop authors"] {
        assert!(needs.stderr.lines().any(|l| l.trim() == flag), "{flag}: {}", needs.stderr);
    }
    let written = generate(app.path(), &["--name", "drop_all", "--allow-drop", "notes", "--allow-drop", "authors", "--json"]);
    written.assert_code(0);
    assert_eq!(written.json()["losesOnUp"], json!(["notes_authors", "notes_notes"]));
    let file = std::fs::read_to_string(app.path().join(MIGRATIONS).join("0006_drop_all.sql")).unwrap();
    assert!(file.contains("DROP TABLE \"notes_notes\";") && file.contains("DROP TABLE \"notes_authors\";"), "{file}");
    migrate("check", app.path(), &[]).assert_code(0);
}

/// A package with migrations and no `schema.ts` has no collections: the developer drops every table
/// and then deletes the package.
#[test]
fn a_package_with_no_schema_ts_has_no_collections() {
    let app = example_copy();
    std::fs::remove_file(app.path().join(SCHEMA)).unwrap();
    let check = migrate("check", app.path(), &["--json"]);
    check.assert_code(1);
    assert_eq!(
        check.json(),
        json!({"status": "differences", "packages": [{"package": "notes", "differences": [
            "the database has the table notes_authors, which the schema does not declare",
            "the database has the table notes_notes, which the schema does not declare"
        ]}]})
    );
    generate(app.path(), &["--name", "drop_all", "--allow-drop", "notes", "--allow-drop", "authors"]).assert_code(0);
    migrate("check", app.path(), &[]).assert_code(0);
}

/// The checked-in last example migration is what the command writes after the files before it.
#[test]
fn the_last_example_migration_is_what_generate_writes() {
    let app = example_copy();
    let file = format!("{LAST}.sql");
    std::fs::remove_file(app.path().join(MIGRATIONS).join(&file)).unwrap();
    let written = generate(app.path(), &["--name", "author_note_count"]);
    written.assert_code(0);
    assert_eq!(written.stdout, format!("packages/notes/migrations/{file}\n"));
    let now = std::fs::read(app.path().join(MIGRATIONS).join(&file)).unwrap();
    let checked_in = std::fs::read(Path::new(EXAMPLE).join(MIGRATIONS).join(&file)).unwrap();
    assert!(
        now == checked_in,
        "example/packages/notes/migrations/{file} differs from what generate writes:\n{}",
        String::from_utf8_lossy(&now)
    );
}

#[test]
fn generate_refuses_migration_files_with_a_gap() {
    let app = example_copy();
    add_pinned(app.path());
    std::fs::write(app.path().join(MIGRATIONS).join("0007_later.sql"), "-- ferrobase migration, format 1\n-- up\n").unwrap();
    let refused = generate(app.path(), &["--name", "add_pinned"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("gap") && refused.stderr.contains("0007_later.sql"), "{}", refused.stderr);
}

// ---- check ----

#[test]
fn check_passes_on_the_example_and_needs_no_data_directory() {
    let plain = migrate("check", Path::new(EXAMPLE), &[]);
    plain.assert_code(0);
    assert_eq!(plain.stderr, "");
    let json = migrate("check", Path::new(EXAMPLE), &["--json"]);
    json.assert_code(0);
    assert_eq!(json.json(), json!({"status": "ok"}));
    migrate("check", Path::new(EXAMPLE), &["--package", "notes"]).assert_code(0);
}

/// Ruling 31: `check` runs the migrations on a scratch database with a runner that runs no step, so it never asks a step
/// for its stored `down` module: a package whose data step has an `up` and a `down` passes.
#[test]
fn migrate_check_passes_with_a_reversible_data_step() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/data-step");
    let app = ferrobase_testlog::private_tempdir();
    common::copy_dir(&fixture, app.path());
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    let step = std::fs::read_to_string(app.path().join(MIGRATIONS).join("0002_titles.data.ts")).unwrap();
    assert!(step.contains("async up(") && step.contains("async down("), "the fixture step has an up and a down");
    let checked = migrate("check", app.path(), &[]);
    checked.assert_code(0);
    assert_eq!(checked.stderr, "");
}

#[test]
fn check_prints_the_differences_and_the_generate_command_and_writes_nothing() {
    let app = example_copy();
    add_pinned(app.path());
    let before: Vec<String> =
        std::fs::read_dir(app.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    let plain = migrate("check", app.path(), &[]);
    plain.assert_code(1);
    assert!(plain.stderr.lines().any(|l| l == "  the table notes_notes has no column pinned"), "{}", plain.stderr);
    let command = format!("run: ferrobase migrate generate --app {} --package notes --name <name>", text(app.path()));
    assert!(plain.stderr.lines().any(|l| l == command), "{}", plain.stderr);
    assert_eq!(plain.stdout, "");
    let json = migrate("check", app.path(), &["--json"]);
    json.assert_code(1);
    assert_eq!(
        json.json(),
        json!({"status": "differences", "packages": [{"package": "notes", "differences": ["the table notes_notes has no column pinned"]}]})
    );
    let after: Vec<String> =
        std::fs::read_dir(app.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(before, after);
    assert_eq!(migration_files(app.path()), RELEASED);
}

/// A package cannot change a core table: `check` and `generate` stop and name the file and the table,
/// and never offer a decision about the core table.
#[test]
fn check_and_generate_refuse_a_package_migration_that_changes_a_core_table() {
    let app = example_copy();
    std::fs::write(
        app.path().join(MIGRATIONS).join("0006_x.sql"),
        "-- ferrobase migration, format 1\n-- up\nALTER TABLE users ADD COLUMN x TEXT;\n",
    )
    .unwrap();
    let message = "the migration packages/notes/migrations/0006_x.sql changes the core table users; a package cannot change core tables";
    let check = migrate("check", app.path(), &[]);
    check.assert_code(1);
    assert!(check.stderr.contains(message), "{}", check.stderr);
    let generated = generate(app.path(), &["--name", "y"]);
    generated.assert_code(1);
    assert!(generated.stderr.contains(message), "{}", generated.stderr);
    assert!(!generated.stderr.contains("--allow-drop"), "{}", generated.stderr);
    let with_flag = generate(app.path(), &["--name", "y", "--allow-drop", "users"]);
    with_flag.assert_code(1);
    assert!(with_flag.stderr.contains(message), "{}", with_flag.stderr);
    assert_eq!(migration_files(app.path()), [&RELEASED[..], &["0006_x.sql"]].concat());
}

/// A migration that copies a column that the table lacks fails `check` with the file and the column (the ruling
/// in the data core spec on double-quoted text): SQLite's default copies the column's name as text.
#[test]
fn check_refuses_a_migration_that_copies_a_missing_column() {
    let app = example_copy();
    let first = app.path().join(MIGRATIONS).join("0001_init.sql");
    let sql = std::fs::read_to_string(&first).unwrap();
    let without_version = sql.replace(",\n    \"_version\" INTEGER NOT NULL DEFAULT 1\n", "\n");
    assert_ne!(without_version, sql, "the first example migration declares _version");
    std::fs::write(&first, without_version).unwrap();
    let refused = migrate("check", app.path(), &[]);
    refused.assert_code(1);
    let error = refused.stderr.lines().find(|l| l.starts_with("error: ")).unwrap_or_else(|| panic!("no error line: {}", refused.stderr));
    // 0004_search.sql is the first up step that rebuilds the table, so it is the first to copy `_version`.
    assert!(error.contains("0004_search.sql") && error.contains(r#"no such column: "_version""#), "{}", refused.stderr);
}

/// The down step of a migration that copies a column that the table lacks fails `down` with the column, and
/// changes nothing.
#[test]
fn down_refuses_a_down_step_that_copies_a_missing_column() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let file = data.path().join("db/data.sqlite");
    // The down step of 0004_search.sql copies `_version`: the table loses it after the migration ran.
    ferrobase_data::connection::open(&file).unwrap().execute_batch(r#"ALTER TABLE "notes_notes" DROP COLUMN "_version""#).unwrap();
    reverse_drive(app.path(), data.path());
    let refused = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "0003_authors"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains(r#"no such column: "_version""#), "{}", refused.stderr);
    let status = migrate("status", app.path(), &["--data", text(data.path()), "--json"]).json();
    assert_eq!(notes_status(&status)["applied"].as_array().map(Vec::len), Some(RELEASED.len()), "{status}");
}

#[test]
fn check_refuses_a_migration_file_that_does_not_parse() {
    let app = example_copy();
    std::fs::write(app.path().join(MIGRATIONS).join("0006_bad.sql"), "THIS IS NOT SQL;").unwrap();
    let refused = migrate("check", app.path(), &["--json"]);
    refused.assert_code(1);
    assert_eq!(refused.json()["status"], "error");
    assert!(refused.stderr.contains("0006_bad.sql"), "{}", refused.stderr);
}

#[test]
fn an_error_with_json_prints_one_json_document() {
    let missing = run(&["migrate", "check", "--app", "/no/such/app", "--json"]);
    missing.assert_code(1);
    let json = missing.json();
    assert_eq!(json["status"], "error");
    assert!(json["message"].as_str().unwrap().contains("/no/such/app"), "{json}");
    assert!(missing.stderr.lines().any(|l| l.starts_with("error: ") && l.contains("/no/such/app")), "{}", missing.stderr);
}

// ---- status and down ----

#[test]
fn status_needs_a_database_and_does_not_make_one() {
    let data = ferrobase_testlog::private_tempdir();
    let refused = migrate("status", Path::new(EXAMPLE), &["--data", text(data.path())]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("db/data.sqlite"), "{}", refused.stderr);
    assert_eq!(std::fs::read_dir(data.path()).unwrap().count(), 0, "status creates nothing");
}

#[tokio::test]
async fn status_reads_beside_a_running_server_and_down_is_refused_while_it_runs() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(app.path(), data.path());
    write_note(server.port(), data.path(), "n1", "first").await;
    let status = migrate("status", app.path(), &["--data", text(data.path()), "--json"]);
    status.assert_code(0);
    let json = status.json();
    assert_eq!(json["status"], "ok");
    assert_eq!(json["packages"][0]["package"], "ferrobase");
    let core_applied: Vec<&str> = json["packages"][0]["applied"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(
        core_applied,
        [
            "0001_users.sql",
            "0002_role.sql",
            "0003_seq.sql",
            "0004_users_auth.sql",
            "0005_groups.sql",
            "0006_app_passwords.sql",
            "0007_users_deleted.sql",
            "0008_audit.sql",
            "0009_users_demo_package.sql",
            "0010_users_role_id.sql"
        ]
    );
    // The example also has `calendar`, `contacts`, `drive` and their peer `dav`. The order is the subject of
    // `status_shows_the_order`.
    let listed: std::collections::BTreeSet<&str> =
        json["packages"].as_array().unwrap().iter().map(|p| p["package"].as_str().unwrap()).collect();
    assert_eq!(listed, std::collections::BTreeSet::from(["ferrobase", "dav", "calendar", "contacts", "notes", "drive"]));
    let notes = notes_status(&json);
    assert_eq!(notes["applied"][0]["checksum"], "ok");
    assert_eq!(notes["pending"], json!([]));
    let at = notes["applied"][0]["appliedAt"].as_str().unwrap();
    assert!(at.len() == 24 && at.ends_with('Z') && at.as_bytes()[10] == b'T', "RFC 3339 UTC: {at}");

    let refused = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "none"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains(text(data.path())) && refused.stderr.contains("another ferrobase server"), "{}", refused.stderr);
    // The server still serves the note.
    assert_eq!(read_notes(server.port(), data.path()).await[0]["id"], test_id("n1"));
}

/// An app with `crm`, which needs `notes`. In name order `crm` comes first; in dependency order it comes last.
fn app_with_crm() -> tempfile::TempDir {
    let app = example_copy();
    write_manifest(app.path(), "crm", &[("notes", "*")]);
    app
}

/// G4: status gives the order of the run, its text first line and its JSON.
#[test]
fn status_shows_the_order() {
    let app = app_with_crm();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let json = migrate("status", app.path(), &["--data", text(data.path()), "--json"]);
    json.assert_code(0);
    let value = json.json();
    // `calendar`, `contacts`, `drive` and their peer `dav` are packages of the example too; `crm` and `drive` come after
    // their peer `notes`.
    assert_eq!(value["order"], json!(["ferrobase", "dav", "calendar", "contacts", "notes", "crm", "drive"]), "{value}");
    let listed: Vec<&str> = value["packages"].as_array().unwrap().iter().map(|p| p["package"].as_str().unwrap()).collect();
    assert_eq!(listed, ["ferrobase", "dav", "calendar", "contacts", "notes", "crm", "drive"]);
    let plain = migrate("status", app.path(), &["--data", text(data.path())]);
    plain.assert_code(0);
    assert_eq!(plain.stdout.lines().next(), Some("order: ferrobase, dav, calendar, contacts, notes, crm, drive"), "{}", plain.stdout);
}

/// A set that fails its check does not stop `status`: it names each failure and still lists the migrations.
#[test]
fn status_shows_the_errors_of_a_set_that_fails_its_check() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    write_manifest(app.path(), "crm", &[("ghost", "*")]);
    let json = migrate("status", app.path(), &["--data", text(data.path()), "--json"]);
    json.assert_code(1);
    let value = json.json();
    assert_eq!(value["status"], "error");
    assert_eq!(value["order"], Value::Null, "{value}");
    let errors = value["errors"].as_array().unwrap();
    assert!(!errors.is_empty() && errors.iter().any(|e| e.as_str().unwrap().contains("ghost")), "{value}");
    let listed: std::collections::BTreeSet<&str> =
        value["packages"].as_array().unwrap().iter().map(|p| p["package"].as_str().unwrap()).collect();
    // With no set, the list is the package directories: the Rust peer `dav` is not in it.
    assert_eq!(listed, std::collections::BTreeSet::from(["ferrobase", "calendar", "contacts", "crm", "drive", "notes"]));
    let plain = migrate("status", app.path(), &["--data", text(data.path())]);
    plain.assert_code(1);
    assert!(plain.stdout.starts_with("order: unavailable\nerror: "), "{}", plain.stdout);
    assert!(plain.stdout.contains("ghost"), "{}", plain.stdout);
}

/// `down` of one package needs no set check of the others, so the way back from a broken package is open. `up`
/// (`serve`, `generate`) still refuses the set.
#[test]
fn down_works_when_an_unrelated_package_fails_its_set_check() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    write_manifest(app.path(), "crm", &[("ghost", "*")]);
    let refused = migrate("generate", app.path(), &["--package", "notes", "--name", "x"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("ghost"), "{}", refused.stderr);
    reverse_drive(app.path(), data.path());
    let reversed = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "0004_search", "--json"]);
    reversed.assert_code(0);
    assert_eq!(reversed.json(), json!({"status": "reversed", "package": "notes", "reversed": ["0005_author_note_count.sql"]}));
}

/// G5: a relation to the collection of a required peer makes a table that references the peer's table, and the
/// peer's table is not part of the package.
#[test]
fn generate_with_a_peer() {
    let app = app_with_crm();
    std::fs::write(
        app.path().join("packages/crm/schema.ts"),
        "import { and, collection, defineSchema, relation, text } from '@ferrobase/client/schema'\n\
         \n\
         export default defineSchema({\n\
         \x20   deals: collection({\n\
         \x20       fields: { title: text({ required: true }), note: relation('notes/notes') },\n\
         \x20       rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },\n\
         \x20   }),\n\
         })\n",
    )
    .unwrap();
    let written = migrate("generate", app.path(), &["--package", "crm", "--name", "init", "--dry-run"]);
    written.assert_code(0);
    assert!(written.stdout.contains(r#"CREATE TABLE "crm_deals""#), "{}", written.stdout);
    assert!(written.stdout.contains(r#"REFERENCES "notes_notes""#), "{}", written.stdout);
    assert!(!written.stdout.contains(r#"DROP TABLE "notes_notes""#), "{}", written.stdout);
    // The file that was written passes `check`, with the peer's table out of the part of `crm`.
    let real = migrate("generate", app.path(), &["--package", "crm", "--name", "init"]);
    real.assert_code(0);
    migrate("check", app.path(), &["--package", "crm"]).assert_code(0);
}

/// The connection of `migrate down` has `recursive_triggers` on (spec section 6.2): a trigger that the test adds
/// on `_migrations` records the value of the pragma when the command removes the row of a reversed migration.
#[test]
fn the_connection_of_down_has_recursive_triggers_on() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let file = data.path().join("db/data.sqlite");
    reverse_drive(app.path(), data.path());
    let probe = |sql: &str| ferrobase_data::connection::open(&file).unwrap().execute_batch(sql).unwrap();
    probe(
        "CREATE TABLE probe (value INTEGER);
        CREATE TRIGGER probe_down AFTER DELETE ON _migrations BEGIN
            INSERT INTO probe SELECT recursive_triggers FROM pragma_recursive_triggers;
        END;",
    );
    let down = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "0003_authors"]);
    down.assert_code(0);
    let conn = ferrobase_data::connection::open(&file).unwrap();
    let values: Vec<i64> =
        conn.prepare("SELECT value FROM probe").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    // 0005_author_note_count.sql, then 0004_search.sql (whose down drops the index).
    assert_eq!(values, [1, 1], "two reversed migrations, each with recursive triggers on");
}

#[test]
fn down_refuses_the_core_package_and_an_unknown_target() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let core = migrate("down", app.path(), &["--data", text(data.path()), "--package", "ferrobase", "--to", "none"]);
    core.assert_code(1);
    assert!(core.stderr.contains("the built-in package ferrobase"), "{}", core.stderr);
    reverse_drive(app.path(), data.path());
    let unknown = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "0007_nothing", "--json"]);
    unknown.assert_code(1);
    assert_eq!(unknown.json()["status"], "error");
    assert!(unknown.stderr.contains("0007_nothing"), "{}", unknown.stderr);
    // `--to none` reverses every migration of the package.
    let all = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "none", "--json"]);
    all.assert_code(0);
    assert_eq!(
        all.json(),
        json!({"status": "reversed", "package": "notes", "reversed": [
            "0005_author_note_count.sql",
            "0004_search.sql",
            "0003_authors.sql",
            "0002_seq.sql",
            "0001_init.sql"
        ]})
    );
    let nothing = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "none"]);
    nothing.assert_code(0);
    assert_eq!(nothing.stdout, "nothing to reverse\n");
}

/// `migrate down` on a data directory that an older Ferrobase made (its built-in package was named `core`) stops with
/// `ledger_old_builtin_name`, not with a `package_required_by` that names `core`, and writes nothing.
#[test]
fn down_refuses_an_old_builtin_ledger() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let file = data.path().join("db/data.sqlite");
    let conn = ferrobase_data::connection::open(&file).unwrap();
    conn.execute("UPDATE _migrations SET package = 'core' WHERE package = 'ferrobase'", []).unwrap();
    drop(conn);
    let before = std::fs::read(&file).unwrap();
    let refused = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "none"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("ledger_old_builtin_name"), "{}", refused.stderr);
    assert!(refused.stderr.contains("older Ferrobase"), "{}", refused.stderr);
    assert_eq!(std::fs::read(&file).unwrap(), before, "the database file is unchanged");
}

/// The applied Rust package `dav` (the required peer of the example's `calendar`, `contacts` and `drive`) has no directory in
/// `packages/`: `down` reads its required peers from its decl, sees that it does not need `notes`, and reverses `notes` (plan dav-2, Task 5).
#[test]
fn down_reads_the_peers_of_an_applied_rust_package_from_its_decl() {
    let app = example_copy();
    assert!(!app.path().join("packages/dav").exists(), "dav is a Rust package of the binary, with no directory");
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let status = migrate("status", app.path(), &["--data", text(data.path()), "--json"]).json();
    let dav = status["packages"].as_array().unwrap().iter().find(|entry| entry["package"] == "dav").unwrap_or_else(|| panic!("{status}"));
    assert!(!dav["applied"].as_array().unwrap().is_empty(), "dav has applied migrations: {status}");
    reverse_drive(app.path(), data.path());
    let down = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "none", "--json"]);
    down.assert_code(0);
    assert_eq!(down.json()["status"], "reversed");
}

#[test]
fn down_takes_the_target_with_or_without_the_sql_suffix() {
    let app = example_copy();
    add_pinned(app.path());
    generate(app.path(), &["--name", "add_pinned"]).assert_code(0);
    for target in [format!("{LAST}.sql"), LAST.to_string()] {
        let data = ferrobase_testlog::private_tempdir();
        drop(start_app(app.path(), data.path()));
        reverse_drive(app.path(), data.path());
        let reversed = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", &target, "--json"]);
        reversed.assert_code(0);
        assert_eq!(
            reversed.json(),
            json!({"status": "reversed", "package": "notes", "reversed": ["0006_add_pinned.sql"]}),
            "--to {target}"
        );
    }
}

// ---- the workflow ----

/// Edit the schema, check, generate, serve on a new and on an old data directory, status, down.
#[tokio::test]
async fn a_new_field_from_the_schema_to_a_running_server_and_back() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(app.path(), data.path());
    write_note(server.port(), data.path(), "n1", "first").await;
    drop(server);

    add_pinned(app.path());
    let check = migrate("check", app.path(), &[]);
    check.assert_code(1);
    assert!(check.stderr.contains("the table notes_notes has no column pinned"), "{}", check.stderr);
    let written = generate(app.path(), &["--name", "add_pinned"]);
    written.assert_code(0);
    assert_eq!(written.stdout, "packages/notes/migrations/0006_add_pinned.sql\n");
    migrate("check", app.path(), &[]).assert_code(0);

    let fresh = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), fresh.path()));
    let server = start_app(app.path(), data.path());
    let notes = read_notes(server.port(), data.path()).await;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["id"], test_id("n1"));
    assert_eq!(notes[0]["pinned"], false);
    drop(server);

    let status = migrate("status", app.path(), &["--data", text(data.path())]);
    status.assert_code(0);
    for applied in [
        "0001_users.sql",
        "0003_seq.sql",
        "0001_init.sql",
        "0002_seq.sql",
        "0003_authors.sql",
        "0004_search.sql",
        "0005_author_note_count.sql",
        "0006_add_pinned.sql",
    ] {
        assert!(
            status.stdout.lines().any(|l| l.contains(applied) && l.contains("applied") && l.contains("checksum: ok")),
            "{}",
            status.stdout
        );
    }

    reverse_drive(app.path(), data.path());
    let down = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", LAST]);
    down.assert_code(0);
    assert_eq!(down.stdout, "reversed notes/0006_add_pinned.sql\n");
    assert!(down.stderr.contains("serve"), "the note about the next start: {}", down.stderr);
    let status = migrate("status", app.path(), &["--data", text(data.path()), "--json"]).json();
    assert_eq!(notes_status(&status)["pending"], json!(["0006_add_pinned.sql"]));

    // Without its migration file, the schema and the tables differ: serve refuses and says so.
    std::fs::remove_file(app.path().join(MIGRATIONS).join("0006_add_pinned.sql")).unwrap();
    let refused = exit_output(&mut common::serve_command(app.path(), data.path()));
    assert_eq!(refused.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("do not match the schema") && stderr.contains("notes_notes has no column pinned"), "{stderr}");
}

/// Everything that can fail without the database (the web build too) runs before the migrations: a
/// web build error stops `serve` with the pending migration not applied.
#[test]
fn a_web_build_error_stops_serve_before_a_pending_migration_runs() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    add_pinned(app.path());
    generate(app.path(), &["--name", "add_pinned"]).assert_code(0);
    let index = app.path().join("app/index.tsx");
    std::fs::write(&index, format!("{}\nconst = ;\n", std::fs::read_to_string(&index).unwrap())).unwrap();

    let refused = exit_output(&mut common::serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(stderr.lines().any(|l| l.starts_with("error: ") && l.contains("index.tsx")), "{stderr}");
    let status = migrate("status", app.path(), &["--data", text(data.path()), "--json"]).json();
    assert_eq!(notes_status(&status)["pending"], json!(["0006_add_pinned.sql"]));
    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let pinned: i64 =
        conn.query_row("SELECT count(*) FROM pragma_table_info('notes_notes') WHERE name = 'pinned'", [], |r| r.get(0)).unwrap();
    assert_eq!(pinned, 0, "the migration did not run");
}

/// A rename needs a decision; the printed flag makes it, and the values are kept.
#[tokio::test]
async fn a_renamed_field_keeps_its_values_with_the_printed_rename_flag() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(app.path(), data.path());
    write_note(server.port(), data.path(), "n1", "keep me").await;
    drop(server);

    edit_schema(app.path(), "title: text({ required: true }),", "name: text({ required: true }),");
    // The search index names the field too.
    edit_schema(app.path(), "search: { fields: ['title'] }", "search: { fields: ['name'] }");
    let needs = generate(app.path(), &["--name", "rename_title"]);
    needs.assert_code(3);
    eprintln!("{}", needs.stderr);
    assert!(needs.stderr.lines().any(|l| l.trim() == "--rename notes.title:notes.name"), "{}", needs.stderr);
    assert!(needs.stderr.lines().any(|l| l.trim().starts_with("--allow-drop notes.title")), "{}", needs.stderr);
    assert_eq!(migration_files(app.path()), RELEASED);
    let json = generate(app.path(), &["--name", "rename_title", "--json"]);
    json.assert_code(3);
    assert_eq!(json.json()["status"], "needs_decision");

    generate(app.path(), &["--name", "rename_title", "--rename", "notes.title:notes.name"]).assert_code(0);
    let server = start_app(app.path(), data.path());
    let notes = read_notes(server.port(), data.path()).await;
    assert_eq!(notes[0]["name"], "keep me");
    assert!(notes[0].get("title").is_none(), "{}", notes[0]);
}

/// An `int` field that becomes a `date` is a cast: `generate` sees it. A value outside the date range
/// fails the column's CHECK when the migration runs, and nothing is applied; once the row is fixed,
/// the migration applies and the collection reads.
#[tokio::test]
async fn an_int_that_becomes_a_date_is_a_cast_and_a_value_outside_the_date_range_stops_the_migration() {
    let app = example_copy();
    edit_schema(app.path(), IMPORT, &format!("{IMPORT} date,"));
    edit_schema(app.path(), PRIVATE, &format!("{PRIVATE}\n            n: int(),"));
    generate(app.path(), &["--name", "add_n"]).assert_code(0);
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(app.path(), data.path());
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    for (id, n) in [("n1", 1_000_000_000_000_000_i64), ("n2", 9_000_000_000_000_000)] {
        let row = json!({"id": test_id(id), "title": id, "private": false, "owner": test_id("alice"), "n": n});
        let ok = alice.write(id, json!([{"op": "insert", "collection": "notes/notes", "row": row}])).await;
        assert_eq!(ok["ok"], true, "{ok}");
    }
    drop((alice, server));

    edit_schema(app.path(), "n: int(),", "n: date(),");
    let needs = generate(app.path(), &["--name", "n_date"]);
    needs.assert_code(3);
    assert!(needs.stderr.lines().any(|l| l.trim() == "--allow-cast notes.n"), "{}", needs.stderr);
    generate(app.path(), &["--name", "n_date", "--allow-cast", "notes.n"]).assert_code(0);

    // 9 * 10^15 is an int and not a date: the CHECK of the date column refuses it, and the whole start rolls back.
    let refused = exit_output(&mut common::serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("0007_n_date.sql") && stderr.contains("CHECK constraint failed") && stderr.contains("ck_notes_notes_n"),
        "{stderr}"
    );
    let status = migrate("status", app.path(), &["--data", text(data.path()), "--json"]).json();
    assert_eq!(notes_status(&status)["pending"], json!(["0007_n_date.sql"]));

    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    conn.execute("UPDATE notes_notes SET n = 0 WHERE id = ?1", [test_id("n2")]).unwrap();
    drop(conn);
    let server = start_app(app.path(), data.path());
    let notes = read_notes(server.port(), data.path()).await;
    let values: Vec<(&str, i64)> = notes.iter().map(|row| (row["id"].as_str().unwrap(), row["n"].as_i64().unwrap())).collect();
    assert_eq!(values, [(test_id("n1").as_str(), 1_000_000_000_000_000), (test_id("n2").as_str(), 0)]);
}

// ---- users.ts ----

/// Writes `<app>/users.ts`: the import of the builder, then `body`.
fn write_users_ts(app: &Path, body: &str) {
    let text = format!("import {{ and, extendUsers, text, userOrManager }} from '@ferrobase/client/schema'\n{body}");
    std::fs::write(app.join("users.ts"), text).unwrap();
}

/// The packages of the ledger of the data directory, in the order of their rows.
fn ledger_packages(data: &Path) -> Vec<String> {
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    let mut statement = conn.prepare("SELECT package FROM _migrations ORDER BY rowid").unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

/// The tracer of the extra fields of `users`: `users.ts` declares a field, `generate --package app` writes the app's
/// migration, the start runs it, and a client reads the field of another user.
#[tokio::test]
async fn an_extra_users_field_from_users_ts_to_a_client_read() {
    let app = example_copy();
    write_users_ts(
        app.path(),
        "export default extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: () => and() } } })\n",
    );
    let written = migrate("generate", app.path(), &["--package", "app", "--name", "nickname"]);
    written.assert_code(0);
    assert_eq!(written.stdout, "migrations/0001_nickname.sql\n");
    let file = std::fs::read_to_string(app.path().join("migrations/0001_nickname.sql")).unwrap();
    let (up, down) = file.split_once("-- down").unwrap_or_else(|| panic!("no down section: {file}"));
    assert!(up.contains(r#"ALTER TABLE "users" ADD COLUMN "nickname" TEXT;"#), "{file}");
    assert!(down.contains(r#"ALTER TABLE "users" DROP COLUMN "nickname";"#), "{file}");

    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(app.path(), data.path());
    token_for(data.path(), "alice");
    drop(server);
    // Test setup: no client can write a field of `users` before the update rule of the extra fields (Task 2), so the value
    // is written into the database while no server runs.
    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    assert_eq!(conn.execute("UPDATE users SET nickname = 'Al' WHERE id = ?1", [test_id("alice")]).unwrap(), 1);
    drop(conn);
    let server = start_app(app.path(), data.path());
    let (mut bob, _) = connect_as(server.port(), data.path(), "bob", None).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    let rows = loop {
        let message = bob.next().await;
        if message["t"] == "snapshot" {
            break message["rows"].as_array().unwrap().clone();
        }
    };
    let alice = rows.iter().find(|row| row["id"] == test_id("alice")).unwrap_or_else(|| panic!("no alice: {rows:?}"));
    assert_eq!(alice["nickname"], "Al", "{alice}");
    drop((bob, server));

    let status = migrate("status", app.path(), &["--data", text(data.path()), "--json"]);
    status.assert_code(0);
    let value = status.json();
    let packages = value["packages"].as_array().unwrap();
    let entry = packages.iter().find(|entry| entry["package"] == "app").unwrap_or_else(|| panic!("no app: {value}"));
    let applied: Vec<&str> = entry["applied"].as_array().unwrap().iter().map(|item| item["name"].as_str().unwrap()).collect();
    assert_eq!(applied, ["0001_nickname.sql"], "{value}");
    assert_eq!(entry["pending"], json!([]), "{value}");

    // The run order of a fresh data directory: core, then the app, then the packages.
    let ledger = ledger_packages(data.path());
    let app_row = ledger.iter().position(|package| package == "app").unwrap_or_else(|| panic!("{ledger:?}"));
    assert!(ledger[..app_row].iter().all(|package| package == "ferrobase"), "{ledger:?}");
    assert!(ledger[..app_row].iter().any(|package| package == "ferrobase"), "{ledger:?}");
    assert!(ledger[app_row + 1..].iter().all(|package| package != "ferrobase" && package != "app"), "{ledger:?}");
    assert!(ledger.len() > app_row + 1, "{ledger:?}");
}

/// `migrate check` and the start refuse a `users.ts` that the builder or the server merge refuses, and name the file
/// and the field; a refused start writes no database.
#[test]
fn generate_and_serve_refuse_users_ts_problems() {
    let cases = [
        ("nickname", "export default extendUsers({ fields: { nickname: text() }, fieldRules: {} })\n"),
        ("nickname", "export default extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: undefined } } })\n"),
        ("email", "export default extendUsers({ fields: { email: text() }, fieldRules: { email: { read: userOrManager } } })\n"),
        (
            "level",
            "export default extendUsers({ fields: { level: text({ required: true }) }, fieldRules: { level: { read: () => and() } } })\n",
        ),
        (
            "friend",
            "import { relation } from '@ferrobase/client/schema'\nexport default extendUsers({ fields: { friend: relation('users') }, fieldRules: { friend: { read: () => and() } } })\n",
        ),
    ];
    for (field, body) in cases {
        let app = example_copy();
        write_users_ts(app.path(), body);
        let checked = migrate("check", app.path(), &[]);
        checked.assert_code(1);
        assert!(checked.stderr.contains("users.ts") && checked.stderr.contains(&format!("\"{field}\"")), "{field}: {}", checked.stderr);
        if field == "email" {
            let data = ferrobase_testlog::private_tempdir();
            let refused = exit_output(&mut common::serve_command(app.path(), data.path()));
            let stderr = String::from_utf8_lossy(&refused.stderr);
            assert_eq!(refused.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains("users.ts") && stderr.contains("\"email\""), "{stderr}");
            assert!(!data.path().join("db/data.sqlite").exists(), "a refused start writes no database");
        }
    }
}

/// A client writes its own extra field through the sync path of a server (the auth guard is on) and another client sees
/// the change; a write of a built-in field of `users` is refused.
#[tokio::test]
async fn a_client_writes_its_nickname_and_not_its_role() {
    let app = example_copy();
    write_users_ts(
        app.path(),
        "import { eq, user } from '@ferrobase/client/schema'\nexport default extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: () => and(), write: (row) => eq(row.id, user.id) } } })\n",
    );
    migrate("generate", app.path(), &["--package", "app", "--name", "nickname"]).assert_code(0);
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app_with(app.path(), data.path(), &["--set", "auth.roles=admin,member,guest", "--set", "auth.managerRoles=admin"]);
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    let (mut bob, _) = connect_as(server.port(), data.path(), "bob", None).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    loop {
        if bob.next().await["t"] == "snapshot" {
            break;
        }
    }
    let alice_id = test_id("alice");
    let set = |set: Value| json!([{"op": "update", "collection": "users", "id": alice_id, "set": set}]);
    let written = alice.write("w1", set(json!({"nickname": "Al"}))).await;
    assert_eq!(written["ok"], true, "{written}");
    let change = loop {
        let message = bob.next().await;
        if message["t"] == "change" && message["row"]["id"] == alice_id {
            break message;
        }
    };
    assert_eq!(change["row"]["nickname"], "Al", "{change}");
    let refused = alice.write("w2", set(json!({"role": "admin"}))).await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["error"]["code"], "rule_denied", "{refused}");
}

/// The marker of the manager roles is only for `users.ts`: a package schema with it is refused.
#[test]
fn a_package_schema_with_the_manager_marker_is_refused() {
    let app = example_copy();
    let path = app.path().join("packages/notes/schema.ts");
    let schema = std::fs::read_to_string(&path).unwrap();
    let delete = "delete: (note) => or(eq(note.owner, user.id), eq(user.role, 'admin')),";
    assert!(schema.contains(delete), "{schema}");
    let schema = schema.replacen("import { and,", "import { inList, and,", 1).replacen(
        delete,
        "delete: (note) => or(eq(note.owner, user.id), inList(user.role, ['$managerRoles'])),",
        1,
    );
    std::fs::write(&path, schema).unwrap();
    let checked = migrate("check", app.path(), &[]);
    checked.assert_code(1);
    assert!(checked.stderr.contains("only for users.ts"), "{}", checked.stderr);
}

/// A `users.ts` with the one extra field `nickname`, which each user reads.
const NICKNAME: &str = "export default extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: () => and() } } })\n";

/// Writes `users.ts` with `nickname` and the app's migration of it, `migrations/0001_nickname.sql`.
fn app_with_nickname() -> tempfile::TempDir {
    let app = example_copy();
    write_users_ts(app.path(), NICKNAME);
    migrate("generate", app.path(), &["--package", "app", "--name", "nickname"]).assert_code(0);
    app
}

/// The names of the columns of `users` in the database of `data`.
fn users_columns(data: &Path) -> Vec<String> {
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    let mut statement = conn.prepare("SELECT name FROM pragma_table_info('users') ORDER BY name").unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

/// The rows of the ledger of `data` as (package, name, checksum), in the order of their rows.
fn ledger_rows(data: &Path) -> Vec<(String, String, String)> {
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    let mut statement = conn.prepare("SELECT package, name, checksum FROM _migrations ORDER BY rowid").unwrap();
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap().map(Result::unwrap).collect()
}

/// The names of the entries of the JSON of `migrate status`, in order.
fn listed_packages(status: &Value) -> Vec<String> {
    status["packages"].as_array().unwrap().iter().map(|entry| entry["package"].as_str().unwrap().to_string()).collect()
}

/// `migrate check` compares the table `users` with `users.ts`, and names the command of the app's migration.
#[test]
fn check_names_the_app_command_for_a_new_users_field() {
    let app = example_copy();
    // Asked for by name, the app is named also when it has no `users.ts` and no file.
    let empty = migrate("check", app.path(), &["--package", "app"]);
    empty.assert_code(0);
    assert_eq!(empty.stdout, "the migrations match the schema: app\n");
    write_users_ts(app.path(), NICKNAME);
    let checked = migrate("check", app.path(), &[]);
    checked.assert_code(1);
    assert!(checked.stderr.contains("the table users has no column nickname"), "{}", checked.stderr);
    assert!(checked.stderr.contains("--package app"), "{}", checked.stderr);
    let only_app = migrate("check", app.path(), &["--package", "app", "--json"]);
    only_app.assert_code(1);
    assert_eq!(only_app.json()["packages"][0]["package"], "app", "{}", only_app.stdout);
    migrate("generate", app.path(), &["--package", "app", "--name", "nickname"]).assert_code(0);
    migrate("check", app.path(), &[]).assert_code(0);
    migrate("check", app.path(), &["--package", "app"]).assert_code(0);
}

/// A data directory made before `users.ts`: the start names the app's command, not a binary that does not match.
#[test]
fn serve_names_the_app_command_when_users_ts_has_a_field_with_no_file() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    write_users_ts(app.path(), NICKNAME);
    let refused = exit_output(&mut common::serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("--package app"), "{stderr}");
    assert!(!stderr.contains("the core tables do not match"), "{stderr}");
}

/// A removed extra field needs `--allow-drop`; the file drops the column and its down adds it back. A type change is
/// refused.
#[test]
fn a_removed_users_field_needs_allow_drop() {
    let app = example_copy();
    let both = "export default extendUsers({ fields: { nickname: text(), title: text() }, fieldRules: { nickname: { read: () => and() }, title: { read: () => and() } } })\n";
    write_users_ts(app.path(), both);
    migrate("generate", app.path(), &["--package", "app", "--name", "fields"]).assert_code(0);
    write_users_ts(app.path(), "export default extendUsers({ fields: { title: text() }, fieldRules: { title: { read: () => and() } } })\n");
    let refused = migrate("generate", app.path(), &["--package", "app", "--name", "drop"]);
    refused.assert_code(3);
    assert!(refused.stderr.contains("--allow-drop users.nickname"), "{}", refused.stderr);
    assert!(!app.path().join("migrations/0002_drop.sql").exists(), "no file was written");
    let written = migrate("generate", app.path(), &["--package", "app", "--name", "drop", "--allow-drop", "users.nickname"]);
    written.assert_code(0);
    assert_eq!(written.stdout, "migrations/0002_drop.sql\n");
    let file = std::fs::read_to_string(app.path().join("migrations/0002_drop.sql")).unwrap();
    let (up, down) = file.split_once("-- down").unwrap_or_else(|| panic!("no down section: {file}"));
    assert!(up.contains(r#"ALTER TABLE "users" DROP COLUMN "nickname";"#), "{file}");
    assert!(down.contains(r#"ALTER TABLE "users" ADD COLUMN "nickname" TEXT"#), "{file}");
    migrate("check", app.path(), &[]).assert_code(0);

    // Both files run on a real database; the down of the drop adds the column back with its old definition.
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let columns = users_columns(data.path());
    assert!(columns.contains(&"title".to_string()) && !columns.contains(&"nickname".to_string()), "{columns:?}");
    let down = migrate("down", app.path(), &["--data", text(data.path()), "--package", "app", "--to", "0001_fields"]);
    down.assert_code(0);
    assert_eq!(down.stdout, "reversed app/0002_drop.sql\n");
    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let nickname: String =
        conn.query_row("SELECT type FROM pragma_table_info('users') WHERE name = 'nickname'", [], |row| row.get(0)).unwrap();
    assert_eq!(nickname, "TEXT");
    drop(conn);

    write_users_ts(
        app.path(),
        "import { int } from '@ferrobase/client/schema'\nexport default extendUsers({ fields: { title: int() }, fieldRules: { title: { read: () => and() } } })\n",
    );
    let changed = migrate("generate", app.path(), &["--package", "app", "--name", "retype"]);
    changed.assert_code(1);
    assert!(changed.stderr.contains("drop the field and add a new one"), "{}", changed.stderr);
}

/// The drop of an extra column that `ALTER TABLE ADD COLUMN` cannot add back (here a hand-written file gave it an
/// `ON CONFLICT` clause): the generated file has no down section and says why, and `migrate down` of it is refused and
/// changes nothing. Every column that `generate --package app` writes can be added back, so only a
/// hand-written column comes here.
#[test]
fn the_drop_of_a_column_that_cannot_be_added_back_has_no_down() {
    let app = app_with_nickname();
    std::fs::write(
        app.path().join("migrations/0002_badge.sql"),
        "-- ferrobase migration, format 1\n-- up\nALTER TABLE \"users\" ADD COLUMN \"badge\" TEXT NOT NULL ON CONFLICT REPLACE DEFAULT 'none';\n\
         -- down\nALTER TABLE \"users\" DROP COLUMN \"badge\";\n",
    )
    .unwrap();
    let written = migrate("generate", app.path(), &["--package", "app", "--name", "drop_badge", "--allow-drop", "users.badge", "--json"]);
    written.assert_code(0);
    let value = written.json();
    assert_eq!((&value["path"], &value["down"]), (&json!("migrations/0003_drop_badge.sql"), &json!("omitted")), "{value}");
    let reason = value["downOmittedReason"].as_str().unwrap_or_else(|| panic!("no reason: {value}"));
    assert!(reason.contains("users.badge") && reason.contains("cannot be added back"), "{reason}");
    assert_eq!(value["losesOnUp"], json!(["users.badge"]), "{value}");
    let file = std::fs::read_to_string(app.path().join("migrations/0003_drop_badge.sql")).unwrap();
    assert!(!file.lines().any(|line| line == "-- down"), "{file}");
    assert!(file.contains("-- This migration has no down section: ") && file.contains("cannot be added back"), "{file}");
    assert!(file.contains(r#"ALTER TABLE "users" DROP COLUMN "badge";"#), "{file}");
    migrate("check", app.path(), &[]).assert_code(0);

    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let columns = users_columns(data.path());
    assert!(!columns.contains(&"badge".to_string()) && columns.contains(&"nickname".to_string()), "{columns:?}");
    let ledger = ledger_rows(data.path());
    let down = migrate("down", app.path(), &["--data", text(data.path()), "--package", "app", "--to", "0002_badge"]);
    down.assert_code(1);
    let expected =
        "package app: the migration 0003_drop_badge.sql has no \"-- down\" section, so it cannot be reversed; nothing was changed";
    assert!(down.stderr.contains(expected), "{}", down.stderr);
    assert_eq!(users_columns(data.path()), columns, "the refused down changed users");
    assert_eq!(ledger_rows(data.path()), ledger, "the refused down changed the ledger");
}

/// `migrate down --package app` on a data directory that a server made drops the column and keeps the auth triggers on
/// `users`; the next start applies the file again.
#[test]
fn down_of_an_app_field_keeps_the_auth_triggers() {
    let app = app_with_nickname();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let triggers = |data: &Path| -> Vec<String> {
        let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
        let mut statement =
            conn.prepare("SELECT name FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = 'users' ORDER BY name").unwrap();
        let names: Vec<String> = statement.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        names.into_iter().filter(|name| ferrobase_auth::schema::PRIVATE_OBJECTS.contains(&name.as_str())).collect()
    };
    // The private triggers on `users` are those whose names start with `users_`; each of them is there.
    let mut expected: Vec<String> =
        ferrobase_auth::schema::PRIVATE_OBJECTS.iter().filter(|name| name.starts_with("users_")).map(ToString::to_string).collect();
    expected.sort();
    assert!(!expected.is_empty());
    let before = triggers(data.path());
    assert_eq!(before, expected, "the server made each auth trigger on users");
    assert!(users_columns(data.path()).contains(&"nickname".to_string()));

    let down = migrate("down", app.path(), &["--data", text(data.path()), "--package", "app", "--to", "none"]);
    down.assert_code(0);
    assert_eq!(down.stdout, "reversed app/0001_nickname.sql\n");
    assert_eq!(triggers(data.path()), expected, "the auth triggers on users are kept");
    let columns = users_columns(data.path());
    assert!(!columns.contains(&"nickname".to_string()) && columns.contains(&"role".to_string()), "{columns:?}");
    let status = migrate("status", app.path(), &["--data", text(data.path()), "--json"]).json();
    let entry = status["packages"].as_array().unwrap().iter().find(|entry| entry["package"] == "app").cloned();
    let entry = entry.unwrap_or_else(|| panic!("no app: {status}"));
    assert_eq!(entry["pending"], json!(["0001_nickname.sql"]), "{status}");

    drop(start_app(app.path(), data.path()));
    assert!(users_columns(data.path()).contains(&"nickname".to_string()), "the next start applied the file again");
}

/// `migrate status` lists the app only when it has a file or a ledger row, as the second entry.
#[test]
fn status_lists_app_only_when_it_has_files_or_rows() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let status = migrate("status", app.path(), &["--data", text(data.path()), "--json"]);
    status.assert_code(0);
    let value = status.json();
    assert_eq!(value["order"], json!(["ferrobase", "dav", "calendar", "contacts", "notes", "drive"]), "{value}");
    assert_eq!(listed_packages(&value), ["ferrobase", "dav", "calendar", "contacts", "notes", "drive"]);

    write_users_ts(app.path(), NICKNAME);
    migrate("generate", app.path(), &["--package", "app", "--name", "nickname"]).assert_code(0);
    let value = migrate("status", app.path(), &["--data", text(data.path()), "--json"]).json();
    assert_eq!(value["order"], json!(["ferrobase", "app", "dav", "calendar", "contacts", "notes", "drive"]), "{value}");
    assert_eq!(listed_packages(&value), ["ferrobase", "app", "dav", "calendar", "contacts", "notes", "drive"]);
}

/// An app with no `users.ts` (and an empty `migrations/`) has the schema version of the unchanged example and no ledger
/// row of the app.
#[tokio::test]
async fn an_app_with_no_users_ts_keeps_its_schema_version() {
    let mut versions = Vec::new();
    for empty_migrations in [false, true] {
        let app = example_copy();
        if empty_migrations {
            std::fs::create_dir(app.path().join("migrations")).unwrap();
        }
        let data = ferrobase_testlog::private_tempdir();
        let server = start_app(app.path(), data.path());
        let (_client, ready) = connect_as(server.port(), data.path(), "alice", None).await;
        versions.push(ready["schemaVersion"].as_str().unwrap_or_else(|| panic!("no schemaVersion: {ready}")).to_string());
        drop(server);
        assert!(!ledger_packages(data.path()).contains(&"app".to_string()), "no ledger row of the app");
    }
    assert_eq!(versions[0], versions[1]);
}

/// A data directory with app rows started with an app that has no app files (a restore into another app) is refused,
/// with the columns of `users` and the ledger as they were.
#[test]
fn a_restore_with_app_rows_and_no_app_files_is_refused() {
    let app = app_with_nickname();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let ledger = ledger_rows(data.path());
    assert!(ledger.iter().any(|(package, name, _)| package == "app" && name == "0001_nickname.sql"), "{ledger:?}");
    std::fs::remove_file(app.path().join("users.ts")).unwrap();
    std::fs::remove_dir_all(app.path().join("migrations")).unwrap();
    let refused = exit_output(&mut common::serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("package app") && stderr.contains("0001_nickname.sql") && stderr.contains("file is gone"), "{stderr}");
    assert!(users_columns(data.path()).contains(&"nickname".to_string()));
    assert_eq!(ledger_rows(data.path()), ledger, "the ledger is unchanged");
}

/// The ledger rows of the app do not make `down` of a package refuse with `package_required_by`: the app requires no
/// package.
#[test]
fn down_of_a_package_with_app_rows_is_not_refused_as_required() {
    let app = app_with_nickname();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    reverse_drive(app.path(), data.path());
    let down = migrate("down", app.path(), &["--data", text(data.path()), "--package", "notes", "--to", "none"]);
    down.assert_code(0);
    assert!(down.stdout.contains("reversed notes/0001_init.sql"), "{}", down.stdout);
}

// ---- schema print ----

#[test]
fn schema_print_gives_the_compiled_schema_of_a_package_and_of_core() {
    let plain = run(&["schema", "print", "--app", EXAMPLE, "--package", "notes"]);
    plain.assert_code(0);
    assert_eq!(plain.stdout.lines().count(), 1, "one line without --pretty");
    let json = plain.json();
    assert_eq!(json["collections"]["notes"]["fields"]["title"]["type"], "text");
    let pretty = run(&["schema", "print", "--app", EXAMPLE, "--package", "notes", "--pretty"]);
    pretty.assert_code(0);
    assert!(pretty.stdout.lines().count() > 1);
    assert_eq!(pretty.json(), json);

    let core = run(&["schema", "print", "--core"]);
    core.assert_code(0);
    let file = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/core/schema.compiled.json")).unwrap();
    assert_eq!(core.stdout, file, "byte-equal with the checked-in file");
    // The core text is printed as embedded: with the marker of the manager roles, not filled in.
    let role = &core.json()["collections"]["users"]["fields"]["role"];
    assert_eq!((&role["type"], &role["default"]), (&json!("text"), &json!("member")), "{role}");
    assert_eq!(role["read"]["_or"][1], json!({"_user": {"role": {"_in": ["$managerRoles"]}}}), "{role}");
}

#[test]
fn schema_print_names_the_file_of_a_schema_error() {
    let app = example_copy();
    let path = app.path().join(SCHEMA);
    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{source}\nthrow new Error('boom in the schema')\n")).unwrap();
    let refused = run(&["schema", "print", "--app", text(app.path()), "--package", "notes"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("packages/notes/schema.ts") && refused.stderr.contains("boom in the schema"), "{}", refused.stderr);
    assert_eq!(refused.stdout, "");
    // A schema that is valid alone and not with the app names the collection and the field.
    std::fs::write(&path, source.replace("owner: relation('users'", "owner: relation('folders'")).unwrap();
    let refused = run(&["schema", "print", "--app", text(app.path()), "--package", "notes"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("\"notes/notes\", field \"owner\"") && refused.stderr.contains("folders"), "{}", refused.stderr);
}
