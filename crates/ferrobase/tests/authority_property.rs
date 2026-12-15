//! One rule path (spec section 10.2; Task 15): for random rules, rows, users and operations, `db.as(user)` in server
//! code gives exactly what a client of that user gets through sync, and `can` agrees with both.
//!
//! For each case: a schema of the package `notes` whose `items` have rules drawn from owner = user, a role test, a
//! comparison of two fields, a comparison with a literal, `_is_null`, one `_exists` on `members`, `_not`, `_and`/`_or`
//! of these, and a missing rule; 0 to 6 rows and 0 to 4 members, seeded with full authority; one op. For each of the
//! three users, the job `check` of the fixture (`tests/fixtures/authority/packages/notes/server/index.ts`) gives what `db.as(user)`
//! finds with the case's filter, whether its write passes (inside `db.transaction`, rolled back; or, for a create in
//! some cases, as a plain write that the test then removes), `can` of the op and `can(read)` of the op's row. Then a
//! client of the user subscribes with the same filter and with none, and sends the same op: the rows, and the code of
//! the write, must be equal; `can` must be true exactly when the write passed (for a refusal by a rule); `can(read)`
//! must be true exactly when the row is in the client's snapshot with no filter.
//!
//! Mutations that make it fail (each applied one time by hand, seen to fail, and reverted; the results are in the
//! commit message): (a) `authorize_update` skips the check on the merged row; (b) `find_on` passes `Authority::Full`
//! for a user; (c) `check_on` returns `true` for a missing rule; (d) `project_row` hides no field for
//! `Authority::User`; (e) the `write` of `ferrobase-js/src/primitives.rs` (the brief's `serve_outside`) does not call
//! the guards for a write of `db.as(user)` outside a transaction.
//!
//! The two sides share the rule path of the server, so a defect of that path is on both sides alike: (a) passes a
//! comparison of the two sides. The test therefore also compares each side with a model (`expected`): the rules of the
//! small language of the generator, evaluated in the test with no code of the server.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep; the test waits on a
//! frame or on the result of `Pool::run_for_tests`. The tally at the end proves that the generator made allowed and
//! denied writes of each operation, and guard refusals outside a transaction.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod proof_support;

use std::collections::BTreeMap;
use std::sync::Arc;

use ferrobase_js::Pool;
use ferrobase_sync::test_support::{Client, TestServer, test_id};
use proof_support::{RUNTIME, RowRules, USERS, run, schema_json, serve, user_json};
use proptest::prelude::*;
use proptest::test_runner::{Config, FileFailurePersistence, TestCaseError, TestRunner};
use serde_json::{Value, json};

/// The fields of an item that an op can set.
const FIELDS: [&str; 6] = ["title", "n", "done", "owner", "secret", "note"];

/// One case.
#[derive(Debug, Clone)]
struct Case {
    rules: RowRules,
    rows: Vec<Value>,
    members: Vec<Value>,
    op: Op,
    filter: Option<Value>,
}

/// The op of a case.
#[derive(Debug, Clone)]
struct Op {
    operation: &'static str,
    id: String,
    /// The record of a create.
    record: Value,
    /// The fields of an update.
    set: Value,
    /// A create that runs as a plain write of `db.as(user)`, not in a transaction (mutation (e)).
    outside: bool,
}

/// What one side saw for one op of one user.
#[derive(Debug, PartialEq)]
struct Seen {
    rows: BTreeMap<String, Value>,
    write: String,
}

/// The counts over all cases: for each operation the writes that passed and those that a rule denied, and the creates
/// outside a transaction that the guard rejected.
#[derive(Debug, Default)]
struct Tally {
    passed: BTreeMap<&'static str, usize>,
    denied: BTreeMap<&'static str, usize>,
    guarded_outside: usize,
    other_codes: BTreeMap<String, usize>,
}

fn user_id() -> impl Strategy<Value = Option<String>> {
    prop_oneof![Just(None), proptest::sample::select(vec!["alice", "bob", "carol"]).prop_map(|name| Some(test_id(name)))]
}

