//! The length of a group name (1 to 100 characters) is an auth trigger on `user_groups`; the refusal is `invalid_row`.
//! Each test makes the core tables as the generator does, runs `install`, and writes as a manager (sync path, with the
//! rules of the core schema) or with full authority.
use std::path::Path;

use ferrobase_auth::schema::{PRIVATE_OBJECTS, TRIGGERS, install};
use ferrobase_data::{Authority, CollectionName, Database, Op, Options, PackageName, Row, Schema, Value, test_id, test_user};
use ferrobase_migrate::create_statements;
use ferrobase_sync::test_support::CORE_SCHEMA;

const INSERT: &str = "user_groups_name_check_insert";
const UPDATE: &str = "user_groups_name_check_update";

fn groups() -> CollectionName {
    CollectionName::parse("user_groups").expect("user_groups")
}

/// The core schema with the manager roles filled in (the server does this at start): `admin` is the one manager role.
fn schema() -> Schema {
    let text = CORE_SCHEMA.replace("$managerRoles", "admin");
    let mut schema = Schema::from_compiled(&PackageName::core(), &text).expect("the core schema");
    schema.validate().expect("valid");
    schema
}

/// The database in `dir` with the core tables, before `install` (the migrations of a new process).
fn open_bare(dir: &Path) -> Database {
    let schema = schema();
    let db = Database::open(&dir.join("db"), schema.clone(), Options::default()).expect("open");
    let tables = ["users", "user_groups", "group_members"].map(|table| (table, create_statements(&schema, table).expect("ddl")));
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        for (table, statements) in tables {
            let made: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = ?1)", [table], |r| r.get(0))?;
            if !made {
                for statement in statements {
                    conn.execute_batch(&statement)?;
                }
            }
        }
        Ok(())
    })
    .expect("writer")
    .expect("tables");
    db
}

fn open(dir: &Path) -> Database {
    let db = open_bare(dir);
    install(&db).expect("install");
    db
}

fn group(id: &str, name: &str) -> Op {
    let row: Row = [("id", Value::Text(test_id(id))), ("name", Value::Text(name.into())), ("description", Value::Null)]
        .map(|(key, value)| (key.to_string(), value))
        .into();
    Op::Insert { collection: groups(), row }
}

fn set(id: &str, field: &str, value: Value) -> Op {
    Op::Update { collection: groups(), id: test_id(id).into(), set: [(field.to_string(), value)].into() }
}

/// The names of the stored groups, read with full authority.
fn names(db: &Database) -> Vec<String> {
    db.with_writer(|conn| {
        conn.prepare("SELECT name FROM user_groups ORDER BY name")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()
    })
    .expect("writer")
    .expect("names")
}

fn triggers(db: &Database) -> Vec<String> {
    db.auth_read(|conn| {
        conn.prepare("SELECT name FROM sqlite_schema WHERE type = 'trigger' AND name LIKE 'user_groups%' ORDER BY name")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()
    })
    .expect("read")
}

fn manager() -> ferrobase_data::User {
    test_user(test_id("boss"), "admin")
}

/// N1 (B2, B3): 0 and 101 characters are `invalid_row` and change nothing; 1 and 100 pass; the count is of characters.
#[test]
fn a_name_must_have_1_to_100_characters() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(dir.path());
    assert_eq!(triggers(&db), [INSERT, UPDATE], "install makes both triggers");
    let long = "x".repeat(101);
    for (label, name) in [("empty", String::new()), ("101", long)] {
        let error = db.write(&manager(), vec![group("bad", &name)]).expect_err(label);
        assert_eq!(error.code(), "invalid_row", "{label}: {error}");
    }
    assert!(names(&db).is_empty(), "a refused insert leaves no row");
    let wide = "é".repeat(100);
    for (id, name) in [("one", "a".to_string()), ("hundred", "x".repeat(100)), ("wide", wide.clone())] {
        db.write(&manager(), vec![group(id, &name)]).unwrap_or_else(|error| panic!("{id}: {error}"));
    }
    assert_eq!(names(&db).len(), 3);
    assert!(names(&db).contains(&wide), "100 two-byte characters pass");
}

/// N2: an update of `name` is checked; an update of `description` only is not; full authority is checked too.
#[test]
fn an_update_is_checked_too() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(dir.path());
    db.write(&manager(), vec![group("g", "team")]).expect("insert");
    let error = db.write(&manager(), vec![set("g", "name", Value::Text(String::new()))]).expect_err("empty name");
    assert_eq!(error.code(), "invalid_row", "{error}");
    assert_eq!(names(&db), ["team"], "the row keeps its name");
    db.write(&manager(), vec![set("g", "description", Value::Text("d".into()))]).expect("description only");
    db.write(&manager(), vec![set("g", "name", Value::Text("crew".into()))]).expect("a valid new name");
    assert_eq!(names(&db), ["crew"]);
    let long = Value::Text("x".repeat(101));
    let error = db
        .write_as(&Authority::Full, vec![group("full", "x")])
        .and_then(|_| db.write_as(&Authority::Full, vec![set("full", "name", long)]));
    assert_eq!(error.expect_err("full authority").code(), "invalid_row");
    let error = db.write_as(&Authority::Full, vec![group("full2", &"x".repeat(101))]).expect_err("full insert");
    assert_eq!(error.code(), "invalid_row", "{error}");
    assert_eq!(names(&db), ["crew", "x"]);
}

/// N3: a trigger that a migration dropped before the guard comes back at the next `install`; the lists agree.
#[test]
fn the_trigger_comes_back() {
    assert!(TRIGGERS.iter().any(|(name, _)| *name == INSERT) && TRIGGERS.iter().any(|(name, _)| *name == UPDATE));
    assert!(PRIVATE_OBJECTS.contains(&INSERT) && PRIVATE_OBJECTS.contains(&UPDATE));
    let dir = tempfile::tempdir().expect("dir");
    drop(open(dir.path()));
    let db = open_bare(dir.path());
    db.with_writer(|conn| conn.execute_batch(r#"DROP TRIGGER "user_groups_name_check_insert""#)).expect("writer").expect("drop");
    assert_eq!(triggers(&db), [UPDATE]);
    install(&db).expect("install");
    assert_eq!(triggers(&db), [INSERT, UPDATE]);
}
