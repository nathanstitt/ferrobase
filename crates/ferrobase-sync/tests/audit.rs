//! The read rule of the audit log over the sync protocol (design `docs/specs/2026-12-22-audit-core-design.md`, section
//! 5): `{"_auditTarget": {}}` on the built-in collection `audit`.
//!
//! `notes/shared` is the model of fbtest `shared`: a member of its group (`group_members`, through `_exists`) reads a row,
//! and it is registered with the parent `group_id` (into `user_groups`, which each user but a guest reads). `notes/memo`
//! (each user reads it) is registered with no parent. `notes/loose` (each user reads it) is registered first and dropped
//! later. Carol and alice are in the group `g1`; bob is not; dave is a superuser.
//!
//! Test rules: no sleep, no time bound but `HANG_GUARD`. A count of the hub (`FeedCounts::full_queries`) shows the full
//! queries of the change feed.
use ferrobase_data::{AuditInstall, AuditRegistration, PackageName, User};
use ferrobase_sync::auth::SessionKind;
use ferrobase_sync::test_support::{Client, Held, TestAuthenticator, TestServer, start, start_with_managers, test_id};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "shared": {
            "fields": {
                "title": { "type": "text", "required": false },
                "group_id": { "type": "relation", "target": "user_groups", "required": true, "onDelete": "cascade" }
            },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "ferrobase/group_members", "_on": { "group_id": { "_field": "group_id" }, "user": { "_user": "id" } } } },
                "create": { "_exists": { "_collection": "ferrobase/group_members", "_on": { "group_id": { "_field": "group_id" }, "user": { "_user": "id" } } } },
                "update": { "_exists": { "_collection": "ferrobase/group_members", "_on": { "group_id": { "_field": "group_id" }, "user": { "_user": "id" } } } },
                "delete": { "_exists": { "_collection": "ferrobase/group_members", "_on": { "group_id": { "_field": "group_id" }, "user": { "_user": "id" } } } }
            }
        },
        "memo": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "loose": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const AUDIT: &str = "audit";
const SHARED: &str = "notes/shared";

fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

fn registration(collection: &str, parent: Option<&str>) -> AuditRegistration {
    AuditRegistration {
        package: PackageName::parse("notes").unwrap(),
        collection: collection.to_string(),
        fields: vec!["title".to_string()],
        redact: Vec::new(),
        parent: parent.map(str::to_string),
        readers: ferrobase_data::AuditReaders::Rule,
    }
}

/// The set of the tests: `shared` (parent `group_id`) and `memo`, with `loose` when `loose` is true.
fn registrations(loose: bool) -> Vec<AuditRegistration> {
    let mut all = vec![registration("shared", Some("group_id")), registration("memo", None)];
    if loose {
        all.push(registration("loose", None));
    }
    all
}

fn install(server: &TestServer, set: Vec<AuditRegistration>, stamp: u64) {
    assert_eq!(server.database.install_audit(set, stamp).unwrap(), AuditInstall::Installed, "the install of stamp {stamp}");
}

fn commit(server: &TestServer, user: &User, ops: Value) -> u64 {
    server.write_as(user, ops).unwrap_or_else(|failure| panic!("the write failed: {failure}"))
}

fn full(server: &TestServer, ops: Value) -> u64 {
    server.write_full(ops).unwrap_or_else(|failure| panic!("the write failed: {failure}"))
}

fn insert(collection: &str, id: &str, row: Value) -> Value {
    let mut row = row;
    row["id"] = json!(test_id(id));
    json!({"op": "insert", "collection": collection, "row": row})
}

fn delete(collection: &str, id: &str) -> Value {
    json!({"op": "delete", "collection": collection, "id": test_id(id)})
}

/// The server of the module doc: the set with `loose`, the group `g1` with carol and alice, dave a superuser, and the
/// row `s1` of `g1` that carol made.
async fn serve() -> TestServer {
    let server = start(SCHEMA).await;
    server.add_users(&[test_id("carol"), test_id("dave")]);
    install(&server, registrations(true), 1);
    full(
        &server,
        json!([
            {"op": "update", "collection": "users", "id": test_id("dave"), "set": {"superuser": true}},
            insert("user_groups", "g1", json!({"name": "one"})),
            insert("group_members", "m1", json!({"group_id": test_id("g1"), "user": test_id("carol")})),
            insert("group_members", "m2", json!({"group_id": test_id("g1"), "user": test_id("alice")}))
        ]),
    );
    commit(&server, &user("carol"), json!([insert(SHARED, "s1", json!({"title": "one", "group_id": test_id("g1")}))]));
    server
}

