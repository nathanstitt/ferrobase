//! The read of a follow (plan mail-1b, Task 6, ruling 12): `Database::follow_read` gives the changes of some collections
//! after a sequence number, in commit order, at most `FOLLOW_LIMIT`, with no split of a commit, and refuses a number
//! below the horizon. The database has a package collection `fb/items` and the core `user_groups` and `group_members`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each statement is static with bound values.
use crate::support;

use std::{os::unix::fs::PermissionsExt as _, sync::Arc, time::Duration};

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, FOLLOW_LIMIT, FollowError, Op, Options, PackageName, Row, Schema, TestClock, Value,
    test_id,
};

const ALL: &str = r#"{ "read": {}, "create": {}, "update": {}, "delete": {} }"#;

/// The time of the test clock, in milliseconds.
const NOW: i64 = 1_700_000_000_000;

/// The retention of the tombstones of the tests.
const RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);

fn core_schema() -> Schema {
    let json = format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "users": {{ "fields": {{ "name": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }},
            "user_groups": {{ "fields": {{ "name": {{ "type": "text", "required": true }} }}, "indexes": [], "rules": {ALL} }},
            "group_members": {{
                "fields": {{
                    "group_id": {{ "type": "relation", "target": "user_groups", "onDelete": "cascade", "required": true }},
                    "user": {{ "type": "relation", "target": "users", "onDelete": "cascade", "required": true }}
                }},
                "indexes": [],
                "rules": {ALL}
            }}
        }}
    }}"#
    );
    Schema::from_compiled(&PackageName::builtin(), &json).unwrap()
}

fn schema() -> Schema {
    let json = format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "items": {{ "fields": {{ "title": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }}
        }}
    }}"#
    );
    let mut schema = core_schema();
    schema.merge(Schema::from_compiled(&PackageName::parse("fb").unwrap(), &json).unwrap()).unwrap();
    // A package whose name starts with the name of `fb`: its collection is never in a read of `fb/items`.
    schema.merge(Schema::from_compiled(&PackageName::parse("fbx").unwrap(), &json).unwrap()).unwrap();
    schema.validate().unwrap();
    schema
}

fn items() -> CollectionName {
    CollectionName::parse("fb/items").unwrap()
}

fn groups() -> CollectionName {
    CollectionName::parse("user_groups").unwrap()
}

fn members() -> CollectionName {
    CollectionName::parse("group_members").unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| (field.to_string(), value.clone())).collect()
}

fn item(id: &str, title: &str) -> Op {
    Op::Insert { collection: items(), row: row(&[("id", text(id)), ("title", text(title))]) }
}

/// The id of the item `n` of a test: ids in the order of `n`.
fn item_id(n: usize) -> String {
    test_id(&format!("i{n:05}"))
}

struct Fx {
    db: Database,
    clock: TestClock,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let clock = TestClock::at(NOW);
    let options =
        Options { clock: Arc::new(clock.clone()), durability: Durability::Off, tombstone_retention: RETENTION, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db, clock, _dir: dir }
}

impl Fx {
    fn write(&self, ops: Vec<Op>) -> u64 {
        self.db.write_as(&Authority::Full, ops).unwrap()
    }

    /// Writes the items `from..to` in one commit and gives its sequence number.
    fn items(&self, from: usize, to: usize) -> u64 {
        self.write((from..to).map(|n| item(&item_id(n), "t")).collect())
    }
}

/// The (collection, id, seq, deleted) of each change of a read.
fn shape(changes: &[(CollectionName, String, u64, Option<Row>)]) -> Vec<(String, String, u64, bool)> {
    changes.iter().map(|(collection, id, seq, row)| (collection.to_string(), id.clone(), *seq, row.is_none())).collect()
}

