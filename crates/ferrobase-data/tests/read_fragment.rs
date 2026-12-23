//! The fragment of a collection for a read as a user (`read_fragment`, design 4 of plan user-sql-read): the rows of
//! `SELECT * FROM <fragment>` are the rows of the rule path (`Database::query`, with each hidden field null), for random
//! data and random users; and the forms of its two speed changes (folded parts, the column form of a grant).
//!
//! The schema is the ledger of `crates/ferrobase-js/examples/user_sql_bench.rs` in small (a `ferrobase-data` test cannot
//! read the example), with a pure rule collection, a join-step rule, a grant of another storage class, a session rule
//! and a collection with no read rule.
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use ferrobase_data::{
    Authority, CollectionName, Database, Op, Options, PackageAccess, PackageName, Piece, Row, RowId, Schema, SqlRow, SqlScope, SqlValue,
    User, Value, test_id,
};
use proptest::prelude::*;

use crate::support;

const ADMIN: &str = r#"{"_user":{"role":{"_eq":"admin"}}}"#;

/// "A row of `members` has the company `field` of the row and the user."
fn member_of(field: &str) -> String {
    format!(r#"{{"_exists":{{"_collection":"members","_on":{{"company":{{"_field":"{field}"}},"user":{{"_user":"id"}}}}}}}}"#)
}

/// "The user is an admin, or a member of the company `field` of the row" (the rule of the bench).
fn company_rule(field: &str) -> String {
    format!(r#"{{"_or":[{ADMIN},{}]}}"#, member_of(field))
}

fn text(required: bool) -> String {
    format!(r#"{{ "type": "text", "required": {required} }}"#)
}

/// The compiled ledger schema of package `books`. `accounts.company` is required (the column form with no null); the
/// company of `lines` and `entries` is required when `required` is set (as in the bench), else it can be null.
/// `members.notice` is a relation to `notices`, whose rule is pure (null in the random data), for the expanded deltas of
/// `optimize_plans`.
pub(crate) fn ledger_json(required: bool) -> String {
    let t = text(false);
    let company = text(required);
    let required_company = text(true);
    let companies = company_rule("id");
    let rows = company_rule("company");
    let members = format!(r#"{{"_or":[{ADMIN},{{"user":{{"_eq":{{"_user":"id"}}}}}}]}}"#);
    let notices = format!(r#"{{"_or":[{ADMIN},{{"audience":{{"_eq":{{"_user":"role"}}}}}}]}}"#);
    let entries = r#"{"_exists":{"_collection":"companies","_on":{"id":{"_field":"company"}},
        "_through":{"_collection":"members","_on":{"company":{"_other":"id"},"user":{"_user":"id"}}}}}"#;
    let tagged = r#"{"_exists":{"_collection":"levels","_on":{"n":{"_field":"level"},"user":{"_user":"id"}}}}"#;
    let gated = r#"{"_session":{"kind":{"_eq":"server"}}}"#;
    let memo = r#"{ "type": "text", "required": false, "read": {"_user":{"role":{"_in":["admin","accountant"]}}} }"#;
    let note = r#"{ "type": "text", "required": false, "read": {"amount":{"_gt":0}} }"#;
    format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "companies": {{ "fields": {{ "name": {t} }}, "indexes": [], "rules": {{ "read": {companies} }} }},
            "members": {{
                "fields": {{ "company": {t}, "user": {t}, "role": {t},
                    "notice": {{ "type": "relation", "target": "notices", "onDelete": "setNull", "required": false }} }},
                "indexes": [{{ "fields": ["user", "company"], "unique": false }}, {{ "fields": ["company", "user"], "unique": false }}],
                "rules": {{ "read": {members} }}
            }},
            "accounts": {{
                "fields": {{ "company": {required_company}, "code": {t}, "name": {t}, "kind": {t} }},
                "indexes": [{{ "fields": ["company", "code"], "unique": false }}],
                "rules": {{ "read": {rows} }}
            }},
            "entries": {{
                "fields": {{ "company": {company}, "date": {t}, "memo": {t} }},
                "indexes": [{{ "fields": ["company", "date"], "unique": false }}],
                "rules": {{ "read": {entries} }}
            }},
            "lines": {{
                "fields": {{ "company": {company}, "entry": {t}, "account": {t}, "date": {t}, "amount": {{ "type": "int", "required": false }},
                    "memo": {memo}, "note": {note} }},
                "indexes": [{{ "fields": ["company", "account", "date"], "unique": false }}, {{ "fields": ["company", "date"], "unique": false }},
                    {{ "fields": ["entry"], "unique": false }}],
                "rules": {{ "read": {rows} }}
            }},
            "notices": {{ "fields": {{ "audience": {t}, "body": {t} }}, "indexes": [], "rules": {{ "read": {notices} }} }},
            "levels": {{ "fields": {{ "n": {{ "type": "int", "required": false }}, "user": {t} }}, "indexes": [], "rules": {{}} }},
            "tagged": {{ "fields": {{ "level": {t} }}, "indexes": [], "rules": {{ "read": {tagged} }} }},
            "gated": {{ "fields": {{ "body": {t} }}, "indexes": [], "rules": {{ "read": {gated} }} }},
            "hidden": {{ "fields": {{ "body": {t} }}, "indexes": [], "rules": {{}} }}
        }}
    }}"#
    )
}

