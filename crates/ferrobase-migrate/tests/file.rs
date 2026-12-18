//! The migration file format: `render` and `parse`.
use ferrobase_data::CollectionName;
use ferrobase_migrate::{Down, FileError, FileField, FileStep, Migration, ParsedMigration, parse, render};

fn migration(up: &[&str], down: Option<&[&str]>) -> Migration {
    Migration {
        up: up.iter().map(ToString::to_string).collect(),
        down: match down {
            Some(statements) => Down::Statements(statements.iter().map(ToString::to_string).collect()),
            None => Down::Omitted("the down would need a value for the rows of notes_notes.title".into()),
        },
        loses_on_up: Vec::new(),
        loses_on_down: Vec::new(),
        reads_json_on_down: Vec::new(),
        fills: Vec::new(),
        down_fills: Vec::new(),
        files_on_up: Vec::new(),
        files_on_down: Vec::new(),
    }
}

fn no_steps(up: Vec<String>, down: Option<Vec<String>>) -> ParsedMigration {
    ParsedMigration { up, down, up_files: Vec::new(), down_files: Vec::new(), down_loses: Vec::new() }
}

fn field(address: &str, field: &str) -> FileField {
    FileField { collection: CollectionName::parse(address).expect("address"), field: field.into() }
}

#[test]
fn the_file_steps_are_lines_of_their_section_and_parse_back() {
    let mut m = migration(&["SELECT 1;"], Some(&["SELECT 2;"]));
    m.files_on_up = vec![
        FileStep::Move { from: field("notes/notes", "cover"), to: field("notes/memos", "image") },
        FileStep::Free(field("users", "avatar")),
    ];
    m.files_on_down = vec![FileStep::Move { from: field("notes/memos", "image"), to: field("notes/notes", "cover") }];
    let text = render(&m);
    assert_eq!(
        text,
        "-- ferrobase migration, format 1\n\
         -- up\n\
         -- This step moves the files of: notes/notes.cover to notes/memos.image\n\
         -- This step frees the files of: users.avatar\n\
         SELECT 1;\n\
         -- down\n\
         -- This step moves the files of: notes/memos.image to notes/notes.cover\n\
         SELECT 2;\n"
    );
    let p = parsed(&text);
    assert_eq!(p.up_files, m.files_on_up);
    assert_eq!(p.down_files, m.files_on_down);
    assert_eq!(p.up, ["SELECT 1;"]);
}

#[test]
fn a_file_step_of_the_wrong_form_or_outside_a_section_is_refused() {
    // Allowed text built from a variable in this file: the migration file text is the input of the parser under test;
    // each case joins one line to the header.
    for bad in ["-- This step moves the files of: notes/notes.cover", "-- This step frees the files of: Notes.cover"] {
        let text = format!("-- ferrobase migration, format 1\n-- up\n{bad}\nSELECT 1;\n");
        assert!(error(&text).contains("line 3: the file step"), "{bad}: {}", error(&text));
    }
    let text = "-- ferrobase migration, format 1\n-- This step frees the files of: notes/notes.cover\n-- up\nSELECT 1;\n";
    assert!(error(text).contains("line 2: the file step"), "{}", error(text));
    // A line that is nearly a step (indented, another case, no space after `--`, two spaces) is refused, as a near marker.
    for near in [
        "  -- This step frees the files of: notes/notes.cover",
        "-- this step frees the files of: notes/notes.cover",
        "--This step moves the files of: notes/notes.a to notes/notes.b",
        "-- This step  frees the files of: notes/notes.cover",
    ] {
        let text = format!("-- ferrobase migration, format 1\n-- up\n{near}\nSELECT 1;\n");
        assert!(error(&text).contains("line 3: ") && error(&text).contains("is nearly a file step"), "{near}: {}", error(&text));
    }
    // A step between the lines of a statement is refused: it would run after the section, not there.
    let text = "-- ferrobase migration, format 1\n-- up\nCREATE TABLE t (\n-- This step frees the files of: notes/notes.cover\na TEXT);\n";
    assert!(error(text).contains("line 4: a file step is inside a statement"), "{}", error(text));
    let text = "-- ferrobase migration, format 1\n-- up\nCREATE TRIGGER g AFTER INSERT ON t BEGIN SELECT 1;\n\
        -- This step frees the files of: notes/notes.cover\nEND;\n";
    assert!(error(text).contains("line 4: a file step is inside a statement"), "{}", error(text));
    // Inside a string it is text, not a step.
    let text = "-- ferrobase migration, format 1\n-- up\nSELECT '\n-- This step frees the files of: x\n';\n";
    assert_eq!(parsed(text).up_files, []);
}