fn of(collection: &str) -> Value {
    json!({"collection": {"_eq": collection}})
}

async fn subscribe(client: &mut Client, held: &mut Held, id: &str, filter: &Value) -> Value {
    client.send(json!({"t": "sub", "id": id, "collection": AUDIT, "where": filter})).await;
    loop {
        let message = client.next().await;
        held.apply(&message);
        if (message["t"] == "snapshot" && message["sub"] == id) || (message["t"] == "error" && message["id"] == id) {
            return message;
        }
    }
}

/// The (op, record) of the rows of a `snapshot`, sorted.
fn rows(snapshot: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = snapshot["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("a snapshot: {snapshot}"))
        .iter()
        .map(|row| (row["op"].as_str().unwrap().to_string(), row["record"].as_str().unwrap().to_string()))
        .collect();
    out.sort();
    out
}

/// The (op, record) of the rows that `held` has for `sub`, sorted.
fn held_rows(held: &Held, sub: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = held.subs.get(sub).map_or_default(|rows| {
        rows.values().map(|row| (row["op"].as_str().unwrap().to_string(), row["record"].as_str().unwrap().to_string())).collect()
    });
    out.sort();
    out
}

fn row(op: &str, record: &str) -> (String, String) {
    (op.to_string(), test_id(record))
}

/// A user outside the group gets no row of the group's record; a member (through `_exists` on `group_members`) gets
/// it; a superuser gets it too.
#[tokio::test]
async fn a_member_of_the_group_reads_the_rows_and_another_user_does_not() {
    let server = serve().await;
    let mut held = Held::default();
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(rows(&subscribe(&mut bob, &mut held, "b", &of(SHARED)).await), Vec::new(), "bob is not in the group");
    let mut carol = Client::connect(server.port, &test_id("carol")).await;
    assert_eq!(rows(&subscribe(&mut carol, &mut held, "c", &of(SHARED)).await), [row("create", "s1")]);
    let mut dave = Client::connect(server.port, &test_id("dave")).await;
    assert_eq!(rows(&subscribe(&mut dave, &mut held, "d", &of(SHARED)).await), [row("create", "s1")], "a superuser reads all");
}

/// A change of the membership adds the rows live and takes them away live.
#[tokio::test]
async fn a_change_of_the_membership_adds_and_removes_the_rows_live() {
    let server = serve().await;
    let mut held = Held::default();
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(rows(&subscribe(&mut bob, &mut held, "b", &of(SHARED)).await), Vec::new());

    let joined = full(&server, json!([insert("group_members", "m3", json!({"group_id": test_id("g1"), "user": test_id("bob")}))]));
    bob.apply_until_commit(&mut held, joined).await;
    assert_eq!(held_rows(&held, "b"), [row("create", "s1")], "bob joined the group");

    let left = full(&server, json!([delete("group_members", "m3")]));
    bob.apply_until_commit(&mut held, left).await;
    assert_eq!(held_rows(&held, "b"), Vec::new(), "bob left the group");
}

/// A deleted record with a parent: its rows are read by each reader of the parent row (`user_groups`: each user but a
/// guest), so bob reads them now. A deleted record with no parent (`memo`): only a superuser reads its rows.
#[tokio::test]
async fn the_rows_of_a_deleted_record_follow_its_parent_or_only_a_superuser_reads_them() {
    let server = serve().await;
    commit(&server, &user("carol"), json!([delete(SHARED, "s1")]));
    commit(&server, &user("bob"), json!([insert("notes/memo", "o1", json!({"title": "memo"}))]));
    commit(&server, &user("bob"), json!([delete("notes/memo", "o1")]));
    let mut held = Held::default();
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(rows(&subscribe(&mut bob, &mut held, "b", &of(SHARED)).await), [row("create", "s1"), row("delete", "s1")]);
    assert_eq!(rows(&subscribe(&mut bob, &mut held, "m", &of("notes/memo")).await), Vec::new(), "no parent: superuser only");
    let mut dave = Client::connect(server.port, &test_id("dave")).await;
    assert_eq!(rows(&subscribe(&mut dave, &mut held, "d", &of("notes/memo")).await), [row("create", "o1"), row("delete", "o1")]);
}

/// The rows of a collection that is no longer registered: only a superuser reads them. A sub that held them when the set
/// changed closes with 1012, and its next snapshot has none of them; a connection with no `audit` sub stays open.
#[tokio::test]
async fn a_collection_that_is_no_longer_registered_is_read_by_a_superuser_only() {
    let server = serve().await;
    commit(&server, &user("bob"), json!([insert("notes/loose", "l1", json!({"title": "loose"}))]));
    let mut held = Held::default();
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(rows(&subscribe(&mut bob, &mut held, "b", &of("notes/loose")).await), [row("create", "l1")]);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;

    // An install of the same entries (a swap that changed no registration) changes no rule: the sub stays.
    install(&server, registrations(true), 2);
    bob.send(json!({"t": "ping"})).await;
    assert_eq!(bob.next().await["t"], "pong", "the same set: the sub on audit stays");

    install(&server, registrations(false), 3);

    assert_eq!(bob.close_before_pong().await, Some(1012), "the sub on audit closes at the change of the set");
    alice.send(json!({"t": "ping"})).await;
    assert_eq!(alice.next().await["t"], "pong", "a connection with no sub on audit stays");
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(rows(&subscribe(&mut bob, &mut held, "b2", &of("notes/loose")).await), Vec::new());
    let mut dave = Client::connect(server.port, &test_id("dave")).await;
    assert_eq!(rows(&subscribe(&mut dave, &mut held, "d", &of("notes/loose")).await), [row("create", "l1")]);
}

/// Plan Task 8: the uninstall of `notes` deletes its audit rows with no capture. The raise of the uninstall closes the
/// connections of the superuser and of a member of the group with 1012; each resumes, and its `sub` with `since` gets a
/// snapshot with none of the rows.
#[tokio::test]
async fn an_uninstall_takes_the_rows_of_the_package_from_a_superuser_and_a_member() {
    let server = serve().await;
    // `uninstall_on` deletes the package's secrets: the auth crate makes `_secrets` on a real server.
    server
        .database
        .with_writer(|conn| {
            conn.execute_batch(r#"CREATE TABLE "_secrets" ("key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL) STRICT;"#)
        })
        .unwrap()
        .unwrap();
    let mut held = Held::default();
    let (mut dave, ready) = Client::connect_resuming(server.port, &test_id("dave"), None).await;
    let session = ready["session"].as_str().unwrap().to_string();
    let snapshot = subscribe(&mut dave, &mut held, "d", &of(SHARED)).await;
    assert_eq!(rows(&snapshot), [row("create", "s1")]);
    let since = snapshot["seq"].as_u64().unwrap();
    // Carol is no superuser: she reads the rows as a member of the group.
    let (mut carol, carol_ready) = Client::connect_resuming(server.port, &test_id("carol"), None).await;
    let carol_session = carol_ready["session"].as_str().unwrap().to_string();
    let carol_snapshot = subscribe(&mut carol, &mut held, "c", &of(SHARED)).await;
    assert_eq!(rows(&carol_snapshot), [row("create", "s1")]);
    let carol_since = carol_snapshot["seq"].as_u64().unwrap();

    let collections: Vec<_> =
        ["notes/shared", "notes/memo", "notes/loose"].map(|c| ferrobase_data::CollectionName::parse(c).unwrap()).into();
    server
        .database
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            ferrobase_data::uninstall::uninstall_on(&tx, &PackageName::parse("notes").unwrap(), &collections, &[], 0).unwrap();
            tx.commit().unwrap();
        })
        .unwrap();

    assert_eq!(dave.close_before_pong().await, Some(1012), "the raise of the uninstall closes the connection");
    let (mut dave, _) = Client::connect_resuming(server.port, &test_id("dave"), Some(&session)).await;
    dave.send(json!({"t": "sub", "id": "d2", "collection": AUDIT, "where": of(SHARED), "since": since})).await;
    let answer = dave.next().await;
    assert_eq!(answer["t"], "snapshot", "a cursor from before the uninstall gets a snapshot: {answer}");
    assert_eq!(rows(&answer), Vec::new(), "the rows of the package are gone");

    assert_eq!(carol.close_before_pong().await, Some(1012), "the raise closes the connection of a member too");
    let (mut carol, _) = Client::connect_resuming(server.port, &test_id("carol"), Some(&carol_session)).await;
    carol.send(json!({"t": "sub", "id": "c2", "collection": AUDIT, "where": of(SHARED), "since": carol_since})).await;
    let answer = carol.next().await;
    assert_eq!(answer["t"], "snapshot", "a cursor from before the uninstall gets a snapshot: {answer}");
    assert_eq!(rows(&answer), Vec::new(), "the member gets no row of the removed package");
}

