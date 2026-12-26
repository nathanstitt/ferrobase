//! Key reads (spec section 9): `Schema::key_field`, `Database::query_keys` and `Database::query_keys_delta`
//! on fixed data. A key read gives the rows whose key field is one of a set of values, under the read rule
//! and the field read rules of the user, as `Database::query` gives them.
use crate::support;

use std::path::Path;

use ferrobase_data::{
    Authority, CollectionName, Database, KeyError, MAX_DELTA_ENTRIES, MAX_SNAPSHOT_ROWS, Op, Options, PackageName, QueryError, Resume,
    ResumeRefusal, Row, RowId, Schema, User, Value, test_id,
};

const ALL: &str = r#""create": {}, "update": {}, "delete": {}"#;

/// `teams` has no read rule of its own beyond "everyone". `items` is readable when not private or owned by the
/// user; `secret` is readable by the row's owner. Its relations to `teams`: `team` (indexed), `hidden`
/// (indexed, with a field read rule), `loose` (no index) and `second` (the second column of an index). `deps`
/// is dependent: a dep is readable when its item is readable.
fn schema_json() -> String {
    format!(
        r#"{{
        "formatVersion": 7,
        "collections": {{
            "teams": {{
                "fields": {{ "name": {{ "type": "text", "required": false }} }},
                "indexes": [],
                "rules": {{ "read": {{}}, {ALL} }}
            }},
            "items": {{
                "fields": {{
                    "title": {{ "type": "text", "required": false }},
                    "owner": {{ "type": "text", "required": true }},
                    "private": {{ "type": "bool", "required": true }},
                    "secret": {{ "type": "text", "required": false, "read": {{ "owner": {{ "_eq": {{ "_user": "id" }} }} }} }},
                    "team": {{ "type": "relation", "target": "teams", "onDelete": "setNull", "required": false }},
                    "hidden": {{ "type": "relation", "target": "teams", "onDelete": "setNull", "required": false,
                                "read": {{ "owner": {{ "_eq": {{ "_user": "id" }} }} }} }},
                    "loose": {{ "type": "relation", "target": "teams", "onDelete": "setNull", "required": false }},
                    "second": {{ "type": "relation", "target": "teams", "onDelete": "setNull", "required": false }}
                }},
                "indexes": [
                    {{ "fields": ["team"], "unique": false }},
                    {{ "fields": ["hidden"], "unique": false }},
                    {{ "fields": ["title", "second"], "unique": false }}
                ],
                "rules": {{
                    "read": {{ "_or": [{{ "private": {{ "_eq": false }} }}, {{ "owner": {{ "_eq": {{ "_user": "id" }} }} }}] }},
                    {ALL}
                }}
            }},
            "deps": {{
                "fields": {{ "item": {{ "type": "relation", "target": "items", "onDelete": "cascade", "required": true }} }},
                "indexes": [{{ "fields": ["item"], "unique": false }}],
                "rules": {{
                    "read": {{ "_exists": {{ "_collection": "items", "_on": {{ "id": {{ "_field": "item" }}, "private": false }} }} }},
                    {ALL}
                }}
            }}
        }}
    }}"#
    )
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), &schema_json()).unwrap();
    schema.validate().unwrap();
    schema
}

fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{short}")).unwrap()
}

fn user(short: &str) -> User {
    ferrobase_data::test_user(test_id(short), "member")
}

fn tv(short: &str) -> Value {
    Value::Text(test_id(short))
}

fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn row(cells: &[(&str, Value)]) -> Row {
    cells.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn insert(short: &str, cells: &[(&str, Value)]) -> Op {
    Op::Insert { collection: name(short), row: row(cells) }
}

fn item(id: &str, owner: &str, private: bool, team: Option<&str>) -> Op {
    insert(
        "items",
        &[
            ("id", tv(id)),
            ("title", Value::Text(id.into())),
            ("owner", tv(owner)),
            ("private", Value::Bool(private)),
            ("secret", Value::Text(format!("secret of {id}"))),
            ("team", team.map_or(Value::Null, tv)),
        ],
    )
}

fn values(names: &[&str]) -> Vec<RowId> {
    names.iter().map(|name| RowId::from(test_id(name))).collect()
}

/// The ids of `rows` as the short names that made them.
fn names(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match row.get("id") {
            Some(Value::Text(id)) => {
                let bytes: Vec<u8> = (1..id.len() - 1)
                    .step_by(2)
                    .map(|at| u8::from_str_radix(&id[at..at + 2], 16).unwrap())
                    .take_while(|byte| *byte != 0)
                    .collect();
                String::from_utf8(bytes).unwrap()
            }
            other => panic!("a row without a text id: {other:?}"),
        })
        .collect()
}

// ---- key_field (spec 9.2) ----

#[test]
fn the_id_and_an_indexed_relation_with_no_field_read_rule_are_key_fields() {
    let schema = schema();
    let id = schema.key_field(&name("items"), "id").unwrap();
    assert_eq!((id.collection(), id.field()), (&name("items"), "id"));
    let team = schema.key_field(&name("items"), "team").unwrap();
    assert_eq!((team.collection(), team.field()), (&name("items"), "team"));
    // A dependent collection can have a key field: its read takes the rule with `exists`.
    assert!(schema.key_field(&name("deps"), "item").is_ok());
}

#[test]
fn each_refusal_of_a_key_field_has_its_reason_and_names_the_field() {
    let schema = schema();
    let refused = |collection: &str, field: &str| schema.key_field(&name(collection), field).unwrap_err();
    assert_eq!(refused("nothing", "id"), KeyError::UnknownCollection(name("nothing")));
    assert_eq!(refused("items", "nothing"), KeyError::UnknownField { field: "nothing".into() });
    assert_eq!(refused("items", "title"), KeyError::NotAllowed { field: "title".into(), reason: "it is not a relation" });
    assert_eq!(refused("items", "hidden"), KeyError::NotAllowed { field: "hidden".into(), reason: "it has a field read rule" });
    let unindexed = KeyError::NotAllowed { field: "loose".into(), reason: "it is not the first column of an index" };
    assert_eq!(refused("items", "loose"), unindexed);
    let second = KeyError::NotAllowed { field: "second".into(), reason: "it is not the first column of an index" };
    assert_eq!(refused("items", "second"), second);
    assert_eq!(refused("items", "hidden").to_string(), "the field \"hidden\" cannot be a key: it has a field read rule");
}

// ---- query_keys (spec 9.1, 9.3) ----

/// Teams `g1`, `g2`; items (owner, private, team): `i1` (alice, public, g1), `i2` (bob, private, g1),
/// `i3` (bob, public, g2), `i4` (alice, private, none), `i5` (bob, public, g1). Deps: `d1` of `i1`, `d2` of `i2`.
fn fixture(db: &Database) {
    let alice = user("alice");
    db.write(
        &alice,
        vec![
            insert("teams", &[("id", tv("g1"))]),
            insert("teams", &[("id", tv("g2"))]),
            item("i1", "alice", false, Some("g1")),
            item("i2", "bob", true, Some("g1")),
            item("i3", "bob", false, Some("g2")),
            item("i4", "alice", true, None),
            item("i5", "bob", false, Some("g1")),
            insert("deps", &[("id", tv("d1")), ("item", tv("i1"))]),
            insert("deps", &[("id", tv("d2")), ("item", tv("i2"))]),
        ],
    )
    .unwrap();
}

