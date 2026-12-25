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
        Value::Real(real) => SqlValue::Real(*real),
        other => panic!("a test cell holds only text, int, real or null: {other:?}"),
    }
}

fn opt_text(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::Text)
}

/// The field names of a collection of the ledger, or of `cells` of the tuple test.
fn fields(collection: &CollectionName) -> Vec<String> {
    let found = ledger(false).collections.get(collection).cloned();
    found.unwrap_or_else(|| tuple_schema(false).collections[collection].clone()).fields.keys().cloned().collect()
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

/// The rule collections of the hidden-row test, each with the fields `owner`, `team` and `title` and an index on `title`
/// (a column that no rule reads), and its read rule:
///
/// - `cards`: the column form (one row pair, a list of parameters);
/// - `notes`: the column form with more than 64 grant values (`json_each`);
/// - `routes`: the column form of an `exists` through a join step;
/// - `labels`: a pure rule that reads the row;
/// - `docs`: the tuple form (two row pairs);
/// - `pages`: the tuple form in an `_or` with the admin rule (a member keeps the `exists`, an admin folds to true);
/// - `memos`: the tuple form under `_not`;
/// - `trips`: the tuple form through a join step;
/// - `reals`: the correlated form (two row pairs, one of them `real`).
///
/// `grants`, `wide`, `teams`, `blocks` and `scores` have no rule; `extras` has a rule that is true for a member.
const HIDDEN: [&str; 9] = ["cards", "notes", "routes", "labels", "docs", "pages", "memos", "trips", "reals"];

/// The collections of `HIDDEN` whose fragment has the barrier: the rule keeps a correlated `exists` after the fold.
const CORRELATED: [&str; 1] = ["reals"];

/// The collections of `HIDDEN` whose rule has two row fields of the text class.
const TUPLES: [&str; 4] = ["docs", "pages", "memos", "trips"];

fn hidden_schema() -> String {
    let grant_owner = r#"{"_exists":{"_collection":"grants","_on":{"owner":{"_field":"owner"},"member":{"_user":"id"}}}}"#;
    let wide_owner = r#"{"_exists":{"_collection":"wide","_on":{"owner":{"_field":"owner"},"member":{"_user":"id"}}}}"#;
    let team_through = r#"{"_exists":{"_collection":"teams","_on":{"id":{"_field":"team"}},
        "_through":{"_collection":"grants","_on":{"team":{"_other":"id"},"member":{"_user":"id"}}}}}"#;
    let grant_both = r#"{"_exists":{"_collection":"grants",
        "_on":{"owner":{"_field":"owner"},"team":{"_field":"team"},"member":{"_user":"id"}}}}"#;
    let admin_or_grant = format!(r#"{{"_or":[{ADMIN},{grant_both}]}}"#);
    let not_blocked = r#"{"_not":{"_exists":{"_collection":"blocks","_on":{"owner":{"_field":"owner"},"team":{"_field":"team"}}}}}"#;
    let owner_through = r#"{"_exists":{"_collection":"teams","_on":{"id":{"_field":"team"},"owner":{"_field":"owner"}},
        "_through":{"_collection":"grants","_on":{"team":{"_other":"id"},"member":{"_user":"id"}}}}}"#;
    let grant_score = r#"{"_exists":{"_collection":"scores",
        "_on":{"owner":{"_field":"owner"},"score":{"_field":"score"},"member":{"_user":"id"}}}}"#;
    let t = text(false);
    let row = |rule: &str| {
        format!(
            r#"{{ "fields": {{ "owner": {t}, "team": {t}, "title": {t} }}, "indexes": [{{ "fields": ["title"], "unique": false }}],
            "rules": {{ "read": {rule} }} }}"#
        )
    };
    format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "cards": {}, "notes": {}, "routes": {}, "labels": {}, "docs": {}, "pages": {}, "memos": {}, "trips": {},
            "reals": {{ "fields": {{ "owner": {t}, "team": {t}, "title": {t}, "score": {{ "type": "real", "required": false }} }},
                "indexes": [{{ "fields": ["title"], "unique": false }}], "rules": {{ "read": {grant_score} }} }},
            "scores": {{ "fields": {{ "owner": {t}, "score": {{ "type": "real", "required": false }}, "member": {t} }},
                "indexes": [], "rules": {{}} }},
            "grants": {{ "fields": {{ "owner": {t}, "team": {t}, "member": {t} }}, "indexes": [], "rules": {{}} }},
            "wide": {{ "fields": {{ "owner": {t}, "member": {t} }}, "indexes": [], "rules": {{}} }},
            "teams": {{ "fields": {{ "owner": {t} }}, "indexes": [], "rules": {{}} }},
            "blocks": {{ "fields": {{ "owner": {t}, "team": {t} }}, "indexes": [], "rules": {{}} }},
            "extras": {{ "fields": {{ "x": {{ "type": "int", "required": false }} }}, "indexes": [],
                "rules": {{ "read": {{"_user":{{"role":{{"_eq":"member"}}}}}} }} }}
        }}
    }}"#,
        row(grant_owner),
        row(wide_owner),
        row(team_through),
        row(r#"{"owner":{"_eq":"o1"}}"#),
        row(grant_both),
        row(&admin_or_grant),
        row(not_blocked),
        row(owner_through),
    )
}