fn parsed(text: &str) -> ParsedMigration {
    parse(text).unwrap_or_else(|e| panic!("{e}:\n{text}"))
}

fn error(text: &str) -> String {
    parse(text).map_or_else(|e| e.to_string(), |p| format!("no error: {p:?}"))
}

#[test]
fn render_writes_the_header_the_sections_and_the_loss_comments() {
    let mut m = migration(&["ALTER TABLE \"notes_notes\" ADD COLUMN \"pinned\" INTEGER;"], Some(&["DROP TABLE \"x\";", "SELECT 1;"]));
    m.loses_on_down = vec!["notes_notes.pinned".into(), "notes_notes.x".into()];
    m.loses_on_up = vec!["notes_old".into()];
    assert_eq!(
        render(&m),
        "-- ferrobase migration, format 1\n\
         -- up\n\
         -- This step loses the data of: notes_old\n\
         ALTER TABLE \"notes_notes\" ADD COLUMN \"pinned\" INTEGER;\n\
         -- down\n\
         -- This step loses the data of: notes_notes.pinned, notes_notes.x\n\
         DROP TABLE \"x\";\n\
         SELECT 1;\n"
    );
}

#[test]
fn render_says_why_there_is_no_down_section() {
    assert_eq!(
        render(&migration(&["SELECT 1;"], None)),
        "-- ferrobase migration, format 1\n-- up\nSELECT 1;\n\
         -- This migration has no down section: the down would need a value for the rows of notes_notes.title\n"
    );
}

#[test]
fn parse_gives_back_the_statements_that_render_wrote() {
    let up = [
        "CREATE TABLE \"t\" (\n    \"a\" TEXT NOT NULL DEFAULT 'x;y',\n    \"b\" TEXT CHECK (\"b\" IN ('-- up', ';'))\n) STRICT;",
        "SELECT 2;",
    ];
    let m = migration(&up, Some(&["DROP TABLE \"t\";"]));
    let p = parsed(&render(&m));
    assert_eq!(p.up, m.up);
    assert_eq!(p.down, Some(vec!["DROP TABLE \"t\";".to_string()]));
    let m = migration(&up, None);
    assert_eq!(parsed(&render(&m)), no_steps(m.up.clone(), None));
}

#[test]
fn a_semicolon_in_a_string_an_identifier_a_comment_or_a_check_does_not_split() {
    let text = "-- ferrobase migration, format 1\n-- up\n\
        INSERT INTO t VALUES ('a;b', \"c;d\"); -- a comment; with a semicolon\n\
        /* block; comment */ CREATE TABLE u (a TEXT CHECK (a != ';'));\n";
    assert_eq!(parsed(text).up, ["INSERT INTO t VALUES ('a;b', \"c;d\");", "CREATE TABLE u (a TEXT CHECK (a != ';'));"]);
}

#[test]
fn a_trigger_body_is_one_statement() {
    let trigger = "CREATE TRIGGER t AFTER INSERT ON a BEGIN\n  UPDATE a SET n = CASE WHEN n > 0 THEN 1 ELSE 0 END;\n  DELETE FROM b;\nEND;";
    let text = format!(
        "-- ferrobase migration, format 1\n-- up\n{trigger}\nCREATE TEMP TRIGGER u BEFORE DELETE ON a BEGIN SELECT 1; END;\nSELECT 3;\n"
    );
    assert_eq!(parsed(&text).up, [trigger, "CREATE TEMP TRIGGER u BEFORE DELETE ON a BEGIN SELECT 1; END;", "SELECT 3;"]);
}

#[test]
fn a_marker_inside_a_string_or_after_code_is_not_a_marker() {
    let text = "-- ferrobase migration, format 1\n-- up\nINSERT INTO t VALUES ('\n-- down\n'); -- down\nSELECT 1;\n-- down\nSELECT 2;\n";
    let p = parsed(text);
    assert_eq!(p.up, ["INSERT INTO t VALUES ('\n-- down\n');", "SELECT 1;"]);
    assert_eq!(p.down, Some(vec!["SELECT 2;".to_string()]));
    let text = "-- ferrobase migration, format 1\n-- up\n/*\n-- down\n*/ SELECT 1;\n";
    assert_eq!(parsed(text), no_steps(vec!["SELECT 1;".into()], None));
}