pub(crate) fn ledger(required: bool) -> Schema {
    Schema::from_compiled(&PackageName::parse("books").unwrap(), &ledger_json(required)).unwrap()
}

pub(crate) fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("books/{short}")).unwrap()
}

/// A database with the ledger's tables; the company of `lines` and `entries` can be null.
fn open(dir: &Path) -> Database {
    open_ledger(dir, false)
}

/// A database with the tables of `ledger(required)`.
pub(crate) fn open_ledger(dir: &Path, required: bool) -> Database {
    let db = Database::open(&dir.join("data"), ledger(required), Options::default()).unwrap();
    let ddl = support::ddl(&ledger(required));
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

/// One row to insert: the table's short name and its cells (absent cells are null).
#[derive(Debug, Clone)]
pub(crate) struct Insert {
    pub(crate) collection: &'static str,
    pub(crate) cells: Vec<(&'static str, Value)>,
}

/// Inserts the rows on the writer, with a static text for each column set.
pub(crate) fn insert_all(db: &Database, rows: Vec<Insert>) {
    db.with_writer(move |conn| {
        let tx = conn.transaction().unwrap();
        for row in &rows {
            let columns: Vec<String> = row.cells.iter().map(|(column, _)| format!("\"{column}\"")).collect();
            let marks = vec!["?"; row.cells.len()].join(", ");
            // Test text from fixed column names of the ledger, never from a value.
            let sql = format!("INSERT INTO \"books_{}\" ({}) VALUES ({marks})", row.collection, columns.join(", "));
            let values: Vec<SqlValue> = row.cells.iter().map(|(_, value)| sql_value(value)).collect();
            tx.prepare_cached(&sql).unwrap().execute(rusqlite::params_from_iter(values.iter())).unwrap();
        }
        tx.commit().unwrap();
    })
    .unwrap();
}

fn sql_value(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Int(int) => SqlValue::Int(*int),
        Value::Text(text) => SqlValue::Text(text.clone()),
        other => panic!("a ledger cell holds only text, int or null: {other:?}"),
    }
}

fn opt_text(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::Text)
}

/// The field names of a collection of the ledger.
fn fields(collection: &CollectionName) -> Vec<String> {
    ledger(false).collections[collection].fields.keys().cloned().collect()
}

/// The rows of the rule path, each with every field (a hidden field null), as JSON texts.
fn rule_rows(db: &Database, user: &User, collection: &CollectionName) -> BTreeSet<String> {
    let names = fields(collection);
    db.query(user, collection, None)
        .unwrap()
        .rows
        .iter()
        .map(|row: &Row| {
            let object: serde_json::Map<String, serde_json::Value> = names
                .iter()
                .map(|name| {
                    let value = match row.get(name) {
                        None | Some(Value::Null) => serde_json::Value::Null,
                        Some(Value::Text(text)) => serde_json::Value::from(text.clone()),
                        Some(Value::Int(int)) => serde_json::Value::from(*int),
                        Some(other) => panic!("a ledger value holds only text, int or null: {other:?}"),
                    };
                    (name.clone(), value)
                })
                .collect();
            serde_json::Value::Object(object).to_string()
        })
        .collect()
}

