//! The test package `fbtest` has a collection `shared` whose read rule reads the core `group_members` (spec 8.6): a user
//! reads a row of `shared` when it is a member of the row's group. The tests run on a `TestAuth` server (port 0) whose
//! schema is core plus the compiled schema of `fbtest`, with `auth.managerRoles = owner,admin`. The rows of `shared`
//! and the first groups are written with full authority (no client rule lets a client write `shared`); the changes of
//! the memberships go through a socket of an admin, as an app does them.
//!
//! Test rules: no sleep, no poll, no time bound (a socket read ends at its own hang guard), no random input.
use ferrobase_auth::test_support::{SettingsPatch, TestAuth, TestUser};
use ferrobase_data::{Authority, CollectionName, Op, PackageName, Row, Value, test_id};
use ferrobase_migrate::{Decisions, MigrationFile, PackageMigrations, generate, read_shape, render, up};
use ferrobase_pkg_fbtest::DECL;
use ferrobase_sync::test_support::Client;
use serde_json::{Value as Json, json};

const SHARED: &str = "fbtest/shared";

/// A server with the core schema and the schema of `fbtest`, and `owner` and `admin` as the manager roles.
async fn server() -> TestAuth {
    let patch = SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .app_package("fbtest")
        .app_schema(DECL.schema.expect("fbtest has a schema"));
    TestAuth::start(patch).await
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// Writes `ops` with full authority: the seed path of the tests.
fn seed(auth: &TestAuth, ops: Vec<Op>) {
    auth.database().write_as(&Authority::Full, ops).expect("the seed is written");
}

fn insert(collection: &str, fields: &[(&str, Value)]) -> Op {
    Op::Insert { collection: CollectionName::parse(collection).expect("a collection"), row: row(fields) }
}

fn group(id: &str) -> Op {
    insert("user_groups", &[("id", text(&test_id(id))), ("name", text(id))])
}

fn shared(id: &str, group_id: &str) -> Op {
    insert(SHARED, &[("id", text(&test_id(id))), ("group_id", text(&test_id(group_id))), ("title", text(id))])
}

/// A membership of `user` in `group_id` written with full authority.
fn member(id: &str, group_id: &str, user: &TestUser) -> Op {
    insert("group_members", &[("id", text(&test_id(id))), ("group_id", text(&test_id(group_id))), ("user", text(&user.id))])
}

/// A socket of `user` that has a subscription `s1` to `fbtest/shared`; with the ids of the rows of its snapshot.
async fn subscribed(auth: &TestAuth, user: &TestUser) -> (Client, Vec<String>) {
    subscribed_to(auth, user, SHARED).await
}

/// A socket of `user` that has a subscription `s1` to `collection`; with the ids of the rows of its snapshot.
async fn subscribed_to(auth: &TestAuth, user: &TestUser, collection: &str) -> (Client, Vec<String>) {
    let token = auth.sign_in(user).await.access_token;
    let (mut client, ready) = auth.socket(&token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": collection, "where": null})).await;
    let snapshot = client.answer_of("s1").await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    let ids = snapshot["rows"].as_array().expect("rows").iter().map(|row| row["id"].as_str().expect("an id").to_string()).collect();
    (client, ids)
}

/// A socket of a signed-in admin, with no subscription.
async fn admin_socket(auth: &TestAuth, admin: &TestUser) -> Client {
    let token = auth.sign_in(admin).await.access_token;
    let (client, ready) = auth.socket(&token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client
}

/// How many rows the table `table` has (a static name from the callers), read with full authority.
fn count(auth: &TestAuth, table: &str) -> i64 {
    let sql = match table {
        "shared" => "SELECT count(*) FROM fbtest_shared",
        "members" => "SELECT count(*) FROM group_members",
        "groups" => "SELECT count(*) FROM user_groups",
        other => panic!("count: unknown table {other}"),
    };
    auth.database().with_writer(|conn| conn.query_row(sql, [], |row| row.get(0))).expect("writer").expect("count")
}

/// The ids of the rows of the table `table` (a static name from the callers), sorted, read with full authority.
fn ids(auth: &TestAuth, table: &str) -> Vec<String> {
    let sql = match table {
        "shared" => "SELECT id FROM fbtest_shared ORDER BY id",
        "members" => "SELECT id FROM group_members ORDER BY id",
        other => panic!("ids: unknown table {other}"),
    };
    auth.database()
        .with_writer(|conn| conn.prepare(sql)?.query_map([], |row| row.get(0))?.collect::<Result<Vec<String>, _>>())
        .expect("writer")
        .expect("ids")
}

/// F1: a member of the group reads the row; a member of another group, and a user in no group, read nothing.
#[tokio::test]
async fn a_member_reads_the_rows_of_its_group() {
    let auth = server().await;
    let (alice, bob, carol) = (auth.make_user("member").await, auth.make_user("member").await, auth.make_user("member").await);
    seed(&auth, vec![group("team-a"), group("team-b"), shared("row-a", "team-a")]);
    seed(&auth, vec![member("m-alice", "team-a", &alice), member("m-bob", "team-b", &bob)]);

    let (_alice_socket, seen) = subscribed(&auth, &alice).await;
    assert_eq!(seen, [test_id("row-a")], "a member of the group reads its row");
    let (_bob_socket, seen) = subscribed(&auth, &bob).await;
    assert!(seen.is_empty(), "a member of another group reads nothing: {seen:?}");
    let (_carol_socket, seen) = subscribed(&auth, &carol).await;
    assert!(seen.is_empty(), "a user in no group reads nothing: {seen:?}");
}

/// F2: when a membership is removed, the subscription of the member gets a delete of the row; a new membership brings the
/// row back. The twin: the other member of the group sees no delete.
#[tokio::test]
async fn a_removed_member_loses_the_row() {
    let auth = server().await;
    let admin = auth.make_user("admin").await;
    let (alice, bob) = (auth.make_user("member").await, auth.make_user("member").await);
    seed(&auth, vec![group("team-a"), shared("row-a", "team-a")]);
    seed(&auth, vec![member("m-alice", "team-a", &alice), member("m-bob", "team-a", &bob)]);
    let (mut alice_socket, seen) = subscribed(&auth, &alice).await;
    assert_eq!(seen, [test_id("row-a")]);
    let (mut bob_socket, seen) = subscribed(&auth, &bob).await;
    assert_eq!(seen, [test_id("row-a")]);
    let mut boss = admin_socket(&auth, &admin).await;

    let removal = json!([{"op": "delete", "collection": "group_members", "id": test_id("m-alice")}]);
    let result = boss.write("w1", removal).await;
    assert_eq!(result["ok"], true, "{result}");
    let lost = alice_socket.next().await;
    assert_eq!((lost["t"].as_str(), lost["event"].as_str(), lost["sub"].as_str()), (Some("change"), Some("delete"), Some("s1")), "{lost}");
    assert_eq!(lost["id"], test_id("row-a"), "{lost}");
    assert_eq!(alice_socket.next().await["t"], "commit");
    // The twin: bob is still a member, so his next message is the commit alone.
    let commit = bob_socket.next().await;
    assert_eq!(commit["t"], "commit", "bob sees no change: {commit}");

    let again = json!([{"op": "insert", "collection": "group_members",
        "row": {"id": test_id("m-alice2"), "group_id": test_id("team-a"), "user": alice.id}}]);
    let result = boss.write("w2", again).await;
    assert_eq!(result["ok"], true, "{result}");
    let back = alice_socket.next().await;
    assert_eq!((back["t"].as_str(), back["event"].as_str()), (Some("change"), Some("insert")), "{back}");
    assert_eq!(back["row"]["id"], test_id("row-a"), "{back}");
}

/// F3: a delete of the group takes its `shared` rows and its members (cascade), and no row of another group.
#[tokio::test]
async fn a_deleted_group_takes_its_rows() {
    let auth = server().await;
    let admin = auth.make_user("admin").await;
    let (alice, bob) = (auth.make_user("member").await, auth.make_user("member").await);
    seed(&auth, vec![group("team-a"), group("team-b"), shared("row-a", "team-a"), shared("row-b", "team-b")]);
    seed(&auth, vec![member("m-alice", "team-a", &alice), member("m-bob", "team-b", &bob)]);
    let (mut alice_socket, seen) = subscribed(&auth, &alice).await;
    assert_eq!(seen, [test_id("row-a")]);
    let mut boss = admin_socket(&auth, &admin).await;
    assert_eq!((count(&auth, "groups"), count(&auth, "members"), count(&auth, "shared")), (2, 2, 2));

    let removal = json!([{"op": "delete", "collection": "user_groups", "id": test_id("team-a")}]);
    let result = boss.write("w1", removal).await;
    assert_eq!(result["ok"], true, "{result}");
    // The twin: the group of bob keeps its member and its row.
    assert_eq!((count(&auth, "groups"), count(&auth, "members"), count(&auth, "shared")), (1, 1, 1));
    assert_eq!(ids(&auth, "shared"), [test_id("row-b")], "only the row of the other group stays");
    assert_eq!(ids(&auth, "members"), [test_id("m-bob")], "only the member of the other group stays");
    let lost: Json = alice_socket.next().await;
    assert_eq!((lost["t"].as_str(), lost["event"].as_str(), lost["sub"].as_str()), (Some("change"), Some("delete"), Some("s1")), "{lost}");
    assert_eq!(lost["id"], test_id("row-a"), "{lost}");
}

/// The rule of `user_groups` through the sync socket (spec 8.6): a member's insert is `rule_denied` and a manager's insert
/// passes; a guest's snapshot is empty and a member's snapshot has the row.
#[tokio::test]
async fn the_socket_applies_the_rules_of_user_groups() {
    let auth = server().await;
    let (admin, member_user, guest) = (auth.make_user("admin").await, auth.make_user("member").await, auth.make_user("guest").await);
    seed(&auth, vec![group("team-a")]);

    let mut member_socket = admin_socket(&auth, &member_user).await;
    let denied = member_socket
        .write("w1", json!([{"op": "insert", "collection": "user_groups", "row": {"id": test_id("team-m"), "name": "team-m"}}]))
        .await;
    assert_eq!(denied["ok"], false, "{denied}");
    assert_eq!(denied["error"]["code"], "rule_denied", "{denied}");
    assert_eq!(count(&auth, "groups"), 1, "the refused insert changed nothing");

    let mut boss = admin_socket(&auth, &admin).await;
    let passed =
        boss.write("w2", json!([{"op": "insert", "collection": "user_groups", "row": {"id": test_id("team-b"), "name": "team-b"}}])).await;
    assert_eq!(passed["ok"], true, "{passed}");
    assert_eq!(count(&auth, "groups"), 2);

    let (_member_reads, seen) = subscribed_to(&auth, &member_user, "user_groups").await;
    assert_eq!(seen, [test_id("team-a"), test_id("team-b")], "a member reads the groups");
    let (_guest_reads, seen) = subscribed_to(&auth, &guest, "user_groups").await;
    assert!(seen.is_empty(), "a guest reads no group: {seen:?}");
}

/// `0005_docs.sql` is what the generator gives from the shape that the core migrations and the four first migrations of
/// `fbtest` make. Set `FERROBASE_BLESS=1` to write the file again.
#[test]
fn the_docs_migration_is_what_the_generator_gives() {
    let mut core = ferrobase::core_package::schema(&[]).expect("core schema");
    let fbtest = PackageName::parse("fbtest").expect("name");
    core.merge(ferrobase_data::Schema::from_compiled(&fbtest, DECL.schema.expect("schema")).expect("fbtest schema")).expect("merge");
    core.validate().expect("valid");
    let files = DECL.migrations.iter().take(4).map(|file| MigrationFile::new(file.name, file.sql)).collect();
    let mut conn = ferrobase_data::connection::open_in_memory().expect("database");
    let private_tables = Some(DECL.private_tables.iter().map(|table| (*table).to_string()).collect());
    let packages = vec![ferrobase::core_package::migrations(), PackageMigrations { package: fbtest.clone(), files, private_tables }];
    up(&mut conn, &packages).expect("the migrations run");
    let migration = generate(&read_shape(&conn).expect("shape"), &core, &fbtest, &Decisions::default()).expect("generate");
    let text = migration.map_or_default(|migration| render(&migration));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-pkg-fbtest/migrations/0005_docs.sql");
    if std::env::var_os("FERROBASE_BLESS").is_some() {
        std::fs::write(&path, &text).expect("write");
        return;
    }
    assert!(!text.is_empty(), "the generator gives a migration");
    assert_eq!(DECL.migrations[4].sql, text, "0005_docs.sql is not what the generator gives; run with FERROBASE_BLESS=1");
}

/// `0003_shared.sql` is what the generator gives from the shape that the core migrations and the two first migrations of
/// `fbtest` make. Set `FERROBASE_BLESS=1` to write the file again.
#[test]
fn the_shared_migration_is_what_the_generator_gives() {
    let mut core = ferrobase::core_package::schema(&[]).expect("core schema");
    let fbtest = PackageName::parse("fbtest").expect("name");
    core.merge(ferrobase_data::Schema::from_compiled(&fbtest, DECL.schema.expect("schema")).expect("fbtest schema")).expect("merge");
    core.validate().expect("valid");
    // `docs` is of `0005_docs.sql`, a later file.
    core.collections.remove(&ferrobase_data::CollectionName::parse("fbtest/docs").expect("name"));
    let files = |first: usize| -> Vec<MigrationFile> {
        DECL.migrations.iter().take(first).map(|file| MigrationFile::new(file.name, file.sql)).collect()
    };
    let mut conn = ferrobase_data::connection::open_in_memory().expect("database");
    let private_tables = Some(DECL.private_tables.iter().map(|table| (*table).to_string()).collect());
    let packages =
        vec![ferrobase::core_package::migrations(), PackageMigrations { package: fbtest.clone(), files: files(2), private_tables }];
    up(&mut conn, &packages).expect("the migrations run");
    let migration = generate(&read_shape(&conn).expect("shape"), &core, &fbtest, &Decisions::default()).expect("generate");
    let text = migration.map_or_default(|migration| render(&migration));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-pkg-fbtest/migrations/0003_shared.sql");
    if std::env::var_os("FERROBASE_BLESS").is_some() {
        std::fs::write(&path, &text).expect("write");
        return;
    }
    assert!(!text.is_empty(), "the generator gives a migration");
    assert_eq!(DECL.migrations[2].sql, text, "0003_shared.sql is not what the generator gives; run with FERROBASE_BLESS=1");
}