#[test]
fn a_key_read_gives_the_readable_rows_whose_field_is_in_the_set_projected_as_query_gives_them() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    fixture(&db);
    let schema = db.schema();
    let alice = user("alice");
    let by_team = db.query_keys(&alice, &schema.key_field(&name("items"), "team").unwrap(), &values(&["g1", "nothing"])).unwrap();
    // i2 is bob's private item: alice does not read it.
    assert_eq!(names(&by_team.rows), ["i1", "i5"]);
    let all = db.query(&alice, &name("items"), None).unwrap();
    assert_eq!(by_team.seq, all.seq);
    let expected: Vec<Row> =
        all.rows.iter().filter(|row| ["i1", "i5"].contains(&names(std::slice::from_ref(row))[0].as_str())).cloned().collect();
    assert_eq!(by_team.rows, expected, "projected as query projects: alice reads the secret of i1 only");
    assert!(!by_team.rows[1].contains_key("secret"));

    let by_id = db.query_keys(&alice, &schema.key_field(&name("items"), "id").unwrap(), &values(&["i4", "i2", "i3", "i4"])).unwrap();
    assert_eq!(names(&by_id.rows), ["i3", "i4"], "in id order, a value given twice once, a hidden row absent");
    let empty = db.query_keys(&alice, &schema.key_field(&name("items"), "id").unwrap(), &[]).unwrap();
    assert!(empty.rows.is_empty());

    let deps = db.query_keys(&alice, &schema.key_field(&name("deps"), "item").unwrap(), &values(&["i1", "i2"])).unwrap();
    assert_eq!(names(&deps.rows), ["d1"], "the rule with exists: the item of d2 is private");
}

#[test]
fn a_value_of_any_text_is_bound_and_matches_nothing() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    fixture(&db);
    let key = db.schema().key_field(&name("items"), "id").unwrap();
    let odd: Vec<RowId> = ["' OR 1=1 --", "\") OR (1=1", "]", "\u{0}", "{\"a\": 1}", "null"].into_iter().map(RowId::from).collect();
    let answer = db.query_keys(&user("alice"), &key, &odd).unwrap();
    assert!(answer.rows.is_empty(), "{:?}", answer.rows);
}

#[test]
fn a_key_read_of_more_than_max_snapshot_rows_is_too_many_rows() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user("alice");
    let mut ops = vec![insert("teams", &[("id", tv("g1"))])];
    ops.extend((0..=MAX_SNAPSHOT_ROWS).map(|index| item(&format!("i{index:05}"), "alice", false, Some("g1"))));
    db.write(&alice, ops).unwrap();
    let key = db.schema().key_field(&name("items"), "team").unwrap();
    assert_eq!(db.query_keys(&alice, &key, &values(&["g1"])).unwrap_err(), QueryError::TooManyRows { limit: MAX_SNAPSHOT_ROWS });
    db.write(&alice, vec![Op::Delete { collection: name("items"), id: RowId::from(test_id("i00000")) }]).unwrap();
    assert_eq!(db.query_keys(&alice, &key, &values(&["g1"])).unwrap().rows.len(), MAX_SNAPSHOT_ROWS);
}

#[test]
fn a_key_field_of_another_schema_is_refused_as_invalid_keys() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    // A schema in which `items.title` is an indexed relation: the database's schema does not allow it.
    let other_json = schema_json()
        .replace(
            r#""title": { "type": "text", "required": false }"#,
            r#""title": { "type": "relation", "target": "teams", "onDelete": "setNull", "required": false }"#,
        )
        .replace(r#"{ "fields": ["title", "second"], "unique": false }"#, r#"{ "fields": ["title"], "unique": false }"#);
    let mut other = Schema::from_compiled(&PackageName::parse("demo").unwrap(), &other_json).unwrap();
    other.validate().unwrap();
    let key = other.key_field(&name("items"), "title").unwrap();
    let refused = db.query_keys(&user("alice"), &key, &values(&["g1"])).unwrap_err();
    assert_eq!(refused.code(), "invalid_keys");
    let refused = db.query_keys_delta(&user("alice"), &key, &values(&["g1"]), 0).unwrap_err();
    assert_eq!(refused.code(), "invalid_keys");
}

// ---- query_keys_delta (spec 9.4, 12) ----