/// A package whose current schema has no collection, with the audit rows of a collection that an earlier version
/// dropped: the uninstall deletes them and raises. The superuser's sub that held a row closes with 1012, and its resumed
/// `sub` with `since` gets none of the rows. The closure path of the writer also raises here (the delete of `audit` is a
/// change with no capture); the data test `audit_uninstall` checks the raise of `uninstall_on` itself.
#[tokio::test]
async fn an_uninstall_with_no_collection_but_audit_rows_raises() {
    let server = serve().await;
    // `uninstall_on` deletes the package's secrets: the auth crate makes `_secrets` on a real server.
    server
        .database
        .with_writer(|conn| {
            conn.execute_batch(r#"CREATE TABLE "_secrets" ("key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL) STRICT;"#)
        })
        .unwrap()
        .unwrap();
    let mut held = Held::default();
    let (mut dave, ready) = Client::connect_resuming(server.port, &test_id("dave"), None).await;
    let session = ready["session"].as_str().unwrap().to_string();
    let snapshot = subscribe(&mut dave, &mut held, "d", &of(SHARED)).await;
    assert_eq!(rows(&snapshot), [row("create", "s1")]);
    let since = snapshot["seq"].as_u64().unwrap();

    // The current schema of `notes` lists no collection: `notes/shared` is a collection that an earlier version dropped.
    server
        .database
        .with_writer(|conn| {
            let tx = conn.transaction().unwrap();
            let report = ferrobase_data::uninstall::uninstall_on(&tx, &PackageName::parse("notes").unwrap(), &[], &[], 0).unwrap();
            tx.commit().unwrap();
            assert_eq!(report.deleted.get("audit"), Some(&1), "{:?}", report.deleted);
        })
        .unwrap();

    assert_eq!(dave.close_before_pong().await, Some(1012), "the delete of audit rows raises");
    let (mut dave, _) = Client::connect_resuming(server.port, &test_id("dave"), Some(&session)).await;
    dave.send(json!({"t": "sub", "id": "d2", "collection": AUDIT, "where": of(SHARED), "since": since})).await;
    let answer = dave.next().await;
    assert_eq!(answer["t"], "snapshot", "a cursor from before the uninstall gets a snapshot: {answer}");
    assert_eq!(rows(&answer), Vec::new(), "the rows of the dropped collection are gone");
}

/// Plan Task 8b: a migration of `notes` that drops `loose` deletes its audit rows in the migration transaction, and the
/// transaction raises. The superuser's sub that held a row closes with 1012, and its resumed `sub` with `since` gets a
/// snapshot with none of the rows. The closure path of the writer also raises here; the data test `audit_drop` checks
/// the raise of the migration transaction itself.
#[tokio::test]
async fn a_migration_that_drops_a_collection_takes_its_rows_from_a_client() {
    let server = serve().await;
    commit(&server, &user("bob"), json!([insert("notes/loose", "l1", json!({"title": "loose"}))]));
    let mut held = Held::default();
    let (mut dave, ready) = Client::connect_resuming(server.port, &test_id("dave"), None).await;
    let session = ready["session"].as_str().unwrap().to_string();
    let snapshot = subscribe(&mut dave, &mut held, "d", &of("notes/loose")).await;
    assert_eq!(rows(&snapshot), [row("create", "l1")]);
    let since = snapshot["seq"].as_u64().unwrap();

    let file = ferrobase_migrate::MigrationFile::new("0001_drop.sql", "-- ferrobase migration, format 1\n-- up\nDROP TABLE notes_loose;\n");
    let notes =
        ferrobase_migrate::PackageMigrations { package: PackageName::parse("notes").unwrap(), files: vec![file], private_tables: None };
    server.database.with_writer(move |conn| ferrobase_migrate::up(conn, &[notes]).map(drop)).unwrap().unwrap();

    assert_eq!(dave.close_before_pong().await, Some(1012), "the delete of audit rows raises");
    // The operation that runs such a migration installs the set of the new version, with no `loose`.
    install(&server, registrations(false), 2);
    let (mut dave, _) = Client::connect_resuming(server.port, &test_id("dave"), Some(&session)).await;
    dave.send(json!({"t": "sub", "id": "d2", "collection": AUDIT, "where": of("notes/loose"), "since": since})).await;
    let answer = dave.next().await;
    assert_eq!(answer["t"], "snapshot", "a cursor from before the migration gets a snapshot: {answer}");
    assert_eq!(rows(&answer), Vec::new(), "the rows of the dropped collection are gone");
}

/// A sub and an aggregate on `audit` need `collection` `_eq` a value in their `where`.
#[tokio::test]
async fn a_sub_or_an_aggregate_with_no_collection_is_refused() {
    let server = serve().await;
    let mut held = Held::default();
    let mut carol = Client::connect(server.port, &test_id("carol")).await;
    for (id, filter) in
        [("s1", Value::Null), ("s2", json!({"record": {"_eq": test_id("s1")}})), ("s3", json!({"collection": {"_neq": SHARED}}))]
    {
        let answer = subscribe(&mut carol, &mut held, id, &filter).await;
        assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("audit_collection_required")), "{answer}");
    }
    let nested = json!({"_and": [{"record": {"_eq": test_id("s1")}}, {"collection": {"_eq": SHARED}}]});
    assert_eq!(rows(&subscribe(&mut carol, &mut held, "s4", &nested).await), [row("create", "s1")]);
    carol.send(json!({"t": "agg", "id": "a1", "collection": AUDIT, "where": null, "measures": [{"fn": "count", "as": "n"}]})).await;
    let answer = carol.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("audit_collection_required")), "{answer}");
}

