//! The filters of server code (spec sections 6.10 and 16.2, "Filters"; Task 15), through a real bundle:
//! - for 128 generated filters (no user value), the builder form (the real functions of `@ferrobase/client/filter`, in
//!   the fixture's job `find`) and the JSON form give the same records through `db.find`, with full authority and as a
//!   user, and the same records as a client's `sub` of that user with that `where`;
//! - each vector of the null logic spec whose truth is unknown (`crates/ferrobase-data/tests/fixtures/null_vectors.json`)
//!   gives no match through `db.find`, with full authority and as a user;
//! - a null literal in each of the six comparisons and in a list is refused with `invalid_expression` and the hint, in
//!   the two forms.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep; a test waits on a
//! frame or on the result of `Pool::run_for_tests`.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod proof_support;

use std::sync::{Arc, Mutex};

use ferrobase_js::Pool;
use ferrobase_sync::test_support::{Client, TestServer, test_id};
use proof_support::{RUNTIME, RowRules, run, schema_json, serve, user_json};
use proptest::prelude::*;
use proptest::test_runner::{Config, FileFailurePersistence, TestCaseError, TestRunner};
use serde_json::{Value, json};

const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ferrobase-data/tests/fixtures/null_vectors.json");

/// The schema of the proofs (open rules; `secret` is hidden from all but its owner) with a collection `vectors` that
/// has the fields of the null vectors (the relations `p` and `q` are text here: a vector's ids point to no row).
fn schema() -> String {
    let mut schema: Value = serde_json::from_str(&schema_json(&RowRules::open())).unwrap();
    let field = |kind: &str| json!({ "type": kind, "required": false });
    schema["collections"]["vectors"] = json!({
        "fields": {
            "t": field("text"), "n": field("int"), "r": field("real"), "b": field("bool"),
            "d": field("date"), "e": field("text"), "p": field("text"), "q": field("text")
        },
        "indexes": [],
        "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
    });
    schema.to_string()
}

/// The items of the filter proof: each value of each field, nulls among them.
fn items() -> Vec<Value> {
    let rows = [
        ("i0", json!("a"), json!(0), json!(true), json!(test_id("alice")), json!("s"), json!("a")),
        ("i1", json!("b"), json!(3), json!(false), json!(test_id("bob")), Value::Null, json!("b")),
        ("i2", Value::Null, json!(-1), Value::Null, Value::Null, json!("s"), Value::Null),
        ("i3", json!("a"), Value::Null, json!(true), json!(test_id("carol")), Value::Null, json!("b")),
        ("i4", json!("b"), json!(3), json!(false), json!(test_id("alice")), json!("s"), json!("a")),
        ("i5", Value::Null, Value::Null, Value::Null, Value::Null, Value::Null, Value::Null),
    ];
    rows.into_iter()
        .map(|(id, title, n, done, owner, secret, note)| {
            json!({ "id": test_id(id), "title": title, "n": n, "done": done, "owner": owner, "secret": secret, "note": note })
        })
        .collect()
}

async fn seeded() -> (TestServer, Arc<Pool>) {
    let (server, pool) = serve(&schema()).await;
    let ops: Vec<Value> = items().into_iter().map(|row| json!({ "op": "insert", "collection": "notes/items", "row": row })).collect();
    server.write_full(Value::Array(ops)).unwrap();
    (server, pool)
}

/// A filter as the fixture's description (`{ op, field, value }` trees) and as its JSON form.
#[derive(Debug, Clone)]
struct Generated {
    description: Value,
    json: Value,
}