#[test]
fn comments_and_blank_lines_may_come_before_the_up_section() {
    let text = "-- ferrobase migration, format 1\n\n-- a note\n/* another */\n-- up\nSELECT 1;\n";
    assert_eq!(parsed(text).up, ["SELECT 1;"]);
}

#[test]
fn parse_refuses_a_file_with_no_header() {
    assert_eq!(error("-- up\nSELECT 1;\n"), "the migration does not start with the line \"-- ferrobase migration, format 1\"");
    assert_eq!(error(""), "the migration does not start with the line \"-- ferrobase migration, format 1\"");
}

#[test]
fn parse_refuses_an_unknown_format_and_names_the_supported_one() {
    assert_eq!(
        error("-- ferrobase migration, format 2\n-- up\nSELECT 1;\n"),
        "the migration has format 2; this version of Ferrobase reads format 1"
    );
    assert!(matches!(parse("-- ferrobase migration, format x\n-- up\n"), Err(FileError::UnknownFormat { .. })));
}

#[test]
fn parse_refuses_a_file_with_no_up_section() {
    assert_eq!(error("-- ferrobase migration, format 1\n-- a comment\n"), "the migration has no line \"-- up\"");
}

#[test]
fn parse_refuses_text_before_the_up_section() {
    assert_eq!(error("-- ferrobase migration, format 1\nSELECT 1;\n-- up\nSELECT 2;\n"), "line 2: the migration has SQL before \"-- up\"");
}

#[test]
fn parse_refuses_misplaced_or_repeated_sections() {
    assert_eq!(error("-- ferrobase migration, format 1\n-- down\nSELECT 1;\n-- up\n"), "line 2: \"-- down\" comes before \"-- up\"");
    assert_eq!(error("-- ferrobase migration, format 1\n-- up\n-- up\n"), "line 3: the migration has a second \"-- up\"");
    assert_eq!(error("-- ferrobase migration, format 1\n-- up\n-- down\n-- down\n"), "line 4: the migration has a second \"-- down\"");
    assert_eq!(error("-- ferrobase migration, format 1\n-- up\n-- down\n-- up\n"), "line 4: the migration has a second \"-- up\"");
}

#[test]
fn parse_refuses_statements_that_the_runner_owns() {
    let with = |statement: &str| error(&format!("-- ferrobase migration, format 1\n-- up\nSELECT 1;\n{statement}\n"));
    assert_eq!(with("PRAGMA foreign_keys = ON;"), "line 4: a migration cannot contain PRAGMA; the runner manages foreign keys");
    assert_eq!(with("pragma user_version = 3;"), "line 4: a migration cannot contain PRAGMA; the runner manages foreign keys");
    for keyword in ["BEGIN", "COMMIT", "END", "ROLLBACK"] {
        assert_eq!(
            with(&format!("{keyword};")),
            format!("line 4: a migration cannot contain {keyword}; the runner runs every migration in one transaction")
        );
    }
    assert_eq!(with("VACUUM;"), "line 4: a migration cannot contain VACUUM; it cannot run inside a transaction");
    assert_eq!(with("ATTACH 'x.db' AS x;"), "line 4: a migration cannot contain ATTACH; a migration changes only the main database");
    assert_eq!(with("DETACH x;"), "line 4: a migration cannot contain DETACH; a migration changes only the main database");
    // In the down section too.
    assert_eq!(
        error("-- ferrobase migration, format 1\n-- up\nSELECT 1;\n-- down\nVACUUM;\n"),
        "line 5: a migration cannot contain VACUUM; it cannot run inside a transaction"
    );
}

#[test]
fn parse_refuses_unterminated_strings_and_comments() {
    assert_eq!(error("-- ferrobase migration, format 1\n-- up\nSELECT 'abc;\n"), "line 3: the string has no end");
    assert_eq!(error("-- ferrobase migration, format 1\n-- up\nSELECT 1; /* no end\n"), "line 3: the comment has no end");
    assert_eq!(error("-- ferrobase migration, format 1\n-- up\nSELECT \"abc;\n"), "line 3: the quoted identifier has no end");
}