/// A value for each field of an item, `null` among them.
fn field_value(field: &'static str) -> BoxedStrategy<Value> {
    match field {
        "title" | "note" => proptest::sample::select(vec![Value::Null, json!("a"), json!("b")]).boxed(),
        "n" => proptest::sample::select(vec![Value::Null, json!(-1), json!(0), json!(3)]).boxed(),
        "done" => proptest::sample::select(vec![Value::Null, json!(true), json!(false)]).boxed(),
        "secret" => proptest::sample::select(vec![Value::Null, json!("s")]).boxed(),
        _ => user_id().prop_map(|id| id.map_or(Value::Null, Value::String)).boxed(),
    }
}

/// The fields of an item, as a JSON object (no id).
fn fields() -> impl Strategy<Value = serde_json::Map<String, Value>> {
    FIELDS.map(field_value).prop_map(|values| FIELDS.iter().map(|field| (*field).to_string()).zip(values).collect())
}

/// One leaf of a row rule.
fn rule_atom() -> BoxedStrategy<Value> {
    prop_oneof![
        Just(json!({ "owner": { "_eq": { "_user": "id" } } })),
        Just(json!({ "_user": { "role": { "_eq": "admin" } } })),
        Just(json!({ "title": { "_eq": { "_field": "note" } } })),
        Just(json!({ "n": { "_gt": 0 } })),
        Just(json!({ "done": { "_eq": true } })),
        Just(json!({ "owner": { "_is_null": true } })),
        Just(json!({ "n": { "_is_null": false } })),
        Just(json!({ "_exists": { "_collection": "members", "_on": { "item": { "_field": "id" }, "user": { "_user": "id" } } } })),
        Just(json!({})),
    ]
    .boxed()
}

/// A row rule: atoms under `_not`, `_and` and `_or`; `None` (a missing rule) in some cases.
fn rule() -> impl Strategy<Value = Option<Value>> {
    let tree = rule_atom().prop_recursive(2, 8, 3, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 1..3).prop_map(|items| json!({ "_and": items })),
            proptest::collection::vec(inner.clone(), 1..3).prop_map(|items| json!({ "_or": items })),
            inner.prop_map(|item| json!({ "_not": item })),
        ]
    });
    prop_oneof![1 => Just(None), 6 => tree.prop_map(Some)]
}

/// A filter of a find and of a `sub`, with no user value; `None` is no filter.
fn filter() -> impl Strategy<Value = Option<Value>> {
    let atom = prop_oneof![
        Just(json!({ "title": { "_eq": "a" } })),
        Just(json!({ "n": { "_gt": 0 } })),
        Just(json!({ "n": { "_lte": 0 } })),
        Just(json!({ "done": { "_eq": true } })),
        Just(json!({ "owner": { "_is_null": true } })),
        Just(json!({ "secret": { "_is_null": false } })),
        Just(json!({ "note": { "_in": ["a", "b"] } })),
    ];
    let tree = atom.prop_recursive(2, 6, 2, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 1..3).prop_map(|items| json!({ "_and": items })),
            proptest::collection::vec(inner.clone(), 1..3).prop_map(|items| json!({ "_or": items })),
            inner.prop_map(|item| json!({ "_not": item })),
        ]
    });
    prop_oneof![1 => Just(None), 3 => tree.prop_map(Some)]
}