/// A leaf: a comparison, a list or a null test on one field, with a value of the field's kind (no null literal).
fn leaf() -> impl Strategy<Value = Generated> {
    let compare = |field: &'static str, ops: &'static [&'static str], values: Vec<Value>| {
        (proptest::sample::select(ops), proptest::sample::select(values)).prop_map(move |(op, value)| {
            let wire = match op {
                "eq" => "_eq",
                "ne" => "_neq",
                "lt" => "_lt",
                "lte" => "_lte",
                "gt" => "_gt",
                _ => "_gte",
            };
            Generated { description: json!({ "op": op, "field": field, "value": value }), json: json!({ field: { wire: value } }) }
        })
    };
    const ORDERED: &[&str] = &["eq", "ne", "lt", "lte", "gt", "gte"];
    const EQUALITY: &[&str] = &["eq", "ne"];
    let users = vec![json!(test_id("alice")), json!(test_id("bob")), json!(test_id("carol"))];
    prop_oneof![
        compare("title", ORDERED, vec![json!("a"), json!("b"), json!("")]),
        compare("note", ORDERED, vec![json!("a"), json!("b")]),
        compare("secret", ORDERED, vec![json!("s"), json!("t")]),
        compare("n", ORDERED, vec![json!(-1), json!(0), json!(3), json!(9)]),
        compare("done", EQUALITY, vec![json!(true), json!(false)]),
        compare("owner", EQUALITY, users.clone()),
        (
            proptest::sample::select(vec!["title", "note", "secret"]),
            proptest::collection::vec(proptest::sample::select(vec!["a", "b", "s"]), 0..3)
        )
            .prop_map(|(field, values)| Generated {
                description: json!({ "op": "in", "field": field, "values": values }),
                json: json!({ field: { "_in": values } }),
            }),
        proptest::sample::select(vec!["title", "n", "done", "owner", "secret", "note"]).prop_map(|field| Generated {
            description: json!({ "op": "isNull", "field": field }),
            json: json!({ field: { "_is_null": true } }),
        }),
    ]
}

fn tree() -> impl Strategy<Value = Generated> {
    leaf().prop_recursive(3, 12, 3, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..3).prop_map(|items| Generated {
                description: json!({ "op": "and", "items": items.iter().map(|item| item.description.clone()).collect::<Vec<_>>() }),
                json: json!({ "_and": items.iter().map(|item| item.json.clone()).collect::<Vec<_>>() }),
            }),
            proptest::collection::vec(inner.clone(), 1..3).prop_map(|items| Generated {
                description: json!({ "op": "or", "items": items.iter().map(|item| item.description.clone()).collect::<Vec<_>>() }),
                json: json!({ "_or": items.iter().map(|item| item.json.clone()).collect::<Vec<_>>() }),
            }),
            inner.prop_map(|item| Generated {
                description: json!({ "op": "not", "item": item.description }),
                json: json!({ "_not": item.json }),
            }),
        ]
    })
}

/// The ids of a find of the job `find`, sorted; a refusal fails the test.
async fn ids(pool: &Arc<Pool>, payload: Value) -> Result<Vec<String>, String> {
    let result = run(pool, "find", &payload).await;
    let Some(ids) = result["ids"].as_array() else { return Err(result.to_string()) };
    let mut ids: Vec<String> = ids.iter().map(|id| id.as_str().unwrap().to_string()).collect();
    ids.sort();
    Ok(ids)
}

/// The ids of the snapshot of a client's `sub` with `filter`, sorted.
async fn snapshot_ids(client: &mut Client, id: &str, filter: &Value) -> Vec<String> {
    client.send(json!({ "t": "sub", "id": id, "collection": "notes/items", "where": filter })).await;
    loop {
        let message = client.next().await;
        if message["t"] == "snapshot" && message["sub"] == id {
            let mut ids: Vec<String> =
                message["rows"].as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap().to_string()).collect();
            ids.sort();
            return ids;
        }
        assert!(!(message["t"] == "error" && message["id"] == id), "the sub of {filter} was refused: {message}");
    }
}

