//! `Collection::visible_fields`, `project`, `statically_hidden` and `hides_fields`: what a user may read of a row.
use std::collections::BTreeSet;

use ferrobase_data::{Collection, CollectionName, PackageName, Row, Schema, User, Value, test_id};
use proptest::prelude::*;

const ADMIN: &str = r#"{"_user":{"role":{"_eq":"admin"}}}"#;
const OWNER: &str = r#"{"owner":{"_eq":{"_user":"id"}}}"#;

/// The user whose id is `test_id(name)`.
fn user(name: &str, role: &str) -> User {
    ferrobase_data::test_user(test_id(name), role)
}

/// The collection `notes/people`: `name` (no rule), `owner`, `salary`, `bonus` and `note`, each with the given read rule (or none).
fn people(salary: &str, bonus: &str, note: &str) -> Collection {
    compile(salary, bonus, note).unwrap()
}

/// `people`, or the validator's error.
fn compile(salary: &str, bonus: &str, note: &str) -> Result<Collection, ferrobase_data::SchemaError> {
    let field = |kind: &str, read: &str| {
        let read = if read.is_empty() { String::new() } else { format!(r#","read":{read}"#) };
        format!(r#"{{"type":"{kind}","required":false{read}}}"#)
    };
    let fields = format!(
        r#""name":{{"type":"text","required":true}},"owner":{{"type":"text","required":false}},"salary":{},"bonus":{},"note":{}"#,
        field("int", salary),
        field("int", bonus),
        field("text", note)
    );
    let json = format!(
        r#"{{"formatVersion":7,"collections":{{"people":{{"fields":{{{fields}}},"indexes":[],"rules":{{"read":null,"create":null,"update":null,"delete":null}}}}}}}}"#
    );
    let schema = Schema::from_compiled(&PackageName::parse("notes").unwrap(), &json)?;
    Ok(schema.collections[&CollectionName::parse("notes/people").unwrap()].clone())
}

/// The row `r1`, whose owner is the user `test_id(owner)`.
fn row(owner: &str, salary: i64, bonus: i64) -> Row {
    Row::from([
        ("id".to_string(), Value::Text(test_id("r1"))),
        ("name".to_string(), Value::Text("Ann".into())),
        ("owner".to_string(), Value::Text(test_id(owner))),
        ("salary".to_string(), Value::Int(salary)),
        ("bonus".to_string(), Value::Int(bonus)),
        ("note".to_string(), Value::Text("hi".into())),
        ("_version".to_string(), Value::Int(3)),
    ])
}

fn keys(row: &Row) -> BTreeSet<&str> {
    row.keys().map(String::as_str).collect()
}

fn set<'a>(names: &[&'a str]) -> BTreeSet<&'a str> {
    names.iter().copied().collect()
}

#[test]
fn a_rule_on_the_role_hides_the_field_from_a_member_and_shows_it_to_an_admin() {
    let people = people(ADMIN, "", "");
    let full = row("u1", 10, 1);
    let member = people.project(&full, &user("u2", "member"));
    assert_eq!(keys(&member), set(&["id", "name", "owner", "bonus", "note", "_version"]));
    assert_eq!(people.project(&full, &user("u2", "admin")), full);
    assert_eq!(people.visible_fields(&full, &user("u2", "member")), set(&["id", "name", "owner", "bonus", "note"]));
}

#[test]
fn a_rule_on_the_user_id_against_another_field_of_the_row() {
    let people = people(OWNER, "", "");
    let full = row("u1", 10, 1);
    assert!(people.project(&full, &user("u1", "member")).contains_key("salary"));
    assert!(!people.project(&full, &user("u2", "member")).contains_key("salary"));
}

