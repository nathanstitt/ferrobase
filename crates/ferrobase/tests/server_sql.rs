//! Raw SQL of server code through the JS API and a real bundle (spec sections 6.5 and 15.2; Task 15): the authorizer
//! keeps raw SQL out of the server's tables, the schema and the settings, outside a transaction, inside
//! `db.transaction` and inside a `before` hook; a raw write feeds a subscription and runs no hook; `db.sql` takes only a
//! template, and `db.as(user)` has no `sql`. The statements are constant templates of the fixture
//! (`tests/fixtures/authority/server/index.ts`).
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep; a test waits on a
//! frame or on the result of `Pool::run_for_tests`.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod proof_support;

use ferrobase_sync::test_support::{Client, TestServer, test_id};
use proof_support::{RUNTIME, RowRules, run, schema_json, serve, user_json};
use serde_json::{Value, json};

/// The number of forbidden statements of the fixture.
const FORBIDDEN: usize = 22;

/// The schema of each table, the settings that a statement could change, and every row of every table: what no
/// refused statement may change.
fn dump(server: &TestServer) -> Vec<String> {
    server
        .database
        .with_writer(|conn| {
            let mut lines = Vec::new();
            for pragma in ["PRAGMA foreign_keys", "PRAGMA journal_mode"] {
                let value: String =
                    conn.query_row(pragma, [], |row| row.get::<_, rusqlite::types::Value>(0)).map(|v| format!("{v:?}")).unwrap();
                lines.push(format!("{pragma} = {value}"));
            }
            let tables: Vec<(String, String, Option<String>)> = conn
                .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            for (kind, name, sql) in &tables {
                lines.push(format!("{kind} {name}: {sql:?}"));
                if kind == "table" {
                    // The name comes from `sqlite_master`, not from a value of a test.
                    // Some tables have no rowid: the lines are sorted here.
                    let mut statement = conn.prepare(&format!("SELECT * FROM \"{name}\"")).unwrap();
                    let columns = statement.column_count();
                    let mut rows: Vec<String> = statement
                        .query_map([], |row| {
                            (0..columns)
                                .map(|index| row.get::<_, rusqlite::types::Value>(index).map(|v| format!("{v:?}")))
                                .collect::<Result<Vec<_>, _>>()
                        })
                        .unwrap()
                        .map(|row| format!("{name}: {}", row.unwrap().join(", ")))
                        .collect();
                    rows.sort();
                    lines.extend(rows);
                }
            }
            lines
        })
        .unwrap()
}

/// A server whose tables hold one item, one member, and one stored write key.
async fn seeded() -> (TestServer, std::sync::Arc<ferrobase_js::Pool>) {
    let (server, pool) = serve(&schema_json(&RowRules::open())).await;
    // The table of the server that the test server does not make: `_migrations` (made by the migrations of `serve`).
    // Without it a statement on it fails to prepare (`storage`) before the authorizer runs. `_jobs` is made by the open
    // of the database (plan 2, Task 2).
    server
        .database
        .with_writer(|conn| {
            conn.execute_batch(
                "CREATE TABLE _migrations (package TEXT NOT NULL, name TEXT NOT NULL, checksum TEXT NOT NULL);
                 INSERT INTO _migrations VALUES ('notes', '0001_init.sql', 'x');",
            )
        })
        .unwrap()
        .unwrap();
    server
        .write_full(json!([
            { "op": "insert", "collection": "notes/items", "row": { "id": test_id("i1"), "title": "a", "owner": test_id("alice") } },
            { "op": "insert", "collection": "notes/members", "row": { "id": test_id("m1"), "user": test_id("alice"), "item": test_id("i1") } },
        ]))
        .unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(
        alice.write("w1", json!([{ "op": "update", "collection": "notes/items", "id": test_id("i1"), "set": { "n": 1 } }])).await["ok"],
        true
    );
    (server, pool)
}

fn codes(result: &Value) -> Vec<String> {
    result.as_array().unwrap_or_else(|| panic!("not an array: {result}")).iter().map(|code| code.as_str().unwrap().to_string()).collect()
}

#[test]
fn full_authority_raw_sql_cannot_touch_a_server_table_ddl_or_a_pragma() {
    RUNTIME.block_on(async {
        let (server, pool) = seeded().await;
        let before = dump(&server);
        assert!(before.iter().any(|line| line.starts_with("_writes: ")), "the dump holds the stored write key: {before:#?}");
        let codes = codes(&run(&pool, "forbidden", &json!({ "where": "db" })).await);
        assert_eq!(codes.len(), FORBIDDEN);
        assert!(codes.iter().all(|code| code == "forbidden_sql"), "{codes:?}");
        assert_eq!(dump(&server), before);
    });
}

