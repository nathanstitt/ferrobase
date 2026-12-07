//! No existence oracle over the protocol (spec section 9.1): a client's update or delete of a row that exists but
//! that the client's user cannot read gets the `writeResult` of a row that does not exist (`not_found`), the same
//! stored answer of its write key, and no commit. A row that the user can read and may not write stays
//! `rule_denied`.
use ferrobase_data::{Authority, CollectionName, Hooks, HooksFactory, NoHooks, Op, Row, Value};
use ferrobase_sync::test_support::{Client, TestServer, start, test_id};
use serde_json::{Value as Json, json};

/// A user reads their own notes and the shared ones; the owner and the editor of a note may update and delete it.
const SCHEMA: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "editor": { "type": "text", "required": false },
                "shared": { "type": "bool", "required": true, "default": false },
                "title": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "shared": { "_eq": true } }] },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "editor": { "_eq": { "_user": "id" } } }] },
                "delete": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "editor": { "_eq": { "_user": "id" } } }] }
            }
        }
    }
}"#;

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

/// alice owns each note. bob cannot read `secret` (he is its editor, so the update and delete rules alone let
/// him write it) nor `private`; he can read `public`, whose rules refuse him.
async fn serve() -> TestServer {
    let hooks: HooksFactory = Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>);
    let server = start(SCHEMA, hooks).await;
    let note = |id: &str, editor: Option<&str>, shared: bool| {
        let mut row: Row = [
            ("id".to_string(), Value::Text(test_id(id))),
            ("owner".to_string(), Value::Text(test_id("alice"))),
            ("shared".to_string(), Value::Bool(shared)),
            ("title".to_string(), Value::Text("first".into())),
        ]
        .into_iter()
        .collect();
        if let Some(editor) = editor {
            row.insert("editor".into(), Value::Text(test_id(editor)));
        }
        Op::Insert { collection: notes(), row }
    };
    server
        .database
        .write_as(&Authority::Full, vec![note("secret", Some("bob"), false), note("private", None, false), note("public", None, true)])
        .unwrap();
    server
}

fn update(id: &str) -> Json {
    json!([{"op": "update", "collection": "notes/notes", "id": test_id(id), "set": {"title": "changed"}}])
}

fn delete(id: &str) -> Json {
    json!([{"op": "delete", "collection": "notes/notes", "id": test_id(id)}])
}

/// The `writeResult` with the id that the client sent replaced by `<id>`.
fn shape(result: &Json, id: &str) -> String {
    result.to_string().replace(&test_id(id), "<id>")
}

/// The stored rows, with full authority.
fn rows(server: &TestServer) -> Vec<Row> {
    server.database.find_records(&Authority::Full, &notes(), None, &[], None).unwrap()
}

#[tokio::test]
async fn a_row_that_the_user_cannot_read_gets_the_answer_of_a_row_that_does_not_exist() {
    let server = serve().await;
    let stored = rows(&server);
    let seq = server.database.seq().unwrap();
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let mut cases = 0;
    for (kind, ops) in [("update", update as fn(&str) -> Json), ("delete", delete)] {
        let mut seen = Vec::new();
        for target in ["gone", "secret", "private"] {
            // One key for each case: the second send is a repeat of the first.
            let key = format!("{:0>32}", format!("{kind}-{target}"));
            let first = bob.write_keyed("w", &key, ops(target)).await;
            let again = bob.write_keyed("w", &key, ops(target)).await;
            assert_eq!(first["error"]["code"], "not_found", "{kind} {target}: {first}");
            seen.push((shape(&first, target), shape(&again, target)));
            cases += 1;
        }
        assert!(seen.windows(2).all(|pair| pair[0] == pair[1]), "{kind}: {seen:#?}");
    }
    assert_eq!(cases, 6, "each case ran");
    // Nothing changed and no commit came.
    bob.expect_nothing_before_pong().await;
    assert_eq!(server.database.seq().unwrap(), seq);
    assert_eq!(rows(&server), stored);
}

#[tokio::test]
async fn a_row_that_the_user_can_read_and_may_not_write_is_rule_denied() {
    let server = serve().await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    for ops in [update("public"), delete("public")] {
        let result = bob.write("w", ops).await;
        assert_eq!((result["ok"].as_bool(), result["error"]["code"].as_str()), (Some(false), Some("rule_denied")), "{result}");
    }
    // The editor of the hidden note is not refused by a rule: his write of it is not found.
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let result = alice.write("w", update("secret")).await;
    assert_eq!(result["ok"].as_bool(), Some(true), "the owner writes her note: {result}");
}
