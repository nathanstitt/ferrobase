//! The actor of an audit row on the auth paths (design `docs/specs/2026-12-22-audit-core-design.md`, section 4.3): a
//! write of an impersonation session records the target user, and the real actor stays in the mark of the same commit;
//! an op of the control socket records `cli`; the same op of a superuser (an admin op, `Actor::User`) records `system`.
//!
//! Test rules: no sleep, no time bound. The server's clock is a `TestClock`.
use ferrobase_auth::{
    control::{self, ControlRequest},
    ops,
    service::Actor,
    test_support::{SettingsPatch, TestAuth, TestUser},
};
use ferrobase_data::{CollectionName, Op, Row, Value as DataValue, test_id};
use serde_json::json;

/// `demo/notes` (a title) and `demo/owned` (an owner, a user: the row goes with its user, by the foreign key).
const SCHEMA: &str = r#"{"formatVersion":6,"collections":{
    "notes":{"fields":{"title":{"type":"text","required":true}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "owned":{"fields":{"owner":{"type":"relation","target":"users","onDelete":"cascade","required":true}},"indexes":[],
        "rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

fn patch() -> SettingsPatch {
    SettingsPatch::default().app_schema(SCHEMA).audit("demo/notes", &["title"]).audit("demo/owned", &["owner"])
}

/// One audit row: `_seq`, op, collection, record, actor kind, actor.
type Audited = (i64, String, String, String, String, Option<String>);

/// Each audit row, in commit order, then by record.
fn audited(auth: &TestAuth) -> Vec<Audited> {
    auth.database()
        .auth_read(|conn| {
            conn.prepare("SELECT _seq, op, collection, record, actor_kind, actor FROM audit ORDER BY _seq, record")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)))?
                .collect()
        })
        .expect("the audit rows")
}

/// AU1: a superuser impersonates a member and writes a note through the socket. The audit row names the target as the
/// user (as each other user sees the write), and `_impersonation_commits` keeps the real actor with the same commit
/// number.
#[tokio::test]
async fn an_impersonated_write_records_the_target_and_the_mark_keeps_the_actor() {
    let auth = TestAuth::start(patch()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let signed = auth.sign_in(&root).await;
    let reply = auth.http().with_bearer(&signed.access_token).post("/api/auth/impersonate", &json!({"user": target.id})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let token = reply.json()["accessToken"].as_str().expect("an access token").to_string();
    let (mut acting, ready) = auth.socket(&token).await;
    assert_eq!(ready["t"], "ready", "{ready}");

    let row = json!({"id": test_id("n1"), "title": "by the target"});
    let op = json!({"op": "insert", "collection": "demo/notes", "row": row});
    acting.send(json!({"t": "write", "id": "w1", "key": "0123456789abcdef", "ops": [op]})).await;
    let result = loop {
        let message = acting.next().await;
        if message["t"] == "writeResult" {
            break message;
        }
    };
    assert_eq!(result["ok"], true, "{result}");
    let seq = result["seq"].as_i64().expect("a seq");

    let expected: Vec<Audited> = vec![(seq, "create".into(), "demo/notes".into(), test_id("n1"), "user".into(), Some(target.id.clone()))];
    assert_eq!(audited(&auth), expected);
    let marks: Vec<(i64, String, String)> = auth
        .database()
        .auth_read(|conn| {
            conn.prepare("SELECT seq, actor, user FROM _impersonation_commits")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect()
        })
        .expect("the marks");
    assert_eq!(marks, [(seq, root.id.clone(), target.id.clone())], "the real actor stays in the mark of the same commit");
}

/// The insert of the row `short` of `demo/owned`, owned by `owner`.
fn owned(short: &str, owner: &TestUser) -> Op {
    let row: Row = [("id".to_string(), DataValue::Text(test_id(short))), ("owner".to_string(), DataValue::Text(owner.id.clone()))]
        .into_iter()
        .collect();
    Op::Insert { collection: CollectionName::parse("demo/owned").expect("an address"), row }
}

/// AU2: a change that the delete of a user makes in a package table, in the same transaction, has the actor kind of the
/// op. A delete keeps the `users` row (the state "deleted", spec 6a), so no foreign key acts; the trigger of this test
/// stands for such a change: it deletes the user's `demo/owned` row when the state "deleted" is set. Through the control
/// socket (`Actor::Cli`, `ferrobase auth delete-user`) the delete row is `cli`; the same op of a superuser
/// (`Actor::User`, the admin path) is `system`. Neither has an actor.
#[tokio::test]
async fn a_delete_of_the_control_socket_records_cli_and_of_a_superuser_records_system() {
    let auth = TestAuth::start(patch()).await;
    let (first, second) = (auth.make_user("member").await, auth.make_user("member").await);
    let root = auth.make_superuser().await;
    let signed = auth.sign_in(&root).await;
    let (database, ops) = (auth.database().clone(), vec![owned("o1", &first), owned("o2", &second)]);
    ferrobase_spawn::spawn_blocking(move || database.system_write(ops, |_| Ok(()))).await.expect("the write ends").expect("the rows");
    // In the auth scope: the guard refuses a trigger on `users` to each other writer.
    let database = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), |tx| {
            tx.execute_batch(
                "CREATE TRIGGER test_owned_go AFTER UPDATE OF deleted ON users WHEN NEW.deleted = 1 \
                 BEGIN DELETE FROM demo_owned WHERE owner = NEW.id; END",
            )
            .map_err(Into::into)
        })
    })
    .await
    .expect("the trigger ends")
    .expect("the trigger");

    let request: ControlRequest =
        serde_json::from_value(json!({"v": control::VERSION, "op": "user.delete", "args": {"user": first.id}})).expect("a request");
    let answer = control::dispatch(auth.auth(), &Actor::Cli { uid: control::own_uid() }, request).await;
    assert_eq!(answer["ok"], true, "{answer}");
    let superuser = Actor::User {
        id: root.id.clone().into(),
        session: signed.session.clone(),
        superuser: true,
        role: "member".into(),
        api_token: false,
    };
    let (service, id) = (auth.auth().clone(), second.id.clone());
    ferrobase_spawn::spawn_blocking(move || ops::user_delete(&service, &superuser, &id)).await.expect("the op ends").expect("the delete");

    let deletes: Vec<(String, String, Option<String>)> = audited(&auth)
        .into_iter()
        .filter(|(_, op, ..)| op == "delete")
        .map(|(_, _, _, record, kind, actor)| (record, kind, actor))
        .collect();
    assert_eq!(deletes, [(test_id("o1"), "cli".to_string(), None), (test_id("o2"), "system".to_string(), None)]);
}
