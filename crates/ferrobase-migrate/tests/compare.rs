//! `compare`: one test for each kind of difference and each column change, with the exact sentence
//! that a developer sees, and the order of the list.
#[expect(dead_code, reason = "this file uses only the fixture of the support module, not its strategy")]
mod support;

use ferrobase_migrate::{ColumnChange, Difference, Shape, compare, create_statements, read_shape, wanted_shape};
use support::things;

/// The canonical SQL of `demo_things` with each `(from, to)` replaced; each `from` must occur.
fn edited(edits: &[(&str, &str)]) -> String {
    let mut sql = create_statements(&things(), "demo_things").expect("ddl").join("\n");
    for (from, to) in edits {
        assert!(sql.contains(from), "the canonical DDL has no {from:?}:\n{sql}");
        sql = sql.replacen(from, to, 1);
    }
    sql
}

/// The shape of a database with the canonical `users` and the given SQL.
fn shape_of(sql: &str) -> Shape {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    for statement in create_statements(&things(), "users").expect("ddl") {
        conn.execute_batch(&statement).expect("users");
    }
    conn.execute_batch(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    read_shape(&conn).expect("read")
}

fn differences_of(sql: &str) -> Vec<Difference> {
    compare(&shape_of(sql), &wanted_shape(&things()).expect("shape"))
}

/// The sentences of the differences between a database with this SQL and the schema `things`.
fn sentences(sql: &str) -> Vec<String> {
    differences_of(sql).iter().map(ToString::to_string).collect()
}

/// The whole line of the column `n` of the canonical DDL.
const N_LINE: &str =
    "    \"n\" INTEGER NOT NULL DEFAULT 0 CONSTRAINT \"ck_demo_things_n\" CHECK (\"n\" BETWEEN -9007199254740991 AND 9007199254740991),\n";

/// The last column line of the canonical DDL, with the closing parenthesis.
const LAST_LINE: &str = "\"_seq\" INTEGER NOT NULL DEFAULT 0\n)";

#[test]
fn equal_shapes_have_no_difference() {
    assert_eq!(sentences(&edited(&[])), Vec::<String>::new());
}

#[test]
fn a_missing_table() {
    assert_eq!(sentences(""), ["the database has no table demo_things"]);
    assert_eq!(differences_of(""), [Difference::TableMissing { table: "demo_things".into() }]);
}

#[test]
fn an_extra_table() {
    // Allowed text built from a variable in this file: each case adds one object to the DDL that the generator under
    // test made (`edited(&[])`), to give the shape comparison a database that differs from the schema.
    let sql = format!("{}\nCREATE TABLE demo_old (id TEXT PRIMARY KEY NOT NULL) STRICT;", edited(&[]));
    assert_eq!(sentences(&sql), ["the database has the table demo_old, which the schema does not declare"]);
}

#[test]
fn a_table_that_is_not_strict() {
    let sql = edited(&[(") STRICT;", ");")]);
    assert_eq!(differences_of(&sql), [Difference::Strict { table: "demo_things".into(), current: false }]);
    assert_eq!(sentences(&sql), ["the table demo_things is not STRICT in the database and is STRICT in the schema"]);
}

#[test]
fn a_without_rowid_table() {
    let sql = edited(&[(") STRICT;", ") STRICT, WITHOUT ROWID;")]);
    assert_eq!(sentences(&sql), ["the table demo_things is WITHOUT ROWID in the database and has a rowid in the schema"]);
}

#[test]
fn a_missing_column() {
    let sql = edited(&[(N_LINE, "")]);
    assert_eq!(sentences(&sql), ["the table demo_things has no column n"]);
}

#[test]
fn an_extra_column() {
    let sql = edited(&[(LAST_LINE, "\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    \"extra\" TEXT\n)")]);
    assert_eq!(sentences(&sql), ["the table demo_things has the column extra, which the schema does not declare"]);
}

#[test]
fn another_type() {
    let sql = edited(&[("\"n\" INTEGER", "\"n\" TEXT")]);
    assert_eq!(
        differences_of(&sql),
        [Difference::ColumnChanged {
            table: "demo_things".into(),
            column: "n".into(),
            what: vec![ColumnChange::Type { current: "TEXT".into(), wanted: "INTEGER".into() }]
        }]
    );
    assert_eq!(sentences(&sql), ["the column demo_things.n is TEXT in the database and INTEGER in the schema"]);
}

#[test]
fn a_missing_not_null() {
    let sql = edited(&[("\"title\" TEXT NOT NULL", "\"title\" TEXT")]);
    assert_eq!(sentences(&sql), ["the column demo_things.title can hold null in the database and is NOT NULL in the schema"]);
}

#[test]
fn an_extra_not_null() {
    let sql = edited(&[("\"state\" TEXT", "\"state\" TEXT NOT NULL")]);
    assert_eq!(sentences(&sql), ["the column demo_things.state is NOT NULL in the database and can hold null in the schema"]);
}

#[test]
fn another_default() {
    let sql = edited(&[("\"n\" INTEGER NOT NULL DEFAULT 0", "\"n\" INTEGER NOT NULL DEFAULT 5")]);
    assert_eq!(sentences(&sql), ["the column demo_things.n has the default 5 in the database and the default 0 in the schema"]);
}

#[test]
fn a_missing_default() {
    let sql = edited(&[("\"n\" INTEGER NOT NULL DEFAULT 0", "\"n\" INTEGER NOT NULL")]);
    assert_eq!(sentences(&sql), ["the column demo_things.n has no default in the database and the default 0 in the schema"]);
}

#[test]
fn a_double_quoted_default_is_not_a_string_default() {
    // With SQLite's double-quoted-string misfeature, DEFAULT "x" stores the text x. It depends on a
    // compile option, so the comparison does not treat it as 'x' and says what differs.
    let sql = edited(&[("DEFAULT 'x'", "DEFAULT \"x\"")]);
    assert_eq!(sentences(&sql), ["the column demo_things.label has the default \"x\" in the database and the default 'x' in the schema"]);
}

#[test]
fn a_missing_check() {
    let sql = edited(&[(" CONSTRAINT \"ck_demo_things_flag\" CHECK (\"flag\" IN (0, 1))", "")]);
    assert_eq!(
        differences_of(&sql),
        [Difference::ColumnChanged {
            table: "demo_things".into(),
            column: "flag".into(),
            what: vec![ColumnChange::Check { current: None, wanted: Some("\"flag\" IN (0, 1)".into()) }]
        }]
    );
    assert_eq!(
        sentences(&sql),
        ["the column demo_things.flag has no check in the database and the check \"flag\" IN (0, 1) in the schema"]
    );
}

#[test]
fn a_check_with_other_values() {
    let sql = edited(&[("CHECK (\"flag\" IN (0, 1))", "CHECK (\"flag\" IN (0, 1, 2))")]);
    assert_eq!(
        sentences(&sql),
        ["the column demo_things.flag has the check \"flag\" IN (0, 1, 2) in the database and the check \"flag\" IN (0, 1) in the schema"]
    );
}

#[test]
fn another_delete_action() {
    let sql = edited(&[("ON DELETE RESTRICT", "ON DELETE CASCADE")]);
    assert_eq!(
        sentences(&sql),
        ["the column demo_things.owner has ON DELETE CASCADE in the database and ON DELETE RESTRICT in the schema"]
    );
}

#[test]
fn an_update_action() {
    let sql = edited(&[("ON DELETE RESTRICT", "ON DELETE RESTRICT ON UPDATE CASCADE")]);
    assert_eq!(
        sentences(&sql),
        ["the column demo_things.owner has ON UPDATE CASCADE in the database and ON UPDATE NO ACTION in the schema"]
    );
}

#[test]
fn a_reference_to_another_table() {
    let sql = edited(&[("REFERENCES \"users\"(\"id\")", "REFERENCES \"teams\"(\"id\")")]);
    assert_eq!(sentences(&sql), ["the column demo_things.owner references teams.id in the database and users.id in the schema"]);
}

#[test]
fn a_missing_reference() {
    let sql = edited(&[(" REFERENCES \"users\"(\"id\") ON DELETE RESTRICT", "")]);
    assert_eq!(
        differences_of(&sql),
        [Difference::ColumnChanged {
            table: "demo_things".into(),
            column: "owner".into(),
            what: vec![ColumnChange::ReferenceTarget { current: None, wanted: Some(("users".into(), "id".into())) }]
        }]
    );
    assert_eq!(sentences(&sql), ["the column demo_things.owner references nothing in the database and users.id in the schema"]);
}

#[test]
fn a_composite_primary_key() {
    let sql = edited(&[
        ("\"id\" TEXT PRIMARY KEY NOT NULL", "\"id\" TEXT NOT NULL"),
        (LAST_LINE, "\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    PRIMARY KEY (\"id\", \"title\")\n)"),
    ]);
    assert_eq!(sentences(&sql), ["the column demo_things.title is in the primary key in the database and not in the schema"]);
}

#[test]
fn a_generated_column() {
    let sql = edited(&[("\"n\" INTEGER NOT NULL DEFAULT 0", "\"n\" INTEGER NOT NULL GENERATED ALWAYS AS (0) STORED")]);
    assert_eq!(
        sentences(&sql),
        [
            "the column demo_things.n has no default in the database and the default 0 in the schema, and is a generated column in the database and an ordinary column in the schema"
        ]
    );
}

#[test]
fn a_collation() {
    let sql = edited(&[("\"title\" TEXT NOT NULL", "\"title\" TEXT NOT NULL COLLATE NOCASE")]);
    // The unique index on the column takes the column's collation.
    assert_eq!(
        sentences(&sql),
        [
            "the column demo_things.title has the collation NOCASE in the database and BINARY in the schema",
            "the table demo_things has no unique index on (title)",
            "the table demo_things has the index ix_demo_things:title, a unique index on (\"title\" COLLATE NOCASE), which the schema does not declare",
        ]
    );
}

#[test]
fn an_extra_table_check() {
    let sql = edited(&[(LAST_LINE, "\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    CONSTRAINT \"short\" CHECK (\"n\" < length(\"title\"))\n)")]);
    assert_eq!(sentences(&sql), ["the table demo_things has the check short \"n\" < length(\"title\"), which the schema does not declare"]);
}

#[test]
fn an_extra_index() {
    let sql = format!("{}\nCREATE INDEX \"extra\" ON \"demo_things\" (\"n\");", edited(&[]));
    assert_eq!(sentences(&sql), ["the table demo_things has the index extra, an index on (n), which the schema does not declare"]);
}

#[test]
fn a_duplicate_index_is_extra() {
    let sql = format!("{}\nCREATE INDEX \"zz_again\" ON \"demo_things\" (\"owner\", \"state\");", edited(&[]));
    assert_eq!(
        sentences(&sql),
        ["the table demo_things has the index zz_again, an index on (owner, state), which the schema does not declare"]
    );
}

#[test]
fn a_non_unique_index_where_a_unique_one_is_wanted() {
    let sql = edited(&[("CREATE UNIQUE INDEX \"ix_demo_things:title\"", "CREATE INDEX \"ix_demo_things:title\"")]);
    assert_eq!(
        sentences(&sql),
        [
            "the table demo_things has no unique index on (title)",
            "the table demo_things has the index ix_demo_things:title, an index on (title), which the schema does not declare",
        ]
    );
}

#[test]
fn a_partial_index() {
    let sql = edited(&[("(\"owner\", \"state\");", "(\"owner\", \"state\") WHERE n > 0;")]);
    assert_eq!(
        sentences(&sql),
        [
            "the table demo_things has no index on (owner, state)",
            "the table demo_things has the index ix_demo_things:owner,state, an index on (owner, state) where \"n\" > 0, which the schema does not declare",
        ]
    );
}

#[test]
fn an_index_with_an_expression_or_desc() {
    let sql = format!("{}\nCREATE INDEX lower_title ON demo_things (lower(title), n DESC);", edited(&[]));
    assert_eq!(
        sentences(&sql),
        ["the table demo_things has the index lower_title, an index on (lower(\"title\"), \"n\" DESC), which the schema does not declare"]
    );
}

#[test]
fn a_trigger() {
    let sql = format!("{}\nCREATE TRIGGER t AFTER INSERT ON demo_things BEGIN SELECT 1; END;", edited(&[]));
    assert_eq!(sentences(&sql), ["the database has the trigger t on demo_things, which the schema does not declare"]);
}

#[test]
fn a_view() {
    let sql = format!("{}\nCREATE VIEW v AS SELECT 1;", edited(&[]));
    assert_eq!(sentences(&sql), ["the database has the view v, which the schema does not declare"]);
}

#[test]
fn a_virtual_table() {
    let sql = format!("{}\nCREATE VIRTUAL TABLE demo_search USING fts5(body);", edited(&[]));
    assert_eq!(sentences(&sql), ["the database has the virtual table demo_search, which the schema does not declare"]);
}

#[test]
fn the_reverse_direction_names_what_the_schema_side_has() {
    // compare(wanted, current) with a database that has more: each kind reads from the other side.
    let sql = format!(
        "{}\nCREATE VIEW v AS SELECT 1;",
        edited(&[(") STRICT;", ");"), (LAST_LINE, "\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    CHECK (\"n\" < length(\"title\"))\n)")])
    );
    let current = shape_of(&sql);
    let wanted = wanted_shape(&things()).expect("shape");
    let reverse: Vec<String> = compare(&wanted, &current).iter().map(ToString::to_string).collect();
    assert_eq!(
        reverse,
        [
            "the table demo_things is STRICT in the database and is not STRICT in the schema",
            "the table demo_things has no check \"n\" < length(\"title\"), which the schema declares",
            "the schema declares the view v, which the database does not have",
        ]
    );
}

#[test]
fn several_changes_of_one_column_make_one_sentence() {
    let sql = edited(&[("\"n\" INTEGER NOT NULL DEFAULT 0", "\"n\" TEXT")]);
    assert_eq!(
        sentences(&sql),
        [
            "the column demo_things.n is TEXT in the database and INTEGER in the schema, and can hold null in the database and is NOT NULL in the schema, and has no default in the database and the default 0 in the schema"
        ]
    );
}

#[test]
fn the_order_is_by_table_then_kind_then_name() {
    let sql = format!(
        "{}\nCREATE INDEX \"extra\" ON \"demo_things\" (\"a_extra\");\nCREATE TABLE demo_old (id TEXT PRIMARY KEY NOT NULL) STRICT;\nCREATE TRIGGER a_trigger AFTER INSERT ON users BEGIN SELECT 1; END;",
        edited(&[
            (N_LINE, ""),
            ("\"title\" TEXT NOT NULL", "\"title\" TEXT"),
            ("\"label\" TEXT NOT NULL DEFAULT 'x'", "\"label\" TEXT NOT NULL DEFAULT 'y'"),
            (") STRICT;", ");"),
            (LAST_LINE, "\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    \"b_extra\" TEXT,\n    \"a_extra\" TEXT\n)"),
        ])
    );
    let first = sentences(&sql);
    assert_eq!(
        first,
        [
            "the database has the table demo_old, which the schema does not declare",
            "the table demo_things is not STRICT in the database and is STRICT in the schema",
            "the table demo_things has no column n",
            "the table demo_things has the column a_extra, which the schema does not declare",
            "the table demo_things has the column b_extra, which the schema does not declare",
            "the column demo_things.label has the default 'y' in the database and the default 'x' in the schema",
            "the column demo_things.title can hold null in the database and is NOT NULL in the schema",
            "the table demo_things has the index extra, an index on (a_extra), which the schema does not declare",
            "the database has the trigger a_trigger on users, which the schema does not declare",
        ]
    );
    assert_eq!(sentences(&sql), first, "the same shapes give the same list");
}

const ID_LINE: &str = "\"id\" TEXT PRIMARY KEY NOT NULL";
const TITLE_LINE: &str = "\"title\" TEXT NOT NULL";
const TITLE_INDEX: &str = "\nCREATE UNIQUE INDEX \"ix_demo_things:title\" ON \"demo_things\" (\"title\");";

fn with_table_constraint(constraint: &str) -> (&'static str, String) {
    (LAST_LINE, format!("\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    {constraint}\n)"))
}

fn sentences_with(edits: &[(&str, &str)]) -> Vec<String> {
    sentences(&edited(edits))
}

#[test]
fn a_conflict_clause_on_the_primary_key() {
    assert_eq!(
        sentences_with(&[(ID_LINE, "\"id\" TEXT PRIMARY KEY ON CONFLICT REPLACE NOT NULL")]),
        ["the column demo_things.id has ON CONFLICT REPLACE on its primary key in the database and not in the schema"]
    );
    let (from, to) = with_table_constraint("PRIMARY KEY (\"id\") ON CONFLICT ROLLBACK");
    assert_eq!(
        sentences_with(&[(ID_LINE, "\"id\" TEXT NOT NULL"), (from, &to)]),
        ["the column demo_things.id has ON CONFLICT ROLLBACK on its primary key in the database and not in the schema"]
    );
}

#[test]
fn a_conflict_clause_on_a_unique_constraint() {
    assert_eq!(
        sentences_with(&[(TITLE_LINE, "\"title\" TEXT NOT NULL UNIQUE ON CONFLICT REPLACE"), (TITLE_INDEX, "")]),
        ["the column demo_things.title has ON CONFLICT REPLACE on a UNIQUE constraint in the database and not in the schema"]
    );
    let (from, to) = with_table_constraint("UNIQUE (\"title\") ON CONFLICT ABORT");
    assert_eq!(
        sentences_with(&[(TITLE_INDEX, ""), (from, &to)]),
        ["the column demo_things.title has ON CONFLICT ABORT on a UNIQUE constraint in the database and not in the schema"]
    );
}

#[test]
fn a_conflict_clause_on_not_null() {
    assert_eq!(
        sentences_with(&[(TITLE_LINE, "\"title\" TEXT NOT NULL ON CONFLICT IGNORE")]),
        ["the column demo_things.title has ON CONFLICT IGNORE on its NOT NULL in the database and not in the schema"]
    );
    assert_eq!(
        sentences_with(&[(TITLE_LINE, "\"title\" TEXT CONSTRAINT nn NOT NULL ON CONFLICT FAIL")]),
        ["the column demo_things.title has ON CONFLICT FAIL on its NOT NULL in the database and not in the schema"]
    );
}

#[test]
fn a_conflict_clause_on_a_table_check_is_part_of_its_text() {
    // SQLite refuses the clause on a column CHECK, and takes (and ignores) it on a table CHECK.
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    assert!(conn.execute_batch("CREATE TABLE t (a INTEGER CHECK (a > 0) ON CONFLICT IGNORE)").is_err());
    conn.execute_batch("CREATE TABLE t (a INTEGER, CHECK (a > 0) ON CONFLICT IGNORE)").expect("table check");
    assert!(conn.execute_batch("INSERT INTO t VALUES (-1)").is_err(), "the clause does not make the insert a no-op");
    let (from, to) = with_table_constraint("CHECK (\"flag\" IN (0, 1)) ON CONFLICT IGNORE");
    assert_eq!(
        sentences_with(&[(" CONSTRAINT \"ck_demo_things_flag\" CHECK (\"flag\" IN (0, 1))", ""), (from, &to)]),
        [
            "the column demo_things.flag has the check \"flag\" IN (0, 1) ON CONFLICT IGNORE in the database and the check \"flag\" IN (0, 1) in the schema"
        ]
    );
}

#[test]
fn a_deferrable_foreign_key() {
    assert_eq!(
        sentences_with(&[("ON DELETE RESTRICT", "ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED")]),
        ["the column demo_things.owner has DEFERRABLE INITIALLY DEFERRED on its foreign key in the database and not in the schema"]
    );
    assert_eq!(
        sentences_with(&[("ON DELETE RESTRICT", "ON DELETE RESTRICT NOT DEFERRABLE")]),
        ["the column demo_things.owner has NOT DEFERRABLE on its foreign key in the database and not in the schema"]
    );
    let (from, to) =
        with_table_constraint("FOREIGN KEY (\"owner\") REFERENCES \"users\"(\"id\") ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED");
    assert_eq!(
        sentences_with(&[(" REFERENCES \"users\"(\"id\") ON DELETE RESTRICT", ""), (from, &to)]),
        ["the column demo_things.owner has DEFERRABLE INITIALLY DEFERRED on its foreign key in the database and not in the schema"]
    );
}

#[test]
fn autoincrement() {
    assert_eq!(
        sentences_with(&[(ID_LINE, "\"id\" INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL")]),
        [
            "the column demo_things.id is INTEGER in the database and TEXT in the schema, and has AUTOINCREMENT on its primary key in the database and not in the schema"
        ]
    );
}

#[test]
fn a_collation_or_desc_on_a_table_primary_key() {
    let (from, to) = with_table_constraint("PRIMARY KEY (\"id\" COLLATE NOCASE)");
    assert_eq!(
        sentences_with(&[(ID_LINE, "\"id\" TEXT NOT NULL"), (from, &to)]),
        ["the column demo_things.id has COLLATE NOCASE on its primary key in the database and not in the schema"]
    );
    let (from, to) = with_table_constraint("PRIMARY KEY (\"id\" DESC)");
    assert_eq!(
        sentences_with(&[(ID_LINE, "\"id\" TEXT NOT NULL"), (from, &to)]),
        ["the column demo_things.id has DESC on its primary key in the database and not in the schema"]
    );
}

#[test]
fn a_collation_on_a_table_unique_constraint() {
    let (from, to) = with_table_constraint("UNIQUE (\"title\" COLLATE NOCASE)");
    assert_eq!(
        sentences_with(&[(TITLE_INDEX, ""), (from, &to)]),
        [
            "the table demo_things has no unique index on (title)",
            "the table demo_things has the index sqlite_autoindex_demo_things_2, a unique index on (\"title\" COLLATE NOCASE), which the schema does not declare",
        ]
    );
}