/// A database of `hidden_schema`: in each rule collection one row that user 1 reads ("alpha", owner `o1`, team `t`), one
/// row of `extras`, and, when `hidden` is set, one row that user 1 cannot read ("secret", owner `o2`; for `routes` team
/// `u`). User 1 has the grant `(o1, t)`, 65 grants of `wide` (`o1` and 64 others), and team `t` (owner `o1`); `blocks`
/// holds `(o2, t)`.
fn hidden_rows_db(dir: &Path, hidden: bool) -> Database {
    let schema = Schema::from_compiled(&PackageName::parse("books").unwrap(), &hidden_schema()).unwrap();
    let db = Database::open(&dir.join("data"), schema.clone(), Options::default()).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let cell = |value: &str| Value::Text(value.into());
    let row = |collection: &'static str, id: String, owner: &str, team: &str, title: &str| {
        let mut cells = vec![("id", Value::Text(id)), ("owner", cell(owner)), ("team", cell(team)), ("title", cell(title))];
        if collection == "reals" {
            cells.push(("score", Value::Real(1.5)));
        }
        Insert { collection, cells }
    };
    let mut rows = vec![
        Insert {
            collection: "grants",
            cells: vec![
                ("id", Value::Text(test_id("g0"))),
                ("owner", cell("o1")),
                ("team", cell("t")),
                ("member", Value::Text(user_id(1))),
            ],
        },
        Insert { collection: "teams", cells: vec![("id", cell("t")), ("owner", cell("o1"))] },
        Insert { collection: "blocks", cells: vec![("id", Value::Text(test_id("b0"))), ("owner", cell("o2")), ("team", cell("t"))] },
        Insert { collection: "extras", cells: vec![("id", Value::Text(test_id("x0"))), ("x", Value::Int(1))] },
        Insert {
            collection: "scores",
            cells: vec![
                ("id", Value::Text(test_id("r0"))),
                ("owner", cell("o1")),
                ("score", Value::Real(1.5)),
                ("member", Value::Text(user_id(1))),
            ],
        },
    ];
    for n in 0..=MAX_LISTED {
        let owner = if n == 0 { "o1".to_string() } else { format!("w{n}") };
        rows.push(Insert {
            collection: "wide",
            cells: vec![("id", Value::Text(test_id(&format!("w{n}")))), ("owner", Value::Text(owner)), ("member", Value::Text(user_id(1)))],
        });
    }
    for (i, collection) in HIDDEN.into_iter().enumerate() {
        rows.push(row(collection, test_id(&format!("a{i}")), "o1", "t", "alpha"));
        if hidden {
            let team = if collection == "routes" { "u" } else { "t" };
            rows.push(row(collection, test_id(&format!("s{i}")), "o2", team, "secret"));
        }
    }
    insert_all(&db, rows);
    db
}