/// F1 (B4): four commits of an item and a group; the read gives the item once (its newest row, at the seq of the update)
/// and the group deleted (at the seq of the delete), in the order of the numbers. `through` is the newest number.
#[test]
fn changes_come_in_commit_order() {
    let fx = open();
    let (one, a) = (test_id("item-1"), test_id("group-a"));
    let inserted = fx.write(vec![item(&one, "first")]);
    let grouped = fx.write(vec![Op::Insert { collection: groups(), row: row(&[("id", text(&a)), ("name", text("staff"))]) }]);
    let updated = fx.write(vec![Op::Update { collection: items(), id: one.as_str().into(), set: row(&[("title", text("second"))]) }]);
    let deleted = fx.write(vec![Op::Delete { collection: groups(), id: a.as_str().into() }]);
    assert!(inserted < grouped && grouped < updated && updated < deleted);

    let read = fx.db.follow_read(&[items(), groups()], 0).unwrap();
    assert_eq!(read.through, fx.db.seq().unwrap());
    assert_eq!(
        shape(&read.changes),
        vec![(items().to_string(), one.clone(), updated, false), (groups().to_string(), a.clone(), deleted, true),]
    );
    let newest = read.changes[0].3.as_ref().unwrap();
    assert_eq!(newest.get("title"), Some(&text("second")), "the newest row of the item");

    // A collection that is not in the list gives no change, and a read with no change still moves to the newest number.
    // `fbx/items` has the same short name and a package name that starts with `fb`: it is not `fb/items` (M6).
    let user = test_id("user-1");
    fx.write(vec![Op::Insert { collection: CollectionName::parse("users").unwrap(), row: row(&[("id", text(&user))]) }]);
    fx.write(vec![Op::Insert { collection: CollectionName::parse("fbx/items").unwrap(), row: row(&[("id", text(&test_id("x-1")))]) }]);
    let after = fx.db.follow_read(&[items(), groups()], read.through).unwrap();
    assert!(after.changes.is_empty(), "{:?}", shape(&after.changes));
    assert_eq!(after.through, fx.db.seq().unwrap());
    // The twin: a collection in the list gives its change.
    let membership = row(&[("id", text(&test_id("m-1"))), ("group_id", text(&test_id("group-c"))), ("user", text(&user))]);
    let joined = fx.write(vec![
        Op::Insert { collection: groups(), row: row(&[("id", text(&test_id("group-c"))), ("name", text("dev"))]) },
        Op::Insert { collection: members(), row: membership },
    ]);
    let read_members = fx.db.follow_read(&[members()], after.through).unwrap();
    assert_eq!(shape(&read_members.changes), vec![(members().to_string(), test_id("m-1"), joined, false)]);
}

/// F2: the window is paged at a commit. 1500 items in 3 commits of 500: the first read gives the first 2 commits and ends
/// at the second; the next read gives the third. With 3 commits of 400, the limit ends inside the third commit: the read
/// leaves that commit out whole and ends at the second.
#[test]
fn a_window_is_paged_at_a_commit() {
    let fx = open();
    let start = fx.db.seq().unwrap();
    let first = fx.items(0, 500);
    let second = fx.items(500, 1000);
    let third = fx.items(1000, 1500);

    let read = fx.db.follow_read(&[items()], start).unwrap();
    assert_eq!(read.changes.len(), FOLLOW_LIMIT);
    assert_eq!(read.through, second);
    assert!(read.changes.iter().all(|(_, _, seq, _)| *seq == first || *seq == second));
    let next = fx.db.follow_read(&[items()], read.through).unwrap();
    assert_eq!(next.changes.len(), 500);
    assert!(next.changes.iter().all(|(_, _, seq, row)| *seq == third && row.is_some()));
    assert_eq!(next.through, third);

    let start = fx.db.seq().unwrap();
    let first = fx.items(2000, 2400);
    let second = fx.items(2400, 2800);
    let third = fx.items(2800, 3200);
    let read = fx.db.follow_read(&[items()], start).unwrap();
    assert_eq!(read.changes.len(), 800, "the cut commit is left out whole");
    assert!(read.changes.iter().all(|(_, _, seq, _)| *seq == first || *seq == second));
    assert_eq!(read.through, second);
    let next = fx.db.follow_read(&[items()], read.through).unwrap();
    assert_eq!(next.changes.len(), 400);
    assert!(next.changes.iter().all(|(_, _, seq, _)| *seq == third));
    assert_eq!(next.through, third);
}

/// F3: one commit of 1500 items is given whole by one read.
#[test]
fn one_large_commit_is_given_whole() {
    let fx = open();
    let start = fx.db.seq().unwrap();
    let only = fx.items(0, 1500);
    let read = fx.db.follow_read(&[items()], start).unwrap();
    assert_eq!(read.changes.len(), 1500);
    assert!(read.changes.iter().all(|(_, _, seq, _)| *seq == only));
    assert_eq!(read.through, only);
    let mut ids: Vec<&String> = read.changes.iter().map(|(_, id, _, _)| id).collect();
    ids.dedup();
    assert_eq!(ids.len(), 1500, "each item one time");
}