#[test]
fn the_builder_form_the_json_form_and_a_client_sub_give_the_same_records() {
    let (server, pool) = RUNTIME.block_on(seeded());
    let alice = user_json("alice", "member");
    let matched = Mutex::new(0usize);
    let config = Config {
        cases: 128,
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/server_filters.proptest-regressions"
        )))),
        ..Config::default()
    };
    let outcome = TestRunner::new(config).run(&tree(), |filter| {
        RUNTIME.block_on(async {
            for user in [Value::Null, alice.clone()] {
                let built = ids(&pool, json!({ "user": user, "description": filter.description })).await;
                let written = ids(&pool, json!({ "user": user, "json": filter.json })).await;
                prop_assert_eq!(&built, &written, "user {} filter {:?}", user, filter);
                let found = built.map_err(TestCaseError::fail)?;
                *matched.lock().unwrap() += found.len();
                if user == alice {
                    let mut client = Client::connect(server.port, &test_id("alice")).await;
                    let from_client = snapshot_ids(&mut client, "s1", &filter.json).await;
                    prop_assert_eq!(&found, &from_client, "db.as(alice) and alice's sub differ for {:?}", filter);
                }
            }
            Ok(())
        })
    });
    if let Err(failure) = outcome {
        panic!("{failure}");
    }
    assert!(*matched.lock().unwrap() > 0, "no generated filter matched a row");
}

#[test]
fn each_vector_whose_truth_is_unknown_matches_no_row() {
    let vectors: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(VECTORS).unwrap()).unwrap();
    let unknown: Vec<&Value> = vectors.iter().filter(|vector| vector["truth"].is_null()).collect();
    assert!(!unknown.is_empty(), "the file has no vector whose truth is null");
    RUNTIME.block_on(async {
        let (server, pool) = serve(&schema()).await;
        let ops: Vec<Value> = unknown
            .iter()
            .enumerate()
            .map(|(index, vector)| {
                let mut row = vector["row"].clone();
                row["id"] = json!(test_id(&format!("v{index}")));
                json!({ "op": "insert", "collection": "notes/vectors", "row": row })
            })
            .collect();
        server.write_full(Value::Array(ops)).unwrap();
        // The vectors are trees of the expression language, made with no schema: some compare a bool with an order
        // operator, which the filter check of a collection refuses. Such a vector is refused with
        // `invalid_expression`; each other vector must run and match no row.
        let (mut ran, mut refused) = (0, 0);
        for (index, vector) in unknown.iter().enumerate() {
            let id = test_id(&format!("v{index}"));
            for user in [Value::Null, user_json("alice", "member")] {
                let result = run(&pool, "find", &json!({ "user": user, "json": vector["wire"], "address": "notes/vectors" })).await;
                if result["code"] == "invalid_expression" {
                    refused += 1;
                    continue;
                }
                let found = result["ids"].as_array().unwrap_or_else(|| panic!("vector {index} gave {result}"));
                assert!(!found.contains(&json!(id)), "vector {index} matched its row; user {user}: {vector}");
                ran += 1;
            }
        }
        assert!(ran > 0, "no vector ran");
        println!("{} vectors of unknown truth: {ran} runs, {refused} refused by the filter check", unknown.len());
    });
}

#[test]
fn a_null_literal_is_refused_with_the_hint_in_the_two_forms() {
    RUNTIME.block_on(async {
        let (_server, pool) = seeded().await;
        let mut cases: Vec<(String, Value, Value)> = ["eq", "ne", "lt", "lte", "gt", "gte"]
            .iter()
            .zip(["_eq", "_neq", "_lt", "_lte", "_gt", "_gte"])
            .map(|(op, wire)| ((*op).to_string(), json!({ "op": op, "field": "n", "value": null }), json!({ "n": { wire: null } })))
            .collect();
        cases.push(("in".to_string(), json!({ "op": "in", "field": "n", "values": [1, null] }), json!({ "n": { "_in": [1, null] } })));
        assert_eq!(cases.len(), 7);
        for (name, description, wire) in cases {
            for payload in [json!({ "user": null, "description": description }), json!({ "user": null, "json": wire })] {
                let result = run(&pool, "find", &payload).await;
                assert_eq!(result["code"], "invalid_expression", "{name}: {payload} gave {result}");
                let message = result["message"].as_str().unwrap();
                assert!(message.contains("isNull") || message.contains("_is_null"), "{name}: no hint in {message}");
            }
        }
    });
}