/// The most grant values of the parameter list of the column form (`MAX_LISTED_VALUES` of the crate).
const MAX_LISTED: usize = 64;

/// The rows of a read as `user` of `pieces`, as JSON texts, or the error.
fn hidden_read(db: &Database, user: &User, pieces: &[Piece]) -> Answer {
    let books = PackageName::parse("books").unwrap();
    let scope = SqlScope { package: books.clone(), access: Arc::new(PackageAccess::single(books)) };
    db.read_once_for_tests(user, &scope, pieces, &[])
        .map(|rows| rows.iter().map(|row| serde_json::to_string(row).unwrap()).collect())
        .map_err(|error| format!("{error:?}"))
}

/// A term that raises an error (`integer overflow`) only on the title of a hidden row.
const RAISE: &str = "iif(t.title GLOB 'se*', abs(-9223372036854775808), 1)";

/// The reads of the hidden-row test over `collection`: an outer `WHERE`, a `JOIN … ON`, an outer `WHERE` with an
/// `ORDER BY` on the indexed column, and each of them with a term on the indexed column (which SQLite codes first, from
/// the index, before a rule term that the index does not cover).
fn hidden_reads(collection: &str) -> Vec<Vec<Piece>> {
    let text = |part: String| Piece::Text(part);
    let table = || Piece::Table(name(collection));
    let mut reads = Vec::new();
    for indexed in ["", "t.title > '' AND "] {
        reads.push(vec![text("SELECT count(*) AS n FROM ".into()), table(), text(format!(" AS t WHERE {indexed}{RAISE}"))]);
        reads.push(vec![
            text("SELECT count(*) AS n FROM ".into()),
            table(),
            text(" AS t JOIN ".into()),
            Piece::Table(name("extras")),
            text(format!(" AS o ON {indexed}{RAISE}")),
        ]);
        reads.push(vec![text("SELECT t.title FROM ".into()), table(), text(format!(" AS t WHERE {indexed}{RAISE} ORDER BY t.title"))]);
    }
    reads.push(vec![text("SELECT t.title FROM ".into()), table(), text(format!(" AS t WHERE {RAISE} AND t.title = 'alpha'"))]);
    reads
}

/// The rows of a read as JSON texts, or its error.
type Answer = Result<BTreeSet<String>, String>;

/// For each read of `hidden_reads(collection)` as user 1: the answer with the hidden rows, and the answer of the same
/// read with no hidden row.
fn hidden_answers(collection: &str) -> Vec<(Vec<Piece>, Answer, Answer)> {
    let shown = ferrobase_testlog::private_tempdir();
    let shown_db = hidden_rows_db(shown.path(), false);
    let hidden = ferrobase_testlog::private_tempdir();
    let hidden_db = hidden_rows_db(hidden.path(), true);
    let user = member(1, "member");
    hidden_reads(collection)
        .into_iter()
        .map(|pieces| {
            let expected = hidden_read(&shown_db, &user, &pieces);
            assert!(expected.is_ok(), "{pieces:?} with no hidden row: {expected:?}");
            let found = hidden_read(&hidden_db, &user, &pieces);
            (pieces, found, expected)
        })
        .collect()
}

/// A hidden row never reaches an outer expression when the rule keeps a correlated `exists` (the fragment has the
/// barrier): a term that raises an error only on the value of a hidden row gives the answer of the same read with no
/// hidden row, also when the outer query reads the fragment's table through an index on a column that the rule does not
/// read, and for an `exists` in `_or`, under `_not` and through a join step.
#[test]
fn a_hidden_row_never_reaches_an_outer_expression() {
    for collection in CORRELATED {
        for (pieces, found, expected) in hidden_answers(collection) {
            assert_eq!(found, expected, "{collection}: {pieces:?}");
        }
    }
    let dir = ferrobase_testlog::private_tempdir();
    let db = hidden_rows_db(dir.path(), true);
    for collection in CORRELATED {
        let (sql, _) = db.fragment_for_tests(&member(1, "member"), &name(collection)).unwrap();
        assert!(sql.contains("(EXISTS (") && sql.ends_with(" LIMIT -1)"), "{sql}");
    }
    for collection in TUPLES {
        let (sql, _) = db.fragment_for_tests(&member(1, "member"), &name(collection)).unwrap();
        assert!(!sql.contains("(EXISTS ("), "{sql}");
    }
}