/// The rows of `SELECT * FROM <fragment>`, as JSON texts with the fields of the collection.
fn fragment_rows(db: &Database, user: &User, collection: &CollectionName) -> BTreeSet<String> {
    let names = fields(collection);
    db.fragment_rows_for_tests(user, collection)
        .unwrap()
        .iter()
        .map(|row: &SqlRow| {
            let columns: BTreeSet<&String> = row.keys().collect();
            assert_eq!(columns, names.iter().collect::<BTreeSet<_>>(), "the columns of the fragment are the fields");
            let object: serde_json::Map<String, serde_json::Value> = names.iter().map(|name| (name.clone(), row[name].clone())).collect();
            serde_json::Value::Object(object).to_string()
        })
        .collect()
}

fn assert_same_rows(db: &Database, user: &User, collection: &CollectionName) {
    assert_eq!(fragment_rows(db, user, collection), rule_rows(db, user, collection), "{collection} for {user:?}");
}

const ALL: [&str; 10] = ["companies", "members", "accounts", "entries", "lines", "notices", "levels", "tagged", "gated", "hidden"];

fn company(index: usize) -> String {
    test_id(&format!("c{index}"))
}

fn user_id(index: usize) -> String {
    test_id(&format!("u{index}"))
}

/// Random ledger data: the companies `c0` to `c3`, memberships of the users `u0` to `u3` (a company can be null), and
/// rows of each collection whose company can be null.
fn data() -> impl Strategy<Value = Vec<Insert>> {
    let company_ref = proptest::option::weighted(0.75, 0..4_usize);
    let members = proptest::collection::vec((company_ref.clone(), 0..4_usize), 0..8);
    // `accounts.company` is required.
    let accounts = proptest::collection::vec((0..4_usize).prop_map(Some), 0..5);
    let lines =
        proptest::collection::vec((company_ref.clone(), -3..4_i64, proptest::option::of("[a-c]"), proptest::option::of("[x-z]")), 0..10);
    let entries = proptest::collection::vec(company_ref, 0..5);
    let audience = proptest::option::of(prop_oneof![Just("admin"), Just("member"), Just("accountant")]);
    let notices = proptest::collection::vec(audience, 0..4);
    let levels = proptest::collection::vec((proptest::option::of(1..4_i64), 0..4_usize), 0..5);
    let tagged = proptest::collection::vec(proptest::option::of(prop_oneof![Just("1"), Just("2"), Just("x")]), 0..5);
    (members, accounts, lines, entries, notices, levels, tagged).prop_map(|(members, accounts, lines, entries, notices, levels, tagged)| {
        let mut rows = Vec::new();
        let reference = |index: Option<usize>| opt_text(index.map(company));
        for c in 0..4 {
            rows.push(Insert {
                collection: "companies",
                cells: vec![("id", Value::Text(company(c))), ("name", Value::Text(format!("C{c}")))],
            });
        }
        for (i, (c, u)) in members.into_iter().enumerate() {
            rows.push(Insert {
                collection: "members",
                cells: vec![
                    ("id", Value::Text(test_id(&format!("m{i}")))),
                    ("company", reference(c)),
                    ("user", Value::Text(user_id(u))),
                    ("role", Value::Text("member".into())),
                ],
            });
        }
        for (i, c) in accounts.into_iter().enumerate() {
            rows.push(Insert {
                collection: "accounts",
                cells: vec![("id", Value::Text(test_id(&format!("a{i}")))), ("company", reference(c))],
            });
        }
        for (i, (c, amount, memo, note)) in lines.into_iter().enumerate() {
            rows.push(Insert {
                collection: "lines",
                cells: vec![
                    ("id", Value::Text(test_id(&format!("l{i}")))),
                    ("company", reference(c)),
                    ("amount", Value::Int(amount)),
                    ("memo", opt_text(memo)),
                    ("note", opt_text(note)),
                ],
            });
        }
        for (i, c) in entries.into_iter().enumerate() {
            rows.push(Insert {
                collection: "entries",
                cells: vec![("id", Value::Text(test_id(&format!("e{i}")))), ("company", reference(c))],
            });
        }
        for (i, audience) in notices.into_iter().enumerate() {
            rows.push(Insert {
                collection: "notices",
                cells: vec![("id", Value::Text(test_id(&format!("n{i}")))), ("audience", opt_text(audience.map(str::to_string)))],
            });
        }
        for (i, (n, u)) in levels.into_iter().enumerate() {
            rows.push(Insert {
                collection: "levels",
                cells: vec![
                    ("id", Value::Text(test_id(&format!("v{i}")))),
                    ("n", n.map_or(Value::Null, Value::Int)),
                    ("user", Value::Text(user_id(u))),
                ],
            });
        }
        for (i, level) in tagged.into_iter().enumerate() {
            rows.push(Insert {
                collection: "tagged",
                cells: vec![("id", Value::Text(test_id(&format!("t{i}")))), ("level", opt_text(level.map(str::to_string)))],
            });
        }
        for (i, collection) in ["gated", "hidden"].into_iter().enumerate() {
            rows.push(Insert {
                collection,
                cells: vec![("id", Value::Text(test_id(&format!("g{i}")))), ("body", Value::Text("b".into()))],
            });
        }
        rows
    })
}