#[test]
fn the_same_inside_db_transaction_and_inside_a_before_hook() {
    RUNTIME.block_on(async {
        let (server, pool) = seeded().await;
        let before = dump(&server);
        let codes = codes(&run(&pool, "forbidden", &json!({ "where": "tx" })).await);
        assert_eq!(codes.len(), FORBIDDEN);
        assert!(codes.iter().all(|code| code == "forbidden_sql"), "{codes:?}");
        assert_eq!(dump(&server), before);
        // In a `before` hook: the create of a member runs the statement whose index is in `item` and stores its code.
        let mut alice = Client::connect(server.port, &test_id("alice")).await;
        for index in 0..FORBIDDEN {
            let row = json!({ "id": test_id(&format!("h{index}")), "user": "x", "item": index.to_string() });
            let written = alice.write("w", json!([{ "op": "insert", "collection": "notes/members", "row": row }])).await;
            assert_eq!(written["ok"], true, "{index}: {written}");
        }
        let alice_user = ferrobase_data::test_user(test_id("alice"), "member");
        let members = server.rows_of(&alice_user, "notes/members", &json!({})).unwrap();
        for index in 0..FORBIDDEN {
            assert_eq!(members[&test_id(&format!("h{index}"))]["user"], "forbidden_sql", "statement {index}");
        }
    });
}

#[test]
fn a_raw_write_reaches_a_subscription() {
    RUNTIME.block_on(async {
        let (server, pool) = seeded().await;
        let mut bob = Client::connect(server.port, &test_id("bob")).await;
        bob.send(json!({ "t": "sub", "id": "s1", "collection": "notes/items", "where": null })).await;
        let snapshot = bob.next().await;
        assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
        assert_eq!(run(&pool, "raw_title", &json!({ "id": test_id("i1"), "title": "raw" })).await, json!("ok"));
        let change = loop {
            let message = bob.next().await;
            if message["t"] == "change" {
                break message;
            }
        };
        assert_eq!((change["event"].clone(), change["row"]["title"].clone()), (json!("update"), json!("raw")), "{change}");
    });
}

#[test]
fn a_raw_write_fires_no_hook() {
    RUNTIME.block_on(async {
        let (server, pool) = seeded().await;
        assert_eq!(run(&pool, "raw_member", &json!({ "id": test_id("m1") })).await, json!("ok"));
        let alice = ferrobase_data::test_user(test_id("alice"), "member");
        let member = &server.rows_of(&alice, "notes/members", &json!({})).unwrap()[&test_id("m1")];
        assert_eq!((member["user"].clone(), member["item"].clone()), (json!("raw"), json!(test_id("i1"))), "{member}");
        // A record update of the same row runs the hook: the check above can see it.
        let mut client = Client::connect(server.port, &test_id("alice")).await;
        let update = json!([{ "op": "update", "collection": "notes/members", "id": test_id("m1"), "set": { "user": "u" } }]);
        assert_eq!(client.write("w1", update).await["ok"], true);
        assert_eq!(server.rows_of(&alice, "notes/members", &json!({})).unwrap()[&test_id("m1")]["item"], "hooked");
    });
}

/// P4: server code cannot read or change `_packages`, which holds the manifests and the grants of the installed set.
#[test]
fn raw_sql_cannot_read_packages() {
    RUNTIME.block_on(async {
        let (server, pool) = seeded().await;
        let rows = vec![ferrobase_data::PackageRow {
            name: "notes".to_string(),
            kind: "js".to_string(),
            origin: "app".to_string(),
            version: "1.0.0".to_string(),
            source: r#"{"local":"packages/notes"}"#.to_string(),
            manifest: "{}".to_string(),
            schema: None,
            grants: "{}".to_string(),
            installed_at: 0,
            updated_at: 0,
        }];
        assert_eq!(server.database.record_packages(rows).unwrap(), ["notes"]);
        let before = dump(&server);
        assert!(before.iter().any(|line| line.starts_with("_packages: ")), "the dump holds the row of _packages: {before:#?}");
        let result = run(&pool, "packages_probe", &json!({})).await;
        for statement in ["read", "count", "insert", "update", "delete"] {
            assert_eq!(result[statement], "forbidden_sql", "{statement}: {result}");
        }
        // The twin: a statement with no private table runs.
        assert_eq!(result["twin"], "ok", "{result}");
        assert_eq!(dump(&server), before);
    });
}

#[test]
fn db_sql_with_a_string_throws_and_db_as_user_has_no_sql() {
    RUNTIME.block_on(async {
        let (_server, pool) = serve(&schema_json(&RowRules::open())).await;
        let result = run(&pool, "sql_misuse", &json!({ "user": user_json("alice", "member") })).await;
        // A TypeError (plan decision D6: a wrong argument type is a defect of the code, not a code of the data).
        assert_eq!(
            result["string"], "thrown: TypeError: db.sql: sql takes a tagged template only: db.sql`SELECT ... ${value}`",
            "{result}"
        );
        assert_eq!(result["asUser"], "unavailable_here", "{result}");
    });
}