/// The schema of the tuple test: `cells` has the text fields `h` and `k` with `COLLATE NOCASE`, and its read rule is an
/// `_exists` of `grants` on both fields and the user, or its `_not`.
fn tuple_schema(negated: bool) -> Schema {
    let exists = r#"{"_exists":{"_collection":"grants","_on":{"h":{"_field":"h"},"k":{"_field":"k"},"user":{"_user":"id"}}}}"#;
    let rule = if negated { format!(r#"{{"_not":{exists}}}"#) } else { exists.to_string() };
    let t = text(false);
    let json = format!(
        r#"{{ "formatVersion": 6, "collections": {{
            "cells": {{ "fields": {{ "h": {t}, "k": {t} }}, "indexes": [], "rules": {{ "read": {rule} }} }},
            "grants": {{ "fields": {{ "h": {t}, "k": {t}, "user": {t} }}, "indexes": [], "rules": {{}} }}
        }} }}"#
    );
    Schema::from_compiled(&PackageName::parse("books").unwrap(), &json).unwrap()
}

const CELLS: [Option<&str>; 6] = [None, Some("o1"), Some("t"), Some("ABC"), Some("abc"), Some("Abc")];

/// The tuples of user 1 that hold a null or a text that differs only in case from another cell.
const GRANTS: [(Option<&str>, Option<&str>); 5] =
    [(Some("o1"), Some("t")), (Some("o1"), None), (None, Some("t")), (None, None), (Some("Abc"), Some("t"))];

/// A database of `tuple_schema` with a row of `cells` for each pair of `CELLS`, and the grants `tuples` of user 1.
fn tuple_db(dir: &Path, negated: bool, tuples: &[(Option<String>, Option<String>)]) -> Database {
    let schema = tuple_schema(negated);
    let db = Database::open(&dir.join("data"), schema.clone(), Options::default()).unwrap();
    let mut ddl = support::ddl(&schema);
    for column in ["\"h\" TEXT", "\"k\" TEXT"] {
        assert!(ddl.contains(column), "{ddl}");
        ddl = ddl.replace(column, &format!("{column} COLLATE NOCASE"));
    }
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let mut rows = Vec::new();
    for (i, h) in CELLS.iter().enumerate() {
        for (j, k) in CELLS.iter().enumerate() {
            rows.push(Insert {
                collection: "cells",
                cells: vec![
                    ("id", Value::Text(test_id(&format!("r{i}x{j}")))),
                    ("h", opt_text(h.map(str::to_string))),
                    ("k", opt_text(k.map(str::to_string))),
                ],
            });
        }
    }
    for (n, (h, k)) in tuples.iter().enumerate() {
        rows.push(Insert {
            collection: "grants",
            cells: vec![
                ("id", Value::Text(test_id(&format!("g{n}")))),
                ("h", opt_text(h.clone())),
                ("k", opt_text(k.clone())),
                ("user", Value::Text(user_id(1))),
            ],
        });
    }
    insert_all(&db, rows);
    db
}