fn case_strategy() -> impl Strategy<Value = Case> {
    let rules = (rule(), rule(), rule(), rule()).prop_map(|(read, create, update, delete)| RowRules { read, create, update, delete });
    let rows = proptest::collection::vec(fields(), 0..=6).prop_map(|rows| {
        rows.into_iter()
            .enumerate()
            .map(|(index, mut row)| {
                row.insert("id".to_string(), json!(test_id(&format!("i{index}"))));
                Value::Object(row)
            })
            .collect::<Vec<Value>>()
    });
    let members = proptest::collection::vec((proptest::sample::select(vec!["alice", "bob", "carol"]), 0..7usize), 0..=4);
    let op = (0..3u8, 0..7usize, fields(), proptest::sample::subsequence(FIELDS.to_vec(), 1..=3), any::<bool>(), 0..4u8);
    (rules, rows, members, op, filter()).prop_map(|(rules, rows, members, op, filter)| {
        let (kind, target, mut values, set_fields, outside, guarded) = op;
        let members = members
            .into_iter()
            .enumerate()
            .map(|(index, (user, item))| json!({ "id": test_id(&format!("m{index}")), "user": test_id(user), "item": test_id(&format!("i{item}")) }))
            .collect();
        let operation = ["create", "update", "delete"][usize::from(kind)];
        let id = if operation == "create" { test_id("new") } else { test_id(&format!("i{}", target % rows.len().max(1))) };
        if operation == "create" && guarded == 0 {
            values.insert("note".to_string(), json!("guarded"));
        }
        let set: serde_json::Map<String, Value> =
            set_fields.iter().map(|field| ((*field).to_string(), values.get(*field).cloned().unwrap_or(Value::Null))).collect();
        values.insert("id".to_string(), json!(id));
        let op = Op { operation, id, record: Value::Object(values), set: Value::Object(set), outside: operation == "create" && outside };
        Case { rules, rows, members, op, filter }
    })
}

// ---- The model: the rules of a case, evaluated in the test with no code of the server ----
//
// The two sides of the comparison share the rule path of the server (spec 10.2: one code path), so a defect of that
// path would be on both sides alike. The model is the independent answer: it knows only the small language of the
// generator, and gives the rows that each user reads, the code of each write and the answer of `can`.

/// A value of a row: `None` for null or absent.
fn cell<'a>(row: &'a Value, field: &str) -> Option<&'a Value> {
    row.get(field).filter(|value| !value.is_null())
}

/// Equal, with null as unknown.
fn equal(a: Option<&Value>, b: Option<&Value>) -> Option<bool> {
    Some(a? == b?)
}

/// The truth of a rule or a filter for `row` and the user `(id, role)`, in three values. `members` is the table that
/// `_exists` reads.
fn truth(condition: &Value, row: &Value, user: (&str, &str), members: &[Value]) -> Option<bool> {
    let object = condition.as_object().unwrap_or_else(|| panic!("not a condition: {condition}"));
    if object.is_empty() {
        return Some(true);
    }
    let (key, inner) = object.iter().next().unwrap();
    match key.as_str() {
        "_and" => and3(inner, row, user, members),
        _ => leaf(key, inner, row, user, members),
    }
}

/// Kleene `and` of the items: false when one is false, else unknown when one is unknown, else true.
fn and3(items: &Value, row: &Value, user: (&str, &str), members: &[Value]) -> Option<bool> {
    let values: Vec<Option<bool>> = items.as_array().unwrap().iter().map(|item| truth(item, row, user, members)).collect();
    if values.contains(&Some(false)) {
        Some(false)
    } else if values.contains(&None) {
        None
    } else {
        Some(true)
    }
}

/// Kleene `or` of the items.
fn or3(items: &Value, row: &Value, user: (&str, &str), members: &[Value]) -> Option<bool> {
    let values: Vec<Option<bool>> = items.as_array().unwrap().iter().map(|item| truth(item, row, user, members)).collect();
    if values.contains(&Some(true)) {
        Some(true)
    } else if values.contains(&None) {
        None
    } else {
        Some(false)
    }
}

