//! The `managers` readers of the audit log on a real test server (audit-read Task 1, ruling R-D1): a manager is exactly
//! what `is_manager` of auth accepts, a role in `auth.managerRoles` and in `auth.roles`. The test server gives the audit
//! set the roles of `manage::manager_roles`, as the loader of the app does.
//!
//! `demo/sealed` is read by no user (`{"_or": []}`) and is registered with `readers: managers`; `demo/plain` (also read
//! by no user) is registered with the default `rule`. `auth.roles` is `owner,admin,member`; `auth.managerRoles` is
//! `admin`. The settings refuse a manager role that is not in `auth.roles` (the start stops), so the case "in
//! `managerRoles`, not in `auth.roles`" cannot be set up; the nearest case is a user whose stored role `ghost` is in
//! neither list (a role that the settings dropped), and that user is not a manager.
//!
//! Test rules: no sleep, no time bound but the hang guard of a socket read. The server's clock is a `TestClock`.
use ferrobase_auth::Actor;
use ferrobase_auth::manage::manager_roles;
use ferrobase_auth::settings::AuthSettings;
use ferrobase_auth::test_support::{NewTestUser, SettingsPatch, TestAuth, TestUser};
use ferrobase_config::Layers;
use ferrobase_data::{
    AuditPage, AuditQuery, AuditReader, AuditReaders, AuditRegistration, Authority, CollectionName, Op, PackageName, Row,
    Value as DataValue, test_id,
};
use ferrobase_sync::test_support::Client;
use serde_json::{Value, json};