/// The tuple form of an `_exists` with two row fields gives the rows of the rule path: for one tuple, a list of
/// parameters and `json_each`, with nulls in the tuples and the rows, under `_not`, and on a `NOCASE` column.
#[test]
fn a_two_field_grant_gives_the_rows_of_the_rule_path() {
    let user = member(1, "member");
    let owned = |(h, k): (Option<&str>, Option<&str>)| (h.map(str::to_string), k.map(str::to_string));
    let mut cases: Vec<Vec<(Option<String>, Option<String>)>> = GRANTS.iter().map(|tuple| vec![owned(*tuple)]).collect();
    for count in [MAX_LISTED, MAX_LISTED + 1] {
        let mut tuples: Vec<_> = GRANTS.iter().map(|tuple| owned(*tuple)).collect();
        tuples.extend((GRANTS.len()..count).map(|n| (Some(format!("w{n}")), Some(format!("w{n}")))));
        cases.push(tuples);
    }
    for tuples in cases {
        for negated in [false, true] {
            let dir = ferrobase_testlog::private_tempdir();
            let db = tuple_db(dir.path(), negated, &tuples);
            let (sql, _) = db.fragment_for_tests(&user, &name("cells")).unwrap();
            assert!(!sql.contains("EXISTS") && !sql.contains("LIMIT"), "{sql}");
            assert_eq!(sql.contains("json_each"), tuples.len() > MAX_LISTED, "{sql}");
            assert_same_rows(&db, &user, &name("cells"));
        }
    }
    // Only `(Abc, t)`: neither `ABC` nor `abc` is read.
    let dir = ferrobase_testlog::private_tempdir();
    let db = tuple_db(dir.path(), false, &[owned((Some("Abc"), Some("t")))]);
    let found = fragment_rows(&db, &user, &name("cells"));
    assert!(found.len() == 1 && found.iter().all(|row| row.contains(r#""h":"Abc","#)), "{found:?}");
}

/// The documented limit: a fragment of the column form (a parameter list or `json_each`, also through a join step) or
/// of a pure rule has no barrier, so that an outer term on an index keeps the index (`read_plans`). When the outer
/// query reads the table through an index on a column that the rule does not read, SQLite codes the terms that the
/// index covers first, so an outer expression can run on a hidden row. Its error then tells that the row exists. It never
/// gives a value of a hidden row as a row: each answer is the answer with no hidden row, or that error.
#[test]
fn an_outer_error_can_tell_a_hidden_row_of_a_fragment_with_no_barrier() {
    for collection in HIDDEN.into_iter().filter(|collection| !CORRELATED.contains(collection)) {
        let mut errors = 0;
        for (pieces, found, expected) in hidden_answers(collection) {
            if found != expected {
                assert!(matches!(&found, Err(error) if error.contains("integer overflow")), "{collection}: {pieces:?}: {found:?}");
                errors += 1;
            }
        }
        assert!(errors > 0, "{collection}: no outer term reaches a hidden row; the limit in the docs is gone");
    }
    let dir = ferrobase_testlog::private_tempdir();
    let db = hidden_rows_db(dir.path(), true);
    let fragment = |collection: &str| db.fragment_for_tests(&member(1, "member"), &name(collection)).unwrap().0;
    assert!(fragment("cards").contains(" COLLATE BINARY IN (?"), "{}", fragment("cards"));
    assert!(fragment("notes").contains("json_each(?"), "{}", fragment("notes"));
    assert!(fragment("routes").contains(" COLLATE BINARY IN (?"), "{}", fragment("routes"));
    for collection in ["cards", "notes", "routes", "labels"] {
        assert!(!fragment(collection).contains("LIMIT"), "{}", fragment(collection));
    }
}

/// A fragment whose folded rule is true has no barrier: an admin reads `pages` (`_or` of the admin rule and an
/// `exists`) as the plain table, and a member reads `extras` (a rule of the user only) as the plain table.
#[test]
fn a_fragment_with_a_true_rule_has_no_barrier() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = hidden_rows_db(dir.path(), true);
    let (pages, _) = db.fragment_for_tests(&member(1, "admin"), &name("pages")).unwrap();
    assert!(pages.ends_with(" WHERE (1))") && !pages.contains("EXISTS"), "{pages}");
    let (reals, _) = db.fragment_for_tests(&member(1, "member"), &name("reals")).unwrap();
    assert!(reals.ends_with(" LIMIT -1)"), "{reals}");
    let (extras, _) = db.fragment_for_tests(&member(1, "member"), &name("extras")).unwrap();
    assert!(extras.ends_with(" WHERE (1))"), "{extras}");
    let read = [Piece::Text("SELECT count(*) AS n FROM ".into()), Piece::Table(name("pages")), Piece::Text(" AS t".into())];
    assert_eq!(hidden_read(&db, &member(1, "admin"), &read), Ok(BTreeSet::from([r#"{"n":2}"#.to_string()])));
}