/// The users `u0` to `u4` (`u4` is a member of no company), each with a random role and session kind.
fn users() -> impl Strategy<Value = Vec<User>> {
    let role = prop_oneof![Just("admin"), Just("accountant"), Just("member"), Just("")];
    proptest::collection::vec((role, any::<bool>()), 5).prop_map(|users| {
        users
            .into_iter()
            .enumerate()
            .map(|(index, (role, server))| {
                if server { User::server(user_id(index).into(), role.to_string()) } else { ferrobase_data::test_user(user_id(index), role) }
            })
            .collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// For each user and collection, the rows of the fragment are the rows of the rule path with each hidden field null.
    #[test]
    fn fragment_rows_equal_the_rule_path_for_random_users(rows in data(), users in users()) {
        let dir = ferrobase_testlog::private_tempdir();
        let db = open(dir.path());
        insert_all(&db, rows);
        for user in &users {
            for collection in ALL {
                assert_same_rows(&db, user, &name(collection));
            }
        }
    }
}

fn member(index: usize, role: &str) -> User {
    ferrobase_data::test_user(user_id(index), role)
}

fn membership(i: usize, company: Option<String>, user: usize) -> Insert {
    Insert {
        collection: "members",
        cells: vec![("id", Value::Text(test_id(&format!("m{i}")))), ("company", opt_text(company)), ("user", Value::Text(user_id(user)))],
    }
}

fn line(i: usize, company: Option<String>) -> Insert {
    Insert {
        collection: "lines",
        cells: vec![("id", Value::Text(test_id(&format!("l{i}")))), ("company", opt_text(company)), ("amount", Value::Int(1))],
    }
}

/// How many values of `values` are the text `text`.
fn count_text(values: &[SqlValue], text: &str) -> usize {
    values.iter().filter(|value| **value == SqlValue::Text(text.to_string())).count()
}

#[test]
fn a_collection_used_twice_binds_its_values_once() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert_all(&db, vec![membership(0, Some(company(0)), 1)]);
    let user = member(1, "member");
    // `members` binds the user id in its row part, `tagged` in its correlated `exists`.
    let (sqls, values, _) = db.fragments_for_tests(&user, &[name("members"), name("members"), name("tagged")]).unwrap();
    assert_eq!(sqls[0], sqls[1]);
    assert_eq!(count_text(&values, &user_id(1)), 1, "{values:?}");
    let id = values.iter().position(|v| *v == SqlValue::Text(user_id(1))).unwrap() + 1;
    // the read rule of `members` binds only the user id (the admin part folds away)
    assert_eq!(marks(&sqls[0]), BTreeSet::from([id]), "{}", sqls[0]);
    assert!(marks(&sqls[2]).contains(&id), "{}", sqls[2]);
}

/// The numbers of the `?N` marks of a text.
fn marks(sql: &str) -> BTreeSet<usize> {
    sql.split('?').skip(1).filter_map(|rest| rest.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()).collect()
}

/// The user is a member of `count` companies, and each company has one line.
fn grant_case(count: usize) -> (tempfile::TempDir, Database) {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let mut rows = Vec::new();
    for c in 0..count {
        rows.push(membership(c, Some(test_id(&format!("k{c}"))), 1));
        rows.push(line(c, Some(test_id(&format!("k{c}")))));
    }
    rows.push(line(count, Some(test_id("other"))));
    rows.push(line(count + 1, None));
    insert_all(&db, rows);
    (dir, db)
}

#[test]
fn over_64_grant_values_use_json_each() {
    let user = member(1, "member");
    let (_dir, db) = grant_case(64);
    let (sql, values) = db.fragment_for_tests(&user, &name("lines")).unwrap();
    assert!(sql.contains("+r.\"company\" COLLATE BINARY IN (?") && !sql.contains("json_each"), "{sql}");
    assert!((0..64).all(|c| count_text(&values, &test_id(&format!("k{c}"))) == 1), "{values:?}");
    assert_eq!(fragment_rows(&db, &user, &name("lines")).len(), 64);
    assert_same_rows(&db, &user, &name("lines"));

    let (_dir, db) = grant_case(65);
    let (sql, values) = db.fragment_for_tests(&user, &name("lines")).unwrap();
    let list = values.iter().position(|value| matches!(value, SqlValue::Text(text) if text.starts_with('['))).expect("one JSON list");
    assert!(sql.contains(&format!("+r.\"company\" COLLATE BINARY IN (SELECT value FROM json_each(?{}))", list + 1)), "{sql}");
    assert!((0..65).all(|c| count_text(&values, &test_id(&format!("k{c}"))) == 0), "{values:?}");
    assert_eq!(fragment_rows(&db, &user, &name("lines")).len(), 65);
    assert_same_rows(&db, &user, &name("lines"));
}

#[test]
fn no_grant_value_is_zero() {
    let user = member(1, "member");
    let (_dir, db) = grant_case(0);
    let (sql, values) = db.fragment_for_tests(&user, &name("lines")).unwrap();
    assert!(sql.ends_with(" WHERE (0))"), "{sql}");
    assert_eq!(count_text(&values, &user_id(1)), 0, "the grant read binds the user, the fragment does not: {values:?}");
    assert!(fragment_rows(&db, &user, &name("lines")).is_empty());
    assert_same_rows(&db, &user, &name("lines"));
}

#[test]
fn a_null_grant_adds_is_null() {
    let user = member(1, "member");
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert_all(
        &db,
        vec![
            membership(0, None, 1),
            membership(1, Some(company(0)), 1),
            line(0, None),
            line(1, Some(company(0))),
            line(2, Some(company(1))),
        ],
    );
    let (sql, _) = db.fragment_for_tests(&user, &name("lines")).unwrap();
    assert!(sql.contains("OR r.\"company\" IS NULL"), "{sql}");
    assert_eq!(fragment_rows(&db, &user, &name("lines")).len(), 2);
    assert_same_rows(&db, &user, &name("lines"));
    // only the null grant: the null line
    let other = member(2, "member");
    insert_all(&db, vec![membership(2, None, 2)]);
    let (sql, _) = db.fragment_for_tests(&other, &name("lines")).unwrap();
    assert!(sql.contains("(r.\"company\" IS NULL)"), "{sql}");
    assert_eq!(fragment_rows(&db, &other, &name("lines")).len(), 1);
    assert_same_rows(&db, &other, &name("lines"));
}

#[test]
fn session_values_fold_with_the_server_session() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert_all(&db, vec![Insert { collection: "gated", cells: vec![("id", Value::Text(test_id("g0")))] }]);
    let server = User::server(user_id(1).into(), "member".into());
    let (sql, values) = db.fragment_for_tests(&server, &name("gated")).unwrap();
    assert!(sql.ends_with(" WHERE (1))"), "{sql}");
    assert!(values.is_empty(), "{values:?}");
    assert_eq!(fragment_rows(&db, &server, &name("gated")).len(), 1);
    assert_same_rows(&db, &server, &name("gated"));
    let signed_in = member(1, "member");
    let (sql, _) = db.fragment_for_tests(&signed_in, &name("gated")).unwrap();
    assert!(sql.ends_with(" WHERE (0))"), "{sql}");
    assert_same_rows(&db, &signed_in, &name("gated"));
}