/// An aggregate on `audit` counts the rows that the user reads, by actor.
#[tokio::test]
async fn an_aggregate_counts_the_readable_rows_by_actor() {
    let server = serve().await;
    commit(&server, &user("alice"), json!([{"op": "update", "collection": SHARED, "id": test_id("s1"), "set": {"title": "two"}}]));
    let message = |id: &str| json!({"t": "agg", "id": id, "collection": AUDIT, "where": of(SHARED), "groupBy": ["actor"], "measures": [{"fn": "count", "as": "n"}]});
    let mut carol = Client::connect(server.port, &test_id("carol")).await;
    carol.send(message("a1")).await;
    let answer = carol.next().await;
    assert_eq!(answer["t"], "aggSnapshot", "{answer}");
    let mut groups: Vec<(String, u64)> = answer["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| (group["key"][0].as_str().unwrap().to_string(), group["values"]["n"].as_u64().unwrap()))
        .collect();
    groups.sort();
    let mut expected = vec![(test_id("alice"), 1), (test_id("carol"), 1)];
    expected.sort();
    assert_eq!(groups, expected);
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    bob.send(message("a2")).await;
    let answer = bob.next().await;
    assert_eq!(answer["groups"], json!([]), "bob reads no row: {answer}");
}

/// Narrowing (section 5.3): a commit of another registered collection (`memo`) does not query the sub on the rows of
/// `shared` again in full; a commit of `shared` does, and so does one of `users`.
#[tokio::test]
async fn a_commit_of_another_registered_collection_does_not_query_the_sub_again() {
    let server = serve().await;
    let mut held = Held::default();
    let mut carol = Client::connect(server.port, &test_id("carol")).await;
    subscribe(&mut carol, &mut held, "c", &of(SHARED)).await;
    let before = server.hub.feed_counts().full_queries;
    let ids_before = server.hub.feed_counts().id_queries;

    let memo = commit(&server, &user("bob"), json!([insert("notes/memo", "o1", json!({"title": "memo"}))]));
    let frames = carol.apply_until_commit(&mut held, memo).await;
    assert_eq!(frames.iter().filter(|frame| frame["t"] == "change").count(), 0, "{frames:?}");
    assert_eq!(server.hub.feed_counts().full_queries, before, "no full query for a commit of memo");
    assert_eq!(server.hub.feed_counts().id_queries, ids_before, "no id query for the audit row of memo");

    let shared =
        commit(&server, &user("alice"), json!([{"op": "update", "collection": SHARED, "id": test_id("s1"), "set": {"title": "x"}}]));
    carol.apply_until_commit(&mut held, shared).await;
    assert_eq!(server.hub.feed_counts().full_queries, before + 1, "a commit of shared queries it in full");
    assert_eq!(held_rows(&held, "c"), [row("create", "s1"), row("update", "s1")]);

    let users = full(&server, json!([{"op": "update", "collection": "users", "id": test_id("bob"), "set": {"name": "Bob"}}]));
    carol.apply_until_commit(&mut held, users).await;
    assert_eq!(server.hub.feed_counts().full_queries, before + 2, "a commit of users queries it in full");
}

/// Design 4.4: a client `write` of `audit` (insert, update or delete) is refused with `audit_read_only`, also for a
/// superuser, and the rows stay as they were.
#[tokio::test]
async fn a_client_write_of_audit_is_refused() {
    let server = serve().await;
    let mut held = Held::default();
    let mut dave = Client::connect(server.port, &test_id("dave")).await;
    let snapshot = subscribe(&mut dave, &mut held, "d", &of(SHARED)).await;
    assert_eq!(rows(&snapshot), [row("create", "s1")]);
    let id = snapshot["rows"][0]["id"].as_str().expect("the id of the audit row").to_string();
    let forged = json!({"op": "insert", "collection": AUDIT, "row": {"id": test_id("forged"), "at": 1, "op": "create",
        "collection": SHARED, "record": test_id("s1"), "actor_kind": "system", "changes": {}}});
    let update = json!({"op": "update", "collection": AUDIT, "id": id, "set": {"op": "delete"}});
    let delete = json!({"op": "delete", "collection": AUDIT, "id": id});
    let mut carol = Client::connect(server.port, &test_id("carol")).await;
    for (who, client) in [("carol", &mut carol), ("dave", &mut dave)] {
        for ops in [&forged, &update, &delete] {
            let result = client.write("w", json!([ops])).await;
            let answer = (result["ok"].as_bool(), result["error"]["code"].as_str());
            assert_eq!(answer, (Some(false), Some("audit_read_only")), "{who}: {result}");
        }
    }
    assert_eq!(rows(&subscribe(&mut carol, &mut held, "c", &of(SHARED)).await), [row("create", "s1")]);
}

/// Audit-read Task 5: a live `sub` on `audit` of a collection gets the event row of that collection from a commit that
/// holds only events (`Database::write_events`), with no change of a record. The test server has no manager roles, so
/// the reader is the superuser; the hub sends the row by the same path for each reader.
#[tokio::test]
async fn a_commit_of_events_only_reaches_a_live_sub() {
    let server = serve().await;
    let mut held = Held::default();
    let mut dave = Client::connect(server.port, &test_id("dave")).await;
    assert_eq!(rows(&subscribe(&mut dave, &mut held, "d", &of("notes/memo")).await), Vec::new());
    let notes = PackageName::parse("notes").unwrap();
    let record = test_id("o9");
    let event = ferrobase_data::AuditEvent::new(&notes, "memo.seen", Some("memo"), Some(&record), json!({})).unwrap();
    let seq = server.database.write_events(ferrobase_data::Origin::new("events".to_string(), None), vec![event], None).unwrap();
    dave.apply_until_commit(&mut held, seq).await;
    assert_eq!(held_rows(&held, "d"), [row("event", "o9")]);
}

/// The server of the session-kind tests: the manager role `admin`; `shared` registered with `readers: managers`; erin
/// has the role `admin` and is in no group; dave is a superuser in no group; carol is in `g1` and made `s1`; an event of
/// `shared` names `s1`.
async fn serve_managed() -> TestServer {
    let server = start_with_managers(SCHEMA, &["admin"]).await;
    server.add_users(&[test_id("carol"), test_id("dave"), test_id("erin")]);
    let shared = AuditRegistration { readers: ferrobase_data::AuditReaders::Managers, ..registration("shared", Some("group_id")) };
    install(&server, vec![shared, registration("memo", None)], 1);
    full(
        &server,
        json!([
            {"op": "update", "collection": "users", "id": test_id("dave"), "set": {"superuser": true}},
            {"op": "update", "collection": "users", "id": test_id("erin"), "set": {"role": "admin"}},
            insert("user_groups", "g1", json!({"name": "one"})),
            insert("group_members", "m1", json!({"group_id": test_id("g1"), "user": test_id("carol")}))
        ]),
    );
    commit(&server, &user("carol"), json!([insert(SHARED, "s1", json!({"title": "one", "group_id": test_id("g1")}))]));
    let notes = PackageName::parse("notes").unwrap();
    let record = test_id("s1");
    let event = ferrobase_data::AuditEvent::new(&notes, "shared.seen", Some("shared"), Some(&record), json!({})).unwrap();
    server.database.write_events(ferrobase_data::Origin::new("events".to_string(), None), vec![event], None).unwrap();
    server
}

/// The rows of `notes/shared` that the session `token` reads by a `sub` on `audit`.
async fn shared_rows_of(server: &TestServer, token: &str) -> Vec<(String, String)> {
    let mut held = Held::default();
    let (mut client, _) = Client::connect_with_token(server.port, token).await;
    rows(&subscribe(&mut client, &mut held, "s", &of(SHARED)).await)
}

/// The token of `who` in a session of `kind`.
fn token_of(who: &str, kind: SessionKind) -> String {
    TestAuthenticator::token_with(&test_id(who), kind, false, &format!("{who}-{}", kind.as_str()))
}

/// Final review I1: the manager branch of `_auditTarget` reads the session kind. A manager reads each row of a
/// `managers` collection in a sign-in session and in an impersonation session. An API token of the same manager reads
/// none, as `db.auditLog` refuses it. A user who is not a manager reads none either.
#[tokio::test]
async fn an_api_token_of_a_manager_reads_no_row_of_a_managers_collection() {
    let server = serve_managed().await;
    let manager_view = vec![row("create", "s1"), row("event", "s1")];
    assert_eq!(shared_rows_of(&server, &token_of("erin", SessionKind::User)).await, manager_view, "a manager in a sign-in session");
    assert_eq!(shared_rows_of(&server, &token_of("erin", SessionKind::Impersonation)).await, manager_view, "an impersonation session");
    assert_eq!(shared_rows_of(&server, &token_of("erin", SessionKind::ApiToken)).await, Vec::new(), "an API token of the manager");
    assert_eq!(shared_rows_of(&server, &token_of("bob", SessionKind::User)).await, Vec::new(), "a user who is not a manager");
    assert_eq!(shared_rows_of(&server, &token_of("carol", SessionKind::ApiToken)).await, [row("create", "s1")], "the record rule");
}

/// Final review I1 (the superuser branch, ruled into this PR): a superuser reads each row in a sign-in session. An API
/// token of the same superuser reads only what the record rule gives it, as `db.auditLog` refuses it.
#[tokio::test]
async fn an_api_token_of_a_superuser_reads_no_row_by_the_superuser_branch() {
    let server = serve_managed().await;
    let all = vec![row("create", "s1"), row("event", "s1")];
    assert_eq!(shared_rows_of(&server, &token_of("dave", SessionKind::User)).await, all, "a superuser in a sign-in session");
    assert_eq!(shared_rows_of(&server, &token_of("dave", SessionKind::ApiToken)).await, Vec::new(), "an API token of the superuser");
}