/// A rule that reads a field with a read rule (itself, or a field before or after it) would show or hide
/// its field by a hidden value: the validator refuses it, so `project` never meets one.
#[test]
fn a_rule_that_reads_a_field_with_a_read_rule_is_refused() {
    let refused = |salary: &str, bonus: &str, note: &str| compile(salary, bonus, note).unwrap_err().to_string();
    assert!(refused(r#"{"salary":{"_neq":0}}"#, "", "").contains("names the field \"salary\""));
    // bonus (earlier) reads salary (later); note (later) reads bonus (earlier)
    assert!(refused(ADMIN, r#"{"salary":{"_eq":10}}"#, "").contains("rule \"bonus.read\""));
    assert!(refused(ADMIN, ADMIN, r#"{"bonus":{"_eq":1}}"#).contains("rule \"note.read\""));
}

#[test]
fn a_rule_with_not_and_with_in() {
    let not_admin = r#"{"_not":{"_user":{"role":{"_eq":"admin"}}}}"#;
    let role_in = r#"{"note":{"_in":["hi","yo"]}}"#;
    let people = people(not_admin, role_in, "");
    let full = row("u1", 10, 1);
    let admin = people.project(&full, &user("u1", "admin"));
    assert_eq!(keys(&admin), set(&["id", "name", "owner", "bonus", "note", "_version"]));
    let mut other = full.clone();
    other.insert("note".into(), Value::Text("no".into()));
    let member = people.project(&other, &user("u1", "member"));
    assert_eq!(keys(&member), set(&["id", "name", "owner", "salary", "note", "_version"]));
}

#[test]
fn one_field_passes_and_one_fails() {
    let people = people(ADMIN, OWNER, r#"{"name":{"_eq":"Ann"}}"#);
    let full = row("u1", 10, 1);
    let me = user("u1", "member");
    // salary hidden (not admin), bonus shown (owner), note shown (its rule reads name)
    assert_eq!(keys(&people.project(&full, &me)), set(&["id", "name", "owner", "bonus", "note", "_version"]));
    assert_eq!(people.visible_fields(&full, &me), set(&["id", "name", "owner", "bonus", "note"]));
    let stranger = user("u2", "member");
    assert_eq!(keys(&people.project(&full, &stranger)), set(&["id", "name", "owner", "note", "_version"]));
}

#[test]
fn id_and_version_always_stay_and_a_field_without_a_rule_stays() {
    let people = people(
        "{\"_user\":{\"role\":{\"_eq\":\"nobody\"}}}",
        "{\"_user\":{\"role\":{\"_eq\":\"nobody\"}}}",
        "{\"_user\":{\"role\":{\"_eq\":\"nobody\"}}}",
    );
    let projected = people.project(&row("u1", 1, 1), &user("u1", "member"));
    assert_eq!(keys(&projected), set(&["id", "name", "owner", "_version"]));
    assert_eq!(projected["_version"], Value::Int(3));
    assert_eq!(people.visible_fields(&row("u1", 1, 1), &user("u1", "member")), set(&["id", "name", "owner"]));
}

#[test]
fn project_of_a_partial_row_does_not_panic_and_a_missing_field_is_null() {
    let people = people(r#"{"bonus":{"_is_null":true}}"#, "", "");
    let partial = Row::from([("id".to_string(), Value::Text(test_id("r1"))), ("salary".to_string(), Value::Int(9))]);
    // `bonus` is missing, so it reads as null and the rule passes: salary stays
    assert_eq!(people.project(&partial, &user("u1", "member")), partial);
    let empty = Row::new();
    assert!(people.project(&empty, &user("u1", "member")).is_empty());
    // a rule that needs the missing value fails: the field is dropped
    let people = self::people(r#"{"bonus":{"_is_null":false}}"#, "", "");
    assert!(!people.project(&partial, &user("u1", "member")).contains_key("salary"));
}

#[test]
fn project_keeps_only_the_visible_fields_of_the_schema_id_and_version() {
    let people = people(ADMIN, "", "");
    let mut full = row("u1", 10, 1);
    full.insert("secret".into(), Value::Text("not a field".into()));
    let projected = people.project(&full, &user("u1", "admin"));
    assert_eq!(
        keys(&projected),
        set(&["id", "name", "owner", "salary", "bonus", "note", "_version"]),
        "a key that is not a field is dropped"
    );
    assert_eq!(keys(&people.project(&full, &user("u1", "member"))), set(&["id", "name", "owner", "bonus", "note", "_version"]));
}

#[test]
fn hides_fields_is_true_when_a_field_has_a_read_rule_or_is_derived() {
    assert!(!people("", "", "").hides_fields());
    assert!(people("", "", ADMIN).hides_fields());
    let derived = r#"{"formatVersion":7,"collections":{"people":{"fields":{"name":{"type":"text","required":false},"digest":{"type":"text","required":false,"derived":true}},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
    let schema = Schema::from_compiled(&PackageName::parse("notes").unwrap(), derived).unwrap();
    let people = &schema.collections[&CollectionName::parse("notes/people").unwrap()];
    assert!(people.hides_fields());
    let full = Row::from([("id".to_string(), Value::Text(test_id("r1"))), ("digest".to_string(), Value::Text("d".into()))]);
    assert_eq!(keys(&people.project(&full, &user("u1", "admin"))), set(&["id"]), "no user reads a derived field");
}

#[test]
fn statically_hidden_is_true_only_for_a_false_rule_that_names_no_row_field() {
    let note = format!(r#"{{"_and":[{{"name":{{"_in":["x"]}}}},{{"_not":{{"_user":{{"id":{{"_eq":"{}"}}}}}}}}]}}"#, test_id("u1"));
    let people = people(ADMIN, OWNER, &note);
    let member = user("u1", "member");
    let admin = user("u1", "admin");
    assert!(!people.statically_hidden("name", &member), "no rule");
    assert!(people.statically_hidden("salary", &member), "role rule, member");
    assert!(!people.statically_hidden("salary", &admin), "role rule, admin");
    assert!(!people.statically_hidden("bonus", &member), "rule names a row field");
    assert!(!people.statically_hidden("note", &member), "rule names a row field inside in");
    assert!(!people.statically_hidden("nope", &member), "unknown field");
    assert!(!people.statically_hidden("id", &member), "id");
}

#[test]
fn statically_hidden_with_a_rule_on_the_user_only_inside_not_and_or() {
    let salary =
        format!(r#"{{"_or":[{{"_not":{{"_user":{{"id":{{"_eq":"{}"}}}}}}}},{{"_user":{{"role":{{"_eq":"admin"}}}}}}]}}"#, test_id("u1"));
    let people = people(&salary, "", "");
    assert!(people.statically_hidden("salary", &user("u1", "member")));
    assert!(!people.statically_hidden("salary", &user("u2", "member")));
    assert!(!people.statically_hidden("salary", &user("u1", "admin")));
}

/// The rules of the property: the ids in them are `test_id("u1")` and `test_id("r1")`.
fn rule_texts() -> [String; 6] {
    let (u1, r1) = (test_id("u1"), test_id("r1"));
    [
        ADMIN.to_string(),
        OWNER.to_string(),
        r#"{"name":{"_neq":"Ann"}}"#.to_string(),
        format!(r#"{{"_and":[{{"owner":{{"_nin":["{u1}"]}}}},{{"owner":{{"_is_null":false}}}}]}}"#),
        format!(r#"{{"id":{{"_eq":"{r1}"}}}}"#),
        format!(r#"{{"_or":[{{"owner":{{"_eq":{{"_field":"name"}}}}}},{{"_user":{{"id":{{"_eq":"{u1}"}}}}}}]}}"#),
    ]
}

proptest! {
    #[test]
    fn project_removes_exactly_the_fields_whose_rule_is_false(
        rules in proptest::array::uniform3(0usize..7),
        owner in prop::sample::select(vec!["u1", "u2"]),
        salary in prop::option::of(0i64..3),
        bonus in prop::option::of(0i64..3),
        note in prop::option::of(prop::sample::select(vec!["hi", "yo"])),
        id in prop::sample::select(vec!["u1", "u2"]),
        role in prop::sample::select(vec!["member", "admin"]),
    ) {
        let all = rule_texts();
        let pick = |i: usize| if i == 6 { "" } else { all[i].as_str() };
        let people = people(pick(rules[0]), pick(rules[1]), pick(rules[2]));
        let mut full = row(owner, 0, 0);
        for (name, value) in [("salary", salary.map(Value::Int)), ("bonus", bonus.map(Value::Int)), ("note", note.map(|n| Value::Text(n.into())))] {
            full.insert(name.into(), value.unwrap_or(Value::Null));
        }
        let me = user(id, role);
        let projected = people.project(&full, &me);
        for (name, field) in &people.fields {
            let expected = name == "id" || field.read.as_ref().is_none_or(|rule| rule.eval(&full, &me));
            prop_assert_eq!(projected.contains_key(name), expected, "field {}", name);
            if expected {
                prop_assert_eq!(&projected[name], &full[name]);
            }
        }
        prop_assert_eq!(&projected["_version"], &full["_version"]);
        prop_assert_eq!(people.visible_fields(&full, &me).len(), people.fields.keys().filter(|n| projected.contains_key(*n)).count());
    }
}