#[test]
fn a_grant_of_another_class_keeps_the_correlated_form() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let level = |i: usize, n: Option<i64>, user: usize| Insert {
        collection: "levels",
        cells: vec![
            ("id", Value::Text(test_id(&format!("v{i}")))),
            ("n", n.map_or(Value::Null, Value::Int)),
            ("user", Value::Text(user_id(user))),
        ],
    };
    let tagged = |i: usize, level: Option<&str>| Insert {
        collection: "tagged",
        cells: vec![("id", Value::Text(test_id(&format!("t{i}")))), ("level", opt_text(level.map(str::to_string)))],
    };
    insert_all(&db, vec![level(0, Some(1), 1), level(1, None, 1), tagged(0, Some("1")), tagged(1, None), tagged(2, Some("x"))]);
    let user = member(1, "member");
    let (sql, _) = db.fragment_for_tests(&user, &name("tagged")).unwrap();
    assert!(sql.contains("(EXISTS (SELECT 1 FROM main.\"books_levels\" AS o0 WHERE "), "{sql}");
    assert!(!sql.contains(" IN ("), "{sql}");
    assert_same_rows(&db, &user, &name("tagged"));
}

#[test]
fn an_exists_through_a_join_reads_the_grant_once() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let entry = |i: usize, company: Option<String>| Insert {
        collection: "entries",
        cells: vec![("id", Value::Text(test_id(&format!("e{i}")))), ("company", opt_text(company))],
    };
    let mut rows: Vec<Insert> = (0..3).map(|c| Insert { collection: "companies", cells: vec![("id", Value::Text(company(c)))] }).collect();
    rows.extend([membership(0, Some(company(0)), 1), membership(1, Some(company(2)), 1), membership(2, Some(company(1)), 2)]);
    rows.extend([entry(0, Some(company(0))), entry(1, Some(company(1))), entry(2, Some(company(2))), entry(3, None)]);
    insert_all(&db, rows);
    let user = member(1, "member");
    let (sqls, _, reads) = db.fragments_for_tests(&user, &[name("entries"), name("entries")]).unwrap();
    assert!(sqls[0].contains("+r.\"company\" COLLATE BINARY IN (?"), "{}", sqls[0]);
    assert_eq!(sqls[0], sqls[1]);
    assert_eq!(reads, 1, "one grant read with the join step; the second use is the same fragment from the cache of the read");
    assert_same_rows(&db, &user, &name("entries"));
    assert_eq!(fragment_rows(&db, &user, &name("entries")).len(), 2);
    // `accounts`, `lines` and `companies` have one grant (the companies of the user's rows of `members`): one read.
    let (_, _, reads) = db.fragments_for_tests(&user, &[name("accounts"), name("lines"), name("companies")]).unwrap();
    assert_eq!(reads, 1);
}

