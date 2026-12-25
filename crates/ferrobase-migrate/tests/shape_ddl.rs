//! `create_from_shape`: the DDL that the down of a migration writes from a shape reads back as the same shape.
use crate::support;

use ferrobase_migrate::{DdlError, Shape, create_from_shape, create_statements, read_shape, wanted_shape};
use proptest::prelude::*;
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

/// The shape of a new database made by `create_from_shape` of every table of `shape`.
fn written_back(shape: &Shape) -> Shape {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    for (name, table) in &shape.tables {
        for statement in create_from_shape(name, table).unwrap_or_else(|e| panic!("{name}: {e}")) {
            conn.execute_batch(&statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
        }
    }
    read_shape(&conn).expect("read")
}

/// The last column line of the canonical DDL, with the closing parenthesis.
const LAST_LINE: &str = "\"_seq\" INTEGER NOT NULL DEFAULT 0\n)";

fn with_table_constraint(constraint: &str) -> (&'static str, String) {
    (LAST_LINE, format!("\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    {constraint}\n)"))
}

/// The databases of the shape and comparison tests that the generator can write back.
fn writable() -> Vec<String> {
    let title_index = "\nCREATE UNIQUE INDEX \"ix_demo_things:title\" ON \"demo_things\" (\"title\");";
    let (check_from, check_to) = with_table_constraint("CHECK (\"flag\" IN (0, 1)) ON CONFLICT IGNORE");
    let (unique_from, unique_to) = with_table_constraint("UNIQUE (\"title\" COLLATE NOCASE)");
    let (pk_from, pk_to) = with_table_constraint("PRIMARY KEY (\"id\", \"title\")");
    let (short_from, short_to) = with_table_constraint("CONSTRAINT \"short\" CHECK (\"n\" < length(\"title\"))");
    vec![
        edited(&[]),
        "create table demo_things (
            id text primary key not null, title TEXT NOT NULL UNIQUE, `state` text check(state in ('a','b')),
            [owner] text references users on delete restrict, flag int not null default (0) check ((flag IN (0, 1))),
            label TEXT NOT NULL DEFAULT 'x', n INT NOT NULL DEFAULT +0, data TEXT CHECK(JSON_VALID(data)),
            _version integer not null default 1) strict;
         create index things_by_owner on demo_things(owner, state);"
            .into(),
        edited(&[(") STRICT;", ");")]),
        edited(&[(") STRICT;", ") STRICT, WITHOUT ROWID;")]),
        edited(&[(
            "    \"n\" INTEGER NOT NULL DEFAULT 0 CONSTRAINT \"ck_demo_things_n\" CHECK (\"n\" BETWEEN -9007199254740991 AND 9007199254740991),\n",
            "",
        )]),
        edited(&[(LAST_LINE, "\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    \"extra\" TEXT\n)")]),
        edited(&[("\"n\" INTEGER", "\"n\" TEXT")]),
        edited(&[("\"n\" INTEGER", "\"n\" VARCHAR(10)"), (") STRICT;", ");")]),
        edited(&[("\"title\" TEXT NOT NULL", "\"title\" TEXT")]),
        edited(&[("\"state\" TEXT", "\"state\" TEXT NOT NULL")]),
        edited(&[("\"n\" INTEGER NOT NULL DEFAULT 0", "\"n\" INTEGER NOT NULL DEFAULT -5")]),
        edited(&[("\"n\" INTEGER NOT NULL DEFAULT 0", "\"n\" INTEGER NOT NULL DEFAULT (1 + 2)")]),
        edited(&[("DEFAULT 'x'", "DEFAULT CURRENT_TIMESTAMP")]),
        edited(&[("\"n\" INTEGER NOT NULL DEFAULT 0", "\"n\" INTEGER NOT NULL")]),
        edited(&[("DEFAULT 'x'", "DEFAULT \"x\"")]),
        edited(&[(" CONSTRAINT \"ck_demo_things_flag\" CHECK (\"flag\" IN (0, 1))", "")]),
        edited(&[("CHECK (\"flag\" IN (0, 1))", "CHECK (\"flag\" IN (0, 1, 2)) CHECK (\"flag\" >= 0)")]),
        edited(&[("ON DELETE RESTRICT", "ON DELETE CASCADE")]),
        edited(&[("ON DELETE RESTRICT", "ON DELETE RESTRICT ON UPDATE CASCADE")]),
        edited(&[("REFERENCES \"users\"(\"id\")", "REFERENCES \"teams\"(\"id\")")]),
        edited(&[(" REFERENCES \"users\"(\"id\") ON DELETE RESTRICT", "")]),
        edited(&[("\"id\" TEXT PRIMARY KEY NOT NULL", "\"id\" TEXT NOT NULL"), (pk_from, pk_to.as_str())]),
        edited(&[("\"title\" TEXT NOT NULL", "\"title\" TEXT NOT NULL COLLATE NOCASE")]),
        edited(&[(short_from, short_to.as_str())]),
        // Allowed text built from a variable: the DDL that the generator under test made, with one object added.
        format!("{}\nCREATE INDEX \"extra\" ON \"demo_things\" (\"n\");", edited(&[])),
        format!("{}\nCREATE INDEX \"zz_again\" ON \"demo_things\" (\"owner\", \"state\");", edited(&[])),
        edited(&[("CREATE UNIQUE INDEX \"ix_demo_things:title\"", "CREATE INDEX \"ix_demo_things:title\"")]),
        edited(&[("(\"owner\", \"state\");", "(\"owner\", \"state\") WHERE n > 0;")]),
        format!("{}\nCREATE INDEX lower_title ON demo_things (lower(title), n DESC);", edited(&[])),
        edited(&[(" CONSTRAINT \"ck_demo_things_flag\" CHECK (\"flag\" IN (0, 1))", ""), (check_from, check_to.as_str())]),
        edited(&[(title_index, ""), (unique_from, unique_to.as_str())]),
        "CREATE TABLE counters (n INTEGER PRIMARY KEY, label TEXT);".into(),
    ]
}