#[test]
fn parse_refuses_a_statement_with_no_semicolon() {
    assert_eq!(error("-- ferrobase migration, format 1\n-- up\nSELECT 1;\nSELECT 2\n"), "line 4: the statement has no ; at its end");
    assert_eq!(error("-- ferrobase migration, format 1\n-- up\nSELECT 1\n-- down\n"), "line 3: the statement has no ; at its end");
}

#[test]
fn a_migration_may_have_an_empty_up_section_and_no_down() {
    assert_eq!(parsed("-- ferrobase migration, format 1\n-- up\n"), no_steps(vec![], None));
}

#[test]
fn parse_refuses_a_line_that_is_nearly_a_section_marker() {
    // Without the refusal the down statements of such a file are parsed into its up section.
    for (line, marker) in [
        ("--down", "-- down"),
        ("  -- down", "-- down"),
        ("-- Down", "-- down"),
        ("-- DOWN", "-- down"),
        ("--   down  ", "-- down"),
        ("\t-- down", "-- down"),
    ] {
        assert_eq!(
            error(&format!("-- ferrobase migration, format 1\n-- up\nCREATE TABLE \"t\" (\"a\" TEXT);\n{line}\nDROP TABLE \"t\";\n")),
            format!("line 4: \"{}\" is nearly the line \"{marker}\"; write the marker exactly", line.trim()),
            "{line:?}"
        );
    }
    for line in ["--up", "-- UP", "  -- up", "-- Up "] {
        assert_eq!(
            error(&format!("-- ferrobase migration, format 1\n{line}\nSELECT 1;\n")),
            format!("line 2: \"{}\" is nearly the line \"-- up\"; write the marker exactly", line.trim()),
            "{line:?}"
        );
    }
    // A comment with more words is no marker.
    assert_eq!(parsed("-- ferrobase migration, format 1\n-- up\n-- down here, the table\nSELECT 1;\n").up, ["SELECT 1;"]);
}

#[test]
fn parse_refuses_a_line_that_is_nearly_the_header() {
    for header in [
        "--ferrobase migration, format 1",
        "-- Ferrobase Migration, Format 1",
        "  -- ferrobase migration, format 1",
        "-- FERROBASE MIGRATION, FORMAT 1",
    ] {
        assert_eq!(
            error(&format!("{header}\n-- up\nSELECT 1;\n")),
            format!("line 1: \"{}\" is nearly the line \"-- ferrobase migration, format 1\"; write the marker exactly", header.trim()),
            "{header:?}"
        );
    }
}

#[test]
fn parse_refuses_savepoint_and_release() {
    let with = |statement: &str| error(&format!("-- ferrobase migration, format 1\n-- up\nSELECT 1;\n{statement}\n"));
    assert_eq!(with("SAVEPOINT a;"), "line 4: a migration cannot contain SAVEPOINT; the runner runs every migration in one transaction");
    assert_eq!(with("release a;"), "line 4: a migration cannot contain RELEASE; the runner runs every migration in one transaction");
    assert_eq!(
        with("RELEASE SAVEPOINT a;"),
        "line 4: a migration cannot contain RELEASE; the runner runs every migration in one transaction"
    );
}

#[test]
fn render_writes_no_control_character_into_a_comment() {
    let mut m = migration(&["SELECT 1;"], Some(&["SELECT 2;"]));
    m.loses_on_up = vec!["notes_x\nDROP TABLE notes_notes;".into()];
    m.loses_on_down = vec!["notes_y\r\nDROP TABLE notes_notes;\u{b}".into()];
    let text = render(&m);
    assert!(!text.lines().any(|line| line.starts_with("DROP")), "{text}");
    let p = parsed(&text);
    assert_eq!(p.up, ["SELECT 1;"]);
    assert_eq!(p.down, Some(vec!["SELECT 2;".to_string()]));
    let mut omitted = migration(&["SELECT 1;"], None);
    omitted.down = Down::Omitted("a reason\nDROP TABLE notes_notes;\r".into());
    let text = render(&omitted);
    assert!(!text.lines().any(|line| line.starts_with("DROP")), "{text}");
    assert_eq!(parsed(&text).up, ["SELECT 1;"]);
}