/// The `audit` collection of `audit_read`, whose read rule is `_auditTarget`: the rows of the rule path as JSON texts,
/// each with every field (a hidden field null). A `json` field is its parsed value on both sides.
fn audit_rule_rows(db: &Database, user: &User) -> BTreeSet<String> {
    let names = audit_fields();
    db.query(user, &audit(), None)
        .unwrap()
        .rows
        .iter()
        .map(|row: &Row| {
            let object: serde_json::Map<String, serde_json::Value> = names
                .iter()
                .map(|name| {
                    let value = match row.get(name) {
                        None | Some(Value::Null) => serde_json::Value::Null,
                        Some(Value::Text(text)) => serde_json::Value::from(text.clone()),
                        Some(Value::Int(int)) => serde_json::Value::from(*int),
                        Some(Value::Bool(flag)) => serde_json::Value::from(*flag),
                        Some(Value::Json(json)) => json.clone(),
                        Some(other) => panic!("an audit value is text, int, bool, json or null: {other:?}"),
                    };
                    (name.clone(), value)
                })
                .collect();
            serde_json::Value::Object(object).to_string()
        })
        .collect()
}

/// The rows of `audit` of a fragment or a read statement, as `audit_rule_rows` writes them.
fn audit_sql_rows(rows: Vec<SqlRow>) -> BTreeSet<String> {
    let names = audit_fields();
    rows.into_iter()
        .map(|row| {
            let columns: BTreeSet<&String> = row.keys().collect();
            assert_eq!(columns, names.iter().collect::<BTreeSet<_>>(), "the columns are the fields of audit");
            let object: serde_json::Map<String, serde_json::Value> = names
                .iter()
                .map(|name| {
                    let value = match &row[name] {
                        serde_json::Value::String(text) if name == "changes" => serde_json::from_str(text).unwrap(),
                        other => other.clone(),
                    };
                    (name.clone(), value)
                })
                .collect();
            serde_json::Value::Object(object).to_string()
        })
        .collect()
}

fn audit() -> CollectionName {
    CollectionName::parse("audit").unwrap()
}

fn audit_fields() -> Vec<String> {
    crate::audit_read::schema_with(crate::audit_read::set()).collections[&audit()].fields.keys().cloned().collect()
}