#[test]
fn every_writable_shape_reads_back_as_the_same_shape() {
    for sql in writable() {
        let shape = shape_of(&sql);
        assert_eq!(written_back(&shape), shape, "{sql}");
    }
    let wanted = wanted_shape(&things()).expect("wanted");
    assert_eq!(written_back(&wanted), wanted);
}

/// A plain index that ends with `_seq` (a column, not a field) is written as any index, and its table reads back as
/// the wanted shape.
#[test]
fn an_index_that_ends_with_seq_is_written_and_reads_back() {
    let collection = r#""log":{"fields":{"at":{"type":"date","required":true}},"indexes":[{"fields":["at","_seq"],"unique":false}],"rules":{"read":null,"create":null,"update":null,"delete":null}}"#;
    let json = format!(r#"{{"formatVersion":6,"collections":{{{collection}}}}}"#);
    let parsed = ferrobase_data::Schema::from_compiled(&ferrobase_data::PackageName::parse("demo").expect("package"), &json);
    assert!(parsed.is_ok(), "the schema check takes the index: {parsed:?}");
    let schema = parsed.expect("schema");
    let statements = create_statements(&schema, "demo_log").expect("ddl");
    assert!(statements.contains(&r#"CREATE INDEX "ix_demo_log:at,_seq" ON "demo_log" ("at", "_seq");"#.to_string()), "{statements:?}");
    let wanted = wanted_shape(&schema).expect("wanted");
    assert_eq!(shape_of(&statements.join("\n")).tables["demo_log"], wanted.tables["demo_log"]);
    assert_eq!(written_back(&wanted), wanted);
}

#[test]
fn the_shape_of_the_canonical_ddl_is_written_back_as_the_canonical_ddl() {
    let wanted = wanted_shape(&things()).expect("wanted");
    let mut canonical = create_statements(&things(), "demo_things").expect("ddl");
    canonical.sort();
    let mut written = create_from_shape("demo_things", &wanted.tables["demo_things"]).expect("ddl");
    written.sort();
    assert_eq!(written, canonical);
}

#[test]
fn a_clause_or_a_generated_column_is_not_written() {
    let cases = [
        (
            edited(&[("\"id\" TEXT PRIMARY KEY NOT NULL", "\"id\" TEXT PRIMARY KEY ON CONFLICT REPLACE NOT NULL")]),
            "the table demo_things cannot be written from its shape: the column id has ON CONFLICT REPLACE on its primary key, which the generator does not write",
        ),
        (
            edited(&[("ON DELETE RESTRICT", "ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED")]),
            "the table demo_things cannot be written from its shape: the column owner has DEFERRABLE INITIALLY DEFERRED on its foreign key, which the generator does not write",
        ),
        (
            edited(&[("\"n\" INTEGER NOT NULL DEFAULT 0", "\"n\" INTEGER NOT NULL GENERATED ALWAYS AS (0) STORED")]),
            "the table demo_things cannot be written from its shape: the column n is a generated column, and the shape does not keep its expression",
        ),
    ];
    for (sql, message) in cases {
        let shape = shape_of(&sql);
        let error = create_from_shape("demo_things", &shape.tables["demo_things"]).expect_err("not writable");
        assert!(matches!(error, DdlError::NotWritable { .. }), "{error:?}");
        assert_eq!(error.to_string(), message);
    }
}

proptest! {
    #[test]
    fn the_wanted_shape_of_any_schema_reads_back_as_the_same_shape(schema in support::schema()) {
        let wanted = wanted_shape(&schema).expect("wanted");
        prop_assert_eq!(written_back(&wanted), wanted);
    }
}