fn leaf(key: &str, inner: &Value, row: &Value, user: (&str, &str), members: &[Value]) -> Option<bool> {
    match key {
        "_or" => or3(inner, row, user, members),
        "_not" => truth(inner, row, user, members).map(|value| !value),
        "_exists" => Some(members.iter().any(|member| member["item"] == row["id"] && member["user"] == json!(user.0))),
        "_user" => Some(user.1 == inner["role"]["_eq"].as_str().unwrap()),
        field => {
            let value = cell(row, field);
            let (op, operand) = inner.as_object().unwrap().iter().next().unwrap();
            match op.as_str() {
                "_is_null" => Some(value.is_none() == operand.as_bool().unwrap()),
                "_in" => value.map(|value| operand.as_array().unwrap().contains(value)),
                "_eq" if operand.get("_user").is_some() => equal(value, Some(&json!(user.0))),
                "_eq" if operand.get("_field").is_some() => equal(value, cell(row, operand["_field"].as_str().unwrap())),
                "_eq" => equal(value, Some(operand)),
                "_gt" => Some(value?.as_i64()? > operand.as_i64().unwrap()),
                "_lte" => Some(value?.as_i64()? <= operand.as_i64().unwrap()),
                other => panic!("the model has no operator {other}"),
            }
        }
    }
}

/// Whether a row rule passes: a missing rule passes for no one; unknown is a refusal.
fn passes(rule: Option<&Value>, row: &Value, user: (&str, &str), members: &[Value]) -> bool {
    rule.is_some_and(|rule| truth(rule, row, user, members) == Some(true))
}

/// What the model says for one user: the rows of the filtered snapshot (no `_` columns), whether the op's row is
/// readable, the code of the write, and `can` of the op.
struct Expected {
    rows: BTreeMap<String, Value>,
    can_read: bool,
    write: &'static str,
    can: bool,
}

fn expected(case: &Case, user: (&str, &str)) -> Expected {
    let rules = &case.rules;
    let members = &case.members;
    let readable = |row: &Value| passes(rules.read.as_ref(), row, user, members);
    let secret_visible = |row: &Value| cell(row, "owner") == Some(&json!(user.0));
    let shown = |row: &Value| {
        let mut shown = row.clone();
        if !secret_visible(row) {
            shown.as_object_mut().unwrap().remove("secret");
        }
        shown
    };
    let rows = case
        .rows
        .iter()
        .filter(|row| readable(row))
        .filter(|row| {
            // The filter reads a hidden field as null.
            let mut masked = row.to_owned().clone();
            if !secret_visible(row) {
                masked["secret"] = Value::Null;
            }
            case.filter.as_ref().is_none_or(|filter| truth(filter, &masked, user, members) == Some(true))
        })
        .map(|row| (row["id"].as_str().unwrap().to_string(), shown(row)))
        .collect();
    let stored = case.rows.iter().find(|row| row["id"] == json!(case.op.id));
    let visible = stored.filter(|row| readable(row));
    let admin = user.1 == "admin";
    let (rule_ok, write) = match case.op.operation {
        "create" => {
            let row = &case.op.record;
            let ok = passes(rules.create.as_ref(), row, user, members) && (cell(row, "secret").is_none() || admin);
            let write = if cell(row, "note") == Some(&json!("guarded")) {
                "rejected"
            } else if ok {
                "ok"
            } else {
                "rule_denied"
            };
            (ok, write)
        }
        "update" => match visible {
            None => (false, "not_found"),
            Some(old) => {
                let mut new = old.clone();
                for (field, value) in case.op.set.as_object().unwrap() {
                    new[field.as_str()] = value.clone();
                }
                let secret_changes = case.op.set.get("secret").is_some_and(|value| !secret_visible(old) || old["secret"] != *value);
                let ok = passes(rules.update.as_ref(), old, user, members)
                    && passes(rules.update.as_ref(), &new, user, members)
                    && (!secret_changes || admin);
                (ok, if ok { "ok" } else { "rule_denied" })
            }
        },
        _ => match visible {
            None => (false, "not_found"),
            Some(old) => {
                let ok = passes(rules.delete.as_ref(), old, user, members);
                (ok, if ok { "ok" } else { "rule_denied" })
            }
        },
    };
    Expected { rows, can_read: visible.is_some(), write, can: rule_ok }
}

/// The rows of a client without the server's `_` columns, for the comparison with the model.
fn without_columns(rows: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    rows.iter()
        .map(|(id, row)| {
            let mut row = row.clone();
            row.as_object_mut().unwrap().retain(|key, _| !key.starts_with('_'));
            (id.clone(), row)
        })
        .collect()
}