/// The rows of `audit` for `who` by the rule path, by its fragment and by a read statement as the user (code of `demo`)
/// are the same, and their records are `records`.
fn assert_audit_rows(db: &Database, who: &str, records: &[&str]) {
    let user = crate::audit_read::user(who);
    let rule = audit_rule_rows(db, &user);
    assert_eq!(audit_sql_rows(db.fragment_rows_for_tests(&user, &audit()).unwrap()), rule, "the fragment of audit for {who}");
    let demo = PackageName::parse("demo").unwrap();
    let scope = SqlScope { package: demo.clone(), access: Arc::new(PackageAccess::single(demo)) };
    let pieces = [Piece::Text("SELECT * FROM ".into()), Piece::Table(audit())];
    assert_eq!(audit_sql_rows(db.read_once_for_tests(&user, &scope, &pieces, &[]).unwrap()), rule, "a read of audit as {who}");
    let mut found: Vec<String> = db
        .query(&user, &audit(), None)
        .unwrap()
        .rows
        .iter()
        .map(|row| match row.get("record") {
            Some(Value::Text(record)) => record.clone(),
            other => panic!("an audit row has a record: {other:?}"),
        })
        .collect();
    found.sort();
    let mut expected: Vec<String> = records.iter().map(|short| test_id(short)).collect();
    expected.sort();
    assert_eq!(found, expected, "the audit records that {who} reads");
}

/// A read as a user of `audit` follows `_auditTarget` as the rule path does: a superuser reads every row, a member of the
/// group reads the rows of the group's records, a user outside it reads only the rows of `memo` (each user reads it),
/// and after a delete the parent branch gives each reader of the parent group the rows of the deleted record.
#[test]
fn a_read_of_the_audit_collection_follows_its_rule() {
    let (db, _dir) = crate::audit_read::open(crate::audit_read::set());
    assert_audit_rows(&db, "dave", &["s1", "c1", "o1"]);
    assert_audit_rows(&db, "carol", &["s1", "c1", "o1"]);
    assert_audit_rows(&db, "bob", &["o1"]);
    // Each table of the branches is in `main`, as in each other fragment: a temp table of the same name never answers.
    let (sql, _) = db.fragment_for_tests(&crate::audit_read::user("bob"), &audit()).unwrap();
    for table in ["users", "demo_shared", "demo_chain", "demo_memo", "user_groups", "group_members"] {
        assert!(sql.contains(&format!("main.\"{table}\"")), "{table} in {sql}");
    }
    assert!(!sql.contains("FROM \"") && !sql.contains("JOIN \""), "a table with no schema: {sql}");

    let delete = |collection: &str, id: &str| Op::Delete {
        collection: CollectionName::parse(collection).unwrap(),
        id: RowId::from(test_id(id).as_str()),
    };
    db.write_as(&Authority::Full, vec![delete("demo/shared", "s1")]).unwrap();
    assert_audit_rows(&db, "bob", &["o1", "s1", "s1"]);
    assert_audit_rows(&db, "carol", &["s1", "c1", "o1", "s1"]);
    assert_audit_rows(&db, "dave", &["s1", "c1", "o1", "s1"]);
}

/// `docs` has a read rule of the correlated form (an `exists` with two row pairs stays `EXISTS`), `cards` one of the
/// column form (one row pair); `grants` and `extras` have no rule.
const HIDDEN_SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "cards": {
            "fields": { "owner": { "type": "text", "required": false }, "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": { "_exists": { "_collection": "grants",
                "_on": { "owner": { "_field": "owner" }, "member": { "_user": "id" } } } } }
        },
        "docs": {
            "fields": { "owner": { "type": "text", "required": false }, "team": { "type": "text", "required": false },
                "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": { "_exists": { "_collection": "grants",
                "_on": { "owner": { "_field": "owner" }, "team": { "_field": "team" }, "member": { "_user": "id" } } } } }
        },
        "grants": {
            "fields": { "owner": { "type": "text", "required": false }, "team": { "type": "text", "required": false },
                "member": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {}
        },
        "extras": { "fields": { "x": { "type": "int", "required": false } }, "indexes": [], "rules": {} }
    }
}"#;

