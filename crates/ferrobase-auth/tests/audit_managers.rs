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
use ferrobase_auth::manage::manager_roles;
use ferrobase_auth::settings::AuthSettings;
use ferrobase_auth::test_support::{SettingsPatch, TestAuth, TestUser};
use ferrobase_config::Layers;
use ferrobase_data::{AuditReaders, AuditRegistration, Authority, CollectionName, Op, PackageName, Row, Value as DataValue, test_id};
use ferrobase_sync::test_support::Client;
use serde_json::{Value, json};

const SCHEMA: &str = r#"{"formatVersion":6,"collections":{
    "sealed":{"fields":{"title":{"type":"text","required":true}},"indexes":[],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}},
    "plain":{"fields":{"title":{"type":"text","required":true}},"indexes":[],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

fn registration(collection: &str, readers: AuditReaders) -> AuditRegistration {
    AuditRegistration {
        package: PackageName::parse("demo").expect("a package"),
        collection: collection.to_string(),
        fields: vec!["title".to_string()],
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