/// The rows of `records` (an array of records) by id.
fn by_id(records: &Value) -> BTreeMap<String, Value> {
    records
        .as_array()
        .unwrap_or_else(|| panic!("not an array: {records}"))
        .iter()
        .map(|row| (row["id"].as_str().unwrap_or_default().to_string(), row.clone()))
        .collect()
}

/// The write frame op of `op`.
fn wire_op(op: &Op) -> Value {
    match op.operation {
        "create" => json!({ "op": "insert", "collection": "notes/items", "row": op.record }),
        "update" => json!({ "op": "update", "collection": "notes/items", "id": op.id, "set": op.set }),
        _ => json!({ "op": "delete", "collection": "notes/items", "id": op.id }),
    }
}

/// The rows of the snapshot of a new `sub` with `filter`.
async fn snapshot(client: &mut Client, id: &str, filter: Option<&Value>) -> BTreeMap<String, Value> {
    client.send(json!({ "t": "sub", "id": id, "collection": "notes/items", "where": filter })).await;
    loop {
        let message = client.next().await;
        if message["t"] == "snapshot" && message["sub"] == id {
            return by_id(&message["rows"]);
        }
        assert!(!(message["t"] == "error" && message["id"] == id), "the sub {id} was refused: {message}");
    }
}

/// Puts the state back after a write that passed: the full-authority write that undoes it.
fn undo(server: &TestServer, case: &Case) {
    let undo = match case.op.operation {
        "create" => json!([{ "op": "delete", "collection": "notes/items", "id": case.op.id }]),
        "update" => {
            let row = case.rows.iter().find(|row| row["id"] == json!(case.op.id)).unwrap_or_else(|| panic!("no row {}", case.op.id));
            let set: serde_json::Map<String, Value> = FIELDS.iter().map(|field| ((*field).to_string(), row[*field].clone())).collect();
            json!([{ "op": "update", "collection": "notes/items", "id": case.op.id, "set": set }])
        }
        _ => {
            let row = case.rows.iter().find(|row| row["id"] == json!(case.op.id)).unwrap_or_else(|| panic!("no row {}", case.op.id));
            json!([{ "op": "insert", "collection": "notes/items", "row": row }])
        }
    };
    server.write_full(undo).unwrap_or_else(|error| panic!("the undo failed: {error}"));
}

/// The text of a failure: the schema, the rows, the user, the op and the two results.
fn describe(case: &Case, schema: &str, user: &str, server: &Value, client: &Seen) -> String {
    format!(
        "user {user}\nop {:?}\nfilter {:?}\nschema {schema}\nrows {}\nmembers {}\nserver {server}\nclient {client:?}",
        case.op,
        case.filter,
        Value::Array(case.rows.clone()),
        Value::Array(case.members.clone())
    )
}