/// A database of `HIDDEN_SCHEMA`: one granted doc and card ("alpha"), one row of `extras`, and, when `hidden` is set,
/// one doc and one card that the user cannot read ("secret").
fn hidden_rows_db(dir: &Path, hidden: bool) -> Database {
    let schema = Schema::from_compiled(&PackageName::parse("books").unwrap(), HIDDEN_SCHEMA).unwrap();
    let db = Database::open(&dir.join("data"), schema.clone(), Options::default()).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let doc = |i: usize, owner: &str, title: &str| Insert {
        collection: "docs",
        cells: vec![
            ("id", Value::Text(test_id(&format!("d{i}")))),
            ("owner", Value::Text(owner.into())),
            ("team", Value::Text("t".into())),
            ("title", Value::Text(title.into())),
        ],
    };
    let grant = Insert {
        collection: "grants",
        cells: vec![
            ("id", Value::Text(test_id("g0"))),
            ("owner", Value::Text("o1".into())),
            ("team", Value::Text("t".into())),
            ("member", Value::Text(user_id(1))),
        ],
    };
    let other = Insert { collection: "extras", cells: vec![("id", Value::Text(test_id("x0"))), ("x", Value::Int(1))] };
    let card = |i: usize, owner: &str, title: &str| Insert {
        collection: "cards",
        cells: vec![
            ("id", Value::Text(test_id(&format!("c{i}")))),
            ("owner", Value::Text(owner.into())),
            ("title", Value::Text(title.into())),
        ],
    };
    let mut rows = vec![grant, other, doc(0, "o1", "alpha"), card(0, "o1", "alpha")];
    if hidden {
        rows.extend([doc(1, "o2", "secret"), card(1, "o2", "secret")]);
    }
    insert_all(&db, rows);
    db
}

/// The rows of a read as user 1 of `pieces`, as JSON texts, or the error.
fn hidden_read(db: &Database, pieces: &[Piece]) -> Result<BTreeSet<String>, String> {
    let books = PackageName::parse("books").unwrap();
    let scope = SqlScope { package: books.clone(), access: Arc::new(PackageAccess::single(books)) };
    db.read_once_for_tests(&member(1, "member"), &scope, pieces, &[])
        .map(|rows| rows.iter().map(|row| serde_json::to_string(row).unwrap()).collect())
        .map_err(|error| format!("{error:?}"))
}

/// A term that raises an error (`integer overflow`) only on the title of the hidden doc.
const RAISE: &str = "iif(t.title GLOB 'se*', abs(-9223372036854775808), 1)";

/// The reads of the hidden-row test over `collection`: an outer `WHERE`, a `JOIN … ON`, and an outer `WHERE` with an
/// `ORDER BY`.
fn hidden_reads(collection: &str) -> Vec<Vec<Piece>> {
    let text = |part: String| Piece::Text(part);
    let table = || Piece::Table(name(collection));
    vec![
        vec![text("SELECT count(*) AS n FROM ".into()), table(), text(format!(" AS t WHERE {RAISE}"))],
        vec![
            text("SELECT count(*) AS n FROM ".into()),
            table(),
            text(" AS t JOIN ".into()),
            Piece::Table(name("extras")),
            text(format!(" AS o ON {RAISE}")),
        ],
        vec![text("SELECT t.title FROM ".into()), table(), text(format!(" AS t WHERE {RAISE} ORDER BY t.title"))],
    ]
}

/// A hidden row never reaches an outer expression: a term that raises an error only on the value of a hidden row gives
/// the answer of the same read with no hidden row, in the `WHERE` of the outer query and in a `JOIN … ON`. The
/// correlated form (`docs`) has the barrier; the column form (`cards`) has none, and needs none.
#[test]
fn a_hidden_row_never_reaches_an_outer_expression() {
    for collection in ["docs", "cards"] {
        for pieces in hidden_reads(collection) {
            let shown = ferrobase_testlog::private_tempdir();
            let expected = hidden_read(&hidden_rows_db(shown.path(), false), &pieces);
            assert!(expected.is_ok(), "{pieces:?} with no hidden row: {expected:?}");
            let hidden = ferrobase_testlog::private_tempdir();
            assert_eq!(hidden_read(&hidden_rows_db(hidden.path(), true), &pieces), expected, "{pieces:?}");
        }
    }
    let dir = ferrobase_testlog::private_tempdir();
    let db = hidden_rows_db(dir.path(), true);
    let (docs, _) = db.fragment_for_tests(&member(1, "member"), &name("docs")).unwrap();
    assert!(docs.contains("(EXISTS (") && docs.ends_with(" LIMIT -1)"), "{docs}");
    let (cards, _) = db.fragment_for_tests(&member(1, "member"), &name("cards")).unwrap();
    assert!(cards.contains(" IN (?") && !cards.contains("LIMIT"), "{cards}");
}