const SCHEMA: &str = r#"{"formatVersion":7,"collections":{
    "sealed":{"fields":{"title":{"type":"text","required":true}},"indexes":[],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}},
    "plain":{"fields":{"title":{"type":"text","required":true}},"indexes":[],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

fn registration(collection: &str, readers: AuditReaders) -> AuditRegistration {
    AuditRegistration {
        package: PackageName::parse("demo").expect("a package"),
        collection: collection.to_string(),
        fields: vec!["title".to_string()],
        redact: Vec::new(),
        parent: None,
        readers,
    }
}

async fn server() -> TestAuth {
    let patch = SettingsPatch::default()
        .set("auth.roles", "owner,admin,member")
        .set("auth.managerRoles", "admin")
        .app_schema(SCHEMA)
        .audit_registered(vec![registration("sealed", AuditReaders::Managers), registration("plain", AuditReaders::Rule)]);
    let auth = TestAuth::start(patch).await;
    let row = |id: &str| -> Row {
        [("id".to_string(), DataValue::Text(test_id(id))), ("title".to_string(), DataValue::Text(id.to_string()))].into_iter().collect()
    };
    let insert =
        |collection: &str, id: &str| Op::Insert { collection: CollectionName::parse(collection).expect("an address"), row: row(id) };
    auth.database().write_as(&Authority::Full, vec![insert("demo/sealed", "x1"), insert("demo/plain", "p1")]).expect("the rows");
    // The delete leaves the record and no parent: only the manager branch can give its rows.
    let gone = Op::Delete { collection: CollectionName::parse("demo/sealed").expect("an address"), id: test_id("x1").as_str().into() };
    auth.database().write_as(&Authority::Full, vec![gone]).expect("the delete");
    auth
}

/// A socket of `user`, signed in.
async fn socket(auth: &TestAuth, user: &TestUser) -> Client {
    let signed = auth.sign_in(user).await;
    let (client, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client
}

/// The (op, record) of the rows of the snapshot of a sub `id` on `audit` for `collection`, sorted.
async fn rows(client: &mut Client, id: &str, collection: &str) -> Vec<(String, String)> {
    client.send(json!({"t": "sub", "id": id, "collection": "audit", "where": {"collection": {"_eq": collection}}})).await;
    let snapshot = loop {
        let message = client.next().await;
        if message["t"] == "snapshot" && message["sub"] == id {
            break message;
        }
        assert!(!(message["t"] == "error" && message["id"] == id), "the sub is refused: {message}");
    };
    let text = |row: &Value, key: &str| row[key].as_str().unwrap_or_else(|| panic!("no {key}: {row}")).to_string();
    let mut out: Vec<(String, String)> =
        snapshot["rows"].as_array().expect("rows").iter().map(|row| (text(row, "op"), text(row, "record"))).collect();
    out.sort();
    out
}

fn of(op: &str, record: &str) -> (String, String) {
    (op.to_string(), test_id(record))
}

/// AM1: a manager (`admin`) reads the rows of a `managers` collection whose record is gone and has no parent; a
/// member reads none; `ghost` (a stored role that is not in `auth.roles`) is not a manager and reads none. Of a `rule`
/// collection the manager reads nothing.
#[tokio::test]
async fn a_manager_is_a_role_of_manager_roles_and_of_roles() {
    let auth = server().await;
    let (admin, member, ghost) = (auth.make_user("admin").await, auth.make_user("member").await, auth.make_user("ghost").await);
    let mut client = socket(&auth, &admin).await;
    assert_eq!(rows(&mut client, "s", "demo/sealed").await, [of("create", "x1"), of("delete", "x1")]);
    assert_eq!(rows(&mut client, "p", "demo/plain").await, Vec::new(), "a rule collection");
    let mut client = socket(&auth, &member).await;
    assert_eq!(rows(&mut client, "s", "demo/sealed").await, Vec::new(), "a member");
    let mut client = socket(&auth, &ghost).await;
    assert_eq!(rows(&mut client, "s", "demo/sealed").await, Vec::new(), "ghost is not in auth.roles");
}

/// A role that holds operator groups and is not a manager reads the operator events only, never the `managers` rows of
/// the record audit log.
#[tokio::test]
async fn a_role_with_operator_groups_is_not_a_manager() {
    let patch = SettingsPatch::default()
        .set("auth.roles", "owner,admin,member")
        .set("auth.managerRoles", "admin")
        .set("operator.permissions", r#"{"owner":["backups"]}"#)
        .app_schema(SCHEMA)
        .audit_registered(vec![registration("sealed", AuditReaders::Managers)]);
    let auth = TestAuth::start(patch).await;
    let owner = auth.make_user("owner").await;
    assert!(auth.auth().event_reader_of_user(&owner.id).is_ok(), "the role reads the auth event log");
    let query = AuditQuery { collections: vec![sealed()], ..AuditQuery::default() };
    assert_eq!(auth.database().audit_log_as(&owner.id, &query).expect_err("not a manager").code(), "forbidden");
}

/// The settings of `roles` and `managers`.
fn settings(roles: &str, managers: &str) -> Result<AuthSettings, String> {
    let flags = [("http.publicUrl", "https://app.example.test"), ("auth.roles", roles), ("auth.managerRoles", managers)];
    let flags = flags.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect();
    let layers = Layers { flags, flag_names: AuthSettings::flag_names(), ..Default::default() };
    AuthSettings::load(&layers, &AuthSettings::test_registry()).map_err(|error| error.message)
}

/// AM3: `manage::manager_roles` gives the manager roles in their order; the settings refuse a manager role that is not
/// in `auth.roles`, so `is_manager` and the bound roles of the audit rule never differ on such a role.
#[test]
fn the_manager_roles_are_the_roles_that_is_manager_accepts() {
    let loaded = settings("owner,admin,member", "admin,owner").expect("the settings");
    assert_eq!(manager_roles(&loaded), ["admin".to_string(), "owner".to_string()]);
    assert_eq!(manager_roles(&settings("owner,member", "").expect("the settings")), Vec::<String>::new());
    let error = settings("owner,admin,member", "admin,ghost").expect_err("a manager role that is not a role");
    assert!(error.contains("\"ghost\" is not one of auth.roles"), "{error}");
}

/// AM2: a role change of a manager closes its socket (4004, `session_changed`); the next socket has the new role and
/// reads none of the rows.
#[tokio::test]
async fn a_role_change_closes_the_socket_and_the_next_one_reads_by_the_new_role() {
    let auth = server().await;
    let admin = auth.make_user("admin").await;
    let mut client = socket(&auth, &admin).await;
    assert_eq!(rows(&mut client, "s", "demo/sealed").await.len(), 2);

    let change = Op::Update {
        collection: CollectionName::parse("users").expect("users"),
        id: admin.id.as_str().into(),
        set: [("role".to_string(), DataValue::Text("member".into()))].into_iter().collect(),
    };
    auth.database().write_as(&Authority::Full, vec![change]).expect("the role change");
    let code = loop {
        match client.next_or_close().await {
            Ok(_) => {}
            Err(code) => break code,
        }
    };
    assert_eq!(code, Some(4004));
    let mut client = socket(&auth, &admin).await;
    assert_eq!(rows(&mut client, "s", "demo/sealed").await, Vec::new());
}

/// The (op, collection, record) of each row of a page of the read API.
fn page_rows(page: &AuditPage) -> Vec<(String, Option<String>, Option<String>)> {
    page.rows.iter().map(|row| (row.op.clone(), row.collection.clone(), row.record.clone())).collect()
}

fn sealed() -> CollectionName {
    CollectionName::parse("demo/sealed").expect("an address")
}

fn plain() -> CollectionName {
    CollectionName::parse("demo/plain").expect("an address")
}

/// AM4: the read API (`Database::audit_log_as`) reads the reader of a user with the check that the auth service attaches,
/// the rule of `event_reader_of_user`: a superuser reads each row, a manager reads the rows of the `managers` collection
/// (also of the deleted record), and a member, `ghost`, a disabled manager, a deleted manager and an unknown id are
/// `forbidden`. A role change counts at the next read, with no new session.
#[tokio::test]
async fn the_read_api_reads_the_reader_of_a_user_from_its_row() {
    let auth = server().await;
    let root = auth.make_superuser().await;
    let (admin, member, ghost) = (auth.make_user("admin").await, auth.make_user("member").await, auth.make_user("ghost").await);
    let disabled = auth.make_user_with(NewTestUser { role: "admin".to_string(), disabled: true, ..NewTestUser::default() }).await;
    let deleted = auth.make_user("admin").await;
    let service = auth.auth().clone();
    let id = deleted.id.clone();
    ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_delete(&service, &Actor::Cli { uid: 0 }, &id))
        .await
        .expect("the op ends")
        .expect("the delete");
    auth.user_changes_settled().await;

    let db = auth.database();
    let query = AuditQuery { collections: vec![sealed(), plain()], ..AuditQuery::default() };
    let read = |id: &str| db.audit_log_as(id, &query);
    let sealed_rows = vec![
        ("delete".to_string(), Some("demo/sealed".to_string()), Some(test_id("x1"))),
        ("create".to_string(), Some("demo/sealed".to_string()), Some(test_id("x1"))),
    ];
    let all = db.audit_log(AuditReader::All, &query).expect("all");
    assert!(page_rows(&all).contains(&("create".to_string(), Some("demo/plain".to_string()), Some(test_id("p1")))));
    assert_eq!(read(&root.id).expect("a superuser"), all);
    assert_eq!(page_rows(&read(&admin.id).expect("a manager")), sealed_rows);
    for (name, id) in [
        ("a member", member.id.as_str()),
        ("ghost", ghost.id.as_str()),
        ("a disabled manager", disabled.id.as_str()),
        ("a deleted manager", deleted.id.as_str()),
        ("no row", "nobody"),
    ] {
        assert_eq!(read(id).expect_err(name).code(), "forbidden", "{name}");
    }

    let role = |id: &str, role: &str| Op::Update {
        collection: CollectionName::parse("users").expect("users"),
        id: id.into(),
        set: [("role".to_string(), DataValue::Text(role.into()))].into_iter().collect(),
    };
    db.write_as(&Authority::Full, vec![role(&admin.id, "member"), role(&member.id, "admin")]).expect("the role changes");
    assert_eq!(read(&admin.id).expect_err("no longer a manager").code(), "forbidden");
    assert_eq!(page_rows(&read(&member.id).expect("now a manager")), sealed_rows);
}