/// F4: after a trim raises the horizon to h, a read from h - 1 is `BelowHorizon { horizon: h }`; the twin: a read from h
/// passes.
#[test]
fn below_the_horizon_is_refused() {
    let fx = open();
    let one = test_id("item-1");
    fx.write(vec![item(&one, "t")]);
    fx.write(vec![Op::Delete { collection: items(), id: one.as_str().into() }]);
    fx.write(vec![item(&test_id("item-2"), "t")]);
    fx.clock.advance(RETENTION * 2);
    fx.db.trim_now().unwrap();
    let horizon = fx.db.horizon().unwrap();
    assert!(horizon > 0, "the trim raised the horizon");

    assert_eq!(fx.db.follow_read(&[items()], horizon - 1), Err(FollowError::BelowHorizon { horizon }));
    let read = fx.db.follow_read(&[items()], horizon).unwrap();
    assert_eq!(read.through, fx.db.seq().unwrap());
}

/// A `with_writer` change has no `_seq`: a follow from the number before it is `BelowHorizon { horizon: S + 1 }`, so the
/// follower reads again in full. The twin: a follow from S + 1 passes, through S + 1.
#[test]
fn a_raw_change_in_with_writer_refuses_a_follow_from_the_old_number() {
    let fx = open();
    let one = test_id("item-1");
    let s = fx.write(vec![item(&one, "t")]);
    fx.db.with_writer(move |conn| conn.execute(r#"UPDATE "fb_items" SET "title" = 'x' WHERE id = ?1"#, [one]).unwrap()).unwrap();
    assert_eq!(fx.db.follow_read(&[items()], s), Err(FollowError::BelowHorizon { horizon: s + 1 }));
    let read = fx.db.follow_read(&[items()], s + 1).unwrap();
    assert_eq!(read.through, s + 1);
}

fn delete_item(id: &str) -> Op {
    Op::Delete { collection: items(), id: id.into() }
}

/// F7 (fix round 1, I1, ruling R29): a row that changed two or more times in the window is there one time, its newest
/// state at its newest number. A delete and a re-insert in two commits give the live row; a re-insert and a delete give
/// the tombstone; a delete and a re-insert in one commit give the live row (it is live at `through`).
#[test]
fn a_row_is_there_one_time() {
    let fx = open();
    let (one, two, three) = (test_id("item-1"), test_id("item-2"), test_id("item-3"));
    fx.write(vec![item(&one, "a"), item(&two, "a"), item(&three, "a")]);
    let start = fx.db.seq().unwrap();

    fx.write(vec![delete_item(&one)]);
    let back = fx.write(vec![item(&one, "b")]);

    fx.write(vec![delete_item(&two)]);
    fx.write(vec![item(&two, "b")]);
    let gone = fx.write(vec![delete_item(&two)]);

    let same = fx.write(vec![delete_item(&three), item(&three, "b")]);

    let read = fx.db.follow_read(&[items()], start).unwrap();
    assert_eq!(
        shape(&read.changes),
        vec![
            (items().to_string(), one.clone(), back, false),
            (items().to_string(), two.clone(), gone, true),
            (items().to_string(), three.clone(), same, false),
        ]
    );
    // The twin: a row that changed one time is there with its one change.
    let four = test_id("item-4");
    let made = fx.write(vec![item(&four, "a")]);
    let read = fx.db.follow_read(&[items()], read.through).unwrap();
    assert_eq!(shape(&read.changes), vec![(items().to_string(), four, made, false)]);
}

/// F8 (fix round 1, I2 and M3): a collection that the schema does not have is `CollectionsChanged`, not a storage error.
/// The twin: a collection of the schema passes.
#[test]
fn an_unknown_collection_is_a_changed_set() {
    let fx = open();
    let gone = CollectionName::parse("fb/notes").unwrap();
    assert_eq!(fx.db.follow_read(&[items(), gone], 0), Err(FollowError::CollectionsChanged));
    assert!(fx.db.follow_read(&[items()], 0).is_ok());
}

/// F9 (fix round 1, M3): a collection of the schema whose table the read does not have (an operation dropped it before
/// it installed the new schema) is `CollectionsChanged`, not a storage error. The twin: a collection with its table passes.
#[test]
fn a_missing_table_is_a_changed_set() {
    let fx = open();
    fx.db.with_writer(|conn| conn.execute_batch(r#"DROP TABLE "fbx_items";"#)).unwrap().unwrap();
    let after = fx.db.horizon().unwrap();
    let fbx = CollectionName::parse("fbx/items").unwrap();
    assert_eq!(fx.db.follow_read(&[items(), fbx], after), Err(FollowError::CollectionsChanged));
    assert!(fx.db.follow_read(&[items()], after).is_ok());
}

/// F10 (fix round 2, a): a table whose columns are not the fields of the schema (an operation committed new columns and
/// did not install its schema yet) is `CollectionsChanged`, not a storage error. The seam: the table is changed by the
/// writer, and the schema is not. The twin: a table with the columns of its fields passes.
#[test]
fn changed_columns_are_a_changed_set() {
    let fx = open();
    fx.db.with_writer(|conn| conn.execute_batch(r#"ALTER TABLE "fbx_items" DROP COLUMN "title";"#)).unwrap().unwrap();
    let after = fx.db.horizon().unwrap();
    let fbx = CollectionName::parse("fbx/items").unwrap();
    assert_eq!(fx.db.follow_read(&[items(), fbx], after), Err(FollowError::CollectionsChanged));
    assert!(fx.db.follow_read(&[items()], after).is_ok());
}

/// F11 (final wave of mail-1b, item R32): a table whose column of a field has another declared type (an operation
/// changed the type of a field from text to int, and did not install its schema yet) is `CollectionsChanged`, not a
/// storage error at the read of a row. The twin: the same table made again with the type of the schema passes.
#[test]
fn a_changed_column_type_is_a_changed_set() {
    for (declared, changed) in [("INTEGER", true), ("TEXT", false)] {
        let fx = open();
        let make = match declared {
            "INTEGER" => {
                r#"DROP TABLE "fbx_items"; CREATE TABLE "fbx_items" ("id" TEXT PRIMARY KEY NOT NULL, "title" INTEGER,
                "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;"#
            }
            _ => {
                r#"DROP TABLE "fbx_items"; CREATE TABLE "fbx_items" ("id" TEXT PRIMARY KEY NOT NULL, "title" TEXT,
                "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;"#
            }
        };
        fx.db.with_writer(move |conn| conn.execute_batch(make)).unwrap().unwrap();
        let after = fx.db.horizon().unwrap();
        let fbx = CollectionName::parse("fbx/items").unwrap();
        let read = fx.db.follow_read(&[items(), fbx], after);
        assert_eq!(read == Err(FollowError::CollectionsChanged), changed, "the title column is {declared}: {read:?}");
    }
}

/// F12 (final wave of mail-1b, item 8, ruling R37): the delete of a user or of a group removes its memberships by the
/// foreign key (`ON DELETE CASCADE`), and a follow of `group_members` sees each membership go: the cascade writes a
/// tombstone, as a direct delete does. Each path of a delete: a record write of a group, a record write of a user, the
/// system write `Op::Delete` of a user (the path of `ops::user_purge`, foreign key), and the path of
/// `ops::user_delete` (1c spec 6a): the user stays, and SQL in `also` of a system write deletes the
/// memberships of the user; the change capture takes that delete too. The twin: the other membership stays, with no
/// change.
#[test]
fn a_cascade_delete_of_a_membership_is_followed() {
    for path in ["group", "user", "purge", "system user"] {
        let fx = open();
        let users = CollectionName::parse("users").unwrap();
        let (ann, bob, staff, dev) = (test_id("ann"), test_id("bob"), test_id("staff"), test_id("dev"));
        let (gone, kept) = (test_id("m-gone"), test_id("m-kept"));
        // `gone` is the membership of ann in staff; `kept` is the membership of bob in dev.
        fx.write(vec![
            Op::Insert { collection: users.clone(), row: row(&[("id", text(&ann))]) },
            Op::Insert { collection: users.clone(), row: row(&[("id", text(&bob))]) },
            Op::Insert { collection: groups(), row: row(&[("id", text(&staff)), ("name", text("staff"))]) },
            Op::Insert { collection: groups(), row: row(&[("id", text(&dev)), ("name", text("dev"))]) },
            Op::Insert { collection: members(), row: row(&[("id", text(&gone)), ("group_id", text(&staff)), ("user", text(&ann))]) },
            Op::Insert { collection: members(), row: row(&[("id", text(&kept)), ("group_id", text(&dev)), ("user", text(&bob))]) },
        ]);
        let after = fx.db.seq().unwrap();
        let deleted = match path {
            "group" => fx.write(vec![Op::Delete { collection: groups(), id: staff.as_str().into() }]),
            "user" => fx.write(vec![Op::Delete { collection: users.clone(), id: ann.as_str().into() }]),
            "purge" => {
                let op = Op::Delete { collection: users.clone(), id: ann.as_str().into() };
                fx.db.system_write(vec![op], |_| Ok::<(), ferrobase_data::WriteError>(())).unwrap().0
            }
            _ => {
                let user = ann.clone();
                fx.db
                    .system_write(Vec::new(), move |tx| {
                        tx.execute("DELETE FROM group_members WHERE user = ?1", [user])?;
                        Ok::<(), ferrobase_data::WriteError>(())
                    })
                    .unwrap()
                    .0
            }
        };
        let read = fx.db.follow_read(&[members()], after).unwrap();
        assert_eq!(shape(&read.changes), vec![(members().to_string(), gone.clone(), deleted, true)], "the delete of a {path}");
    }
}