async fn one_case(case: &Case) -> Result<Tally, TestCaseError> {
    let schema = schema_json(&case.rules);
    let (server, pool) = serve(&schema).await;
    let mut seed: Vec<Value> = case.rows.iter().map(|row| json!({ "op": "insert", "collection": "notes/items", "row": row })).collect();
    seed.extend(case.members.iter().map(|member| json!({ "op": "insert", "collection": "notes/members", "row": member })));
    if !seed.is_empty() {
        server.write_full(Value::Array(seed)).unwrap_or_else(|error| panic!("the seed failed: {error}"));
    }
    let mut tally = Tally::default();
    for (name, role) in USERS {
        let from_server = server_side(&pool, &server, case, name, role).await;
        let mut client = Client::connect(server.port, &test_id(name)).await;
        let rows = snapshot(&mut client, "s1", case.filter.as_ref()).await;
        let all = snapshot(&mut client, "s2", None).await;
        let answer = client.write("w1", json!([wire_op(&case.op)])).await;
        let write = if answer["ok"] == true { "ok".to_string() } else { answer["error"]["code"].as_str().unwrap_or("none").to_string() };
        drop(client);
        if write == "ok" {
            undo(&server, case);
        }
        let from_client = Seen { rows, write };
        let server_seen = Seen { rows: by_id(&from_server["find"]), write: from_server["write"].as_str().unwrap_or("none").to_string() };
        let text = describe(case, &schema, name, &from_server, &from_client);
        let model = expected(case, (&test_id(name), role));
        prop_assert_eq!(&without_columns(&from_client.rows), &model.rows, "the rows differ from the model\n{}", text);
        prop_assert_eq!(from_client.write.as_str(), model.write, "the write differs from the model\n{}", text);
        prop_assert_eq!(&from_server["can"], &json!(model.can), "can differs from the model\n{}", text);
        prop_assert_eq!(all.contains_key(&case.op.id), model.can_read, "the readable row differs from the model\n{}", text);
        prop_assert_eq!(&server_seen, &from_client, "{}", text);
        prop_assert_eq!(&from_server["get"], all.get(&case.op.id).unwrap_or(&Value::Null), "get differs from the snapshot\n{}", text);
        let passed = from_client.write == "ok";
        if matches!(from_client.write.as_str(), "ok" | "rule_denied" | "not_found") {
            prop_assert_eq!(&from_server["can"], &json!(passed), "can disagrees with the write\n{}", text);
        } else {
            *tally.other_codes.entry(from_client.write.clone()).or_default() += 1;
        }
        prop_assert_eq!(&from_server["canRead"], &json!(all.contains_key(&case.op.id)), "can(read) disagrees with the snapshot\n{}", text);
        match from_client.write.as_str() {
            "ok" => *tally.passed.entry(case.op.operation).or_default() += 1,
            "rule_denied" | "not_found" => *tally.denied.entry(case.op.operation).or_default() += 1,
            "rejected" if case.op.outside => tally.guarded_outside += 1,
            _ => {}
        }
    }
    drop(pool);
    Ok(tally)
}

/// The server side for one user: the job `check`; a plain write that passed is removed again.
async fn server_side(pool: &Arc<Pool>, server: &TestServer, case: &Case, name: &str, role: &str) -> Value {
    let payload = json!({
        "user": user_json(name, role),
        "op": { "operation": case.op.operation, "id": case.op.id, "record": case.op.record, "set": case.op.set },
        "filter": case.filter,
        "outside": case.op.outside,
    });
    let result = run(pool, "check", &payload).await;
    if case.op.outside && result["write"] == "ok" {
        undo(server, case);
    }
    result
}

#[test]
fn db_as_user_gives_exactly_what_a_client_of_that_user_gets() {
    let config = Config {
        cases: 256,
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/authority_property.proptest-regressions"
        )))),
        ..Config::default()
    };
    let mut runner = TestRunner::new(config);
    let total = std::sync::Mutex::new(Tally::default());
    let outcome = runner.run(&case_strategy(), |case| {
        let tally = RUNTIME.block_on(one_case(&case))?;
        let mut total = total.lock().unwrap();
        for (operation, count) in tally.passed {
            *total.passed.entry(operation).or_default() += count;
        }
        for (operation, count) in tally.denied {
            *total.denied.entry(operation).or_default() += count;
        }
        for (code, count) in tally.other_codes {
            *total.other_codes.entry(code).or_default() += count;
        }
        total.guarded_outside += tally.guarded_outside;
        Ok(())
    });
    if let Err(failure) = outcome {
        panic!("{failure}");
    }
    let total = total.into_inner().unwrap();
    println!("tally: {total:?}");
    for operation in ["create", "update", "delete"] {
        let (passed, denied) = (total.passed.get(operation).copied().unwrap_or(0), total.denied.get(operation).copied().unwrap_or(0));
        assert!(passed > 0 && denied > 0, "{operation}: {passed} passed, {denied} denied; {total:?}");
    }
    assert!(total.guarded_outside > 0, "no create outside a transaction met the guard: {total:?}");
}