fn delta(resume: Resume) -> ferrobase_data::Delta {
    match resume {
        Resume::Delta(delta) => delta,
        Resume::Refused(refusal) => panic!("refused: {refusal:?}"),
    }
}

#[test]
fn a_key_delta_holds_the_changed_rows_in_the_set_and_deletes_for_the_others() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    let key = db.schema().key_field(&name("items"), "team").unwrap();
    let set = values(&["g1"]);
    let before = db.query_keys(&alice, &key, &set).unwrap();
    let since = before.seq;
    let update =
        |id: &str, cells: &[(&str, Value)]| Op::Update { collection: name("items"), id: RowId::from(test_id(id)), set: row(cells) };
    // Full authority: the batch changes rows that alice cannot read (a user's write of one is `not_found`).
    db.write_as(
        &Authority::Full,
        vec![
            // i1 leaves the set, i3 enters it, i5 changes in it, i2 becomes public, i4 changes outside it.
            update("i1", &[("team", tv("g2"))]),
            update("i3", &[("team", tv("g1"))]),
            update("i5", &[("title", Value::Text("new".into()))]),
            update("i2", &[("private", Value::Bool(false))]),
            update("i4", &[("title", Value::Text("other".into()))]),
            item("i6", "alice", false, Some("g1")),
            Op::Delete { collection: name("deps"), id: RowId::from(test_id("d1")) },
        ],
    )
    .unwrap();
    db.write(&alice, vec![Op::Delete { collection: name("items"), id: RowId::from(test_id("i6")) }]).unwrap();
    let delta = delta(db.query_keys_delta(&alice, &key, &set, since).unwrap());
    let fresh = db.query_keys(&alice, &key, &set).unwrap();
    assert_eq!(delta.seq, fresh.seq);
    assert_eq!(delta.rows, fresh.rows, "i2, i3 and i5 changed and are in the set now");
    // The known cost (spec section 20): i1 left the set, i4 changed outside it, and i6 was deleted.
    let deleted: Vec<String> = delta.deletes.iter().map(|id| names(&[row(&[("id", Value::Text(id.to_string()))])])[0].clone()).collect();
    assert_eq!(deleted, ["i1", "i4", "i6"]);
}

#[test]
fn a_key_delta_is_refused_for_the_reasons_of_a_delta_also_for_a_dependent_collection() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    fixture(&db);
    let alice = user("alice");
    let seq = db.seq().unwrap();
    let deps = db.schema().key_field(&name("deps"), "item").unwrap();
    assert_eq!(db.query_keys_delta(&alice, &deps, &values(&["i1"]), seq).unwrap(), Resume::Refused(ResumeRefusal::Dependent));
    let items = db.schema().key_field(&name("items"), "id").unwrap();
    assert_eq!(db.query_keys_delta(&alice, &items, &values(&["i1"]), seq + 1).unwrap(), Resume::Refused(ResumeRefusal::AboveSeq));
    let at = delta(db.query_keys_delta(&alice, &items, &values(&["i1"]), seq).unwrap());
    assert_eq!((at.rows.len(), at.deletes.len(), at.seq), (0, 0, seq));
}

#[test]
fn a_key_delta_counts_changed_rows_outside_the_set_toward_its_entry_limit() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user("alice");
    db.write(&alice, vec![insert("teams", &[("id", tv("g1"))]), insert("teams", &[("id", tv("g2"))])]).unwrap();
    let key = db.schema().key_field(&name("items"), "team").unwrap();
    let since = db.seq().unwrap();
    // MAX_DELTA_ENTRIES + 1 changed rows, none of them in the set: the delta is too large.
    let ops: Vec<Op> = (0..=MAX_DELTA_ENTRIES).map(|index| item(&format!("i{index:05}"), "alice", false, Some("g2"))).collect();
    db.write(&alice, ops).unwrap();
    assert_eq!(db.query_keys_delta(&alice, &key, &values(&["g1"]), since).unwrap(), Resume::Refused(ResumeRefusal::TooLarge));
}
