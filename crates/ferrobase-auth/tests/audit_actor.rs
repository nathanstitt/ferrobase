//! The actor of an audit row on the auth paths (design `docs/specs/2026-12-22-audit-core-design.md`, section 4.3): a
//! write of an impersonation session records the target user, and the real actor stays in the mark of the same commit;
//! an op of the control socket records `cli`; the same op through an admin route records the signed-in superuser (kind
//! `user`), and outside the routes (`Actor::User` with no signed-in caller) `system`; a user delete of server code
//! records the user of the route, and a self-delete the leaver; the delete of a user changes no audit row of that user.
//!
//! Test rules: no sleep, no time bound. The server's clock is a `TestClock`.
use ferrobase_auth::{
    Caller,
    control::{self, ControlRequest},
    ops::{self, DeleteRequest},
    service::Actor,
    test_support::{SettingsPatch, TestAuth, TestUser},
};
use ferrobase_data::{CollectionName, Op, Row, UserId, Value as DataValue, test_id};
use ferrobase_sync::auth::SessionKind;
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
/// socket (`Actor::Cli`, `ferrobase auth delete-user`) the delete row is `cli` with no actor; through R44 of a signed-in
/// superuser it is `user` with the superuser's id (plan small-fixes-6, Task 3); the op of a superuser outside the admin
/// routes (`ops::user_delete`, no signed-in caller) is `system` with no actor.
#[tokio::test]
async fn a_delete_of_the_control_socket_records_cli_and_of_an_admin_route_records_the_superuser() {
    let auth = TestAuth::start(patch()).await;
    let (first, second) = (auth.make_user("member").await, auth.make_user("member").await);
    let root = auth.make_superuser().await;
    let signed = auth.sign_in(&root).await;
    owned_rows_go_with_their_user(&auth, vec![owned("o1", &first), owned("o2", &second)]).await;

    let request: ControlRequest =
        serde_json::from_value(json!({"v": control::VERSION, "op": "user.delete", "args": {"user": first.id}})).expect("a request");
    let answer = control::dispatch(auth.auth(), &Actor::Cli { uid: control::own_uid() }, request).await;
    assert_eq!(answer["ok"], true, "{answer}");
    let path = format!("/api/auth/admin/users/{}", second.id);
    let reply = auth.http().with_bearer(&signed.access_token).send("DELETE", &path, Some("application/json"), Vec::new()).await;
    // R44 answers the counts of the offboard (plan offboard, D4).
    assert_eq!(reply.status, 200, "{reply:?}");
    // The same op of a superuser outside the admin routes (`Actor::User`, no signed-in caller) has no user: `system`.
    let third = auth.make_user("member").await;
    let (database, ops) = (auth.database().clone(), vec![owned("o3", &third)]);
    ferrobase_spawn::spawn_blocking(move || database.system_write(ops, |_| Ok(()))).await.expect("the write ends").expect("the row");
    let superuser = Actor::User {
        id: root.id.clone().into(),
        session: signed.session.clone(),
        superuser: true,
        role: "member".into(),
        api_token: false,
    };
    let (service, id) = (auth.auth().clone(), third.id.clone());
    ferrobase_spawn::spawn_blocking(move || ops::user_delete(&service, &superuser, &id)).await.expect("the op ends").expect("the delete");

    let want: std::collections::BTreeSet<(String, String, Option<String>)> = [
        (test_id("o1"), "cli".to_string(), None),
        (test_id("o2"), "user".to_string(), Some(root.id.clone())),
        (test_id("o3"), "system".to_string(), None),
    ]
    .into();
    assert_eq!(deletes(&auth).into_iter().collect::<std::collections::BTreeSet<_>>(), want);
}

/// The `(record, actor kind, actor)` of each audit row of a delete.
fn deletes(auth: &TestAuth) -> Vec<(String, String, Option<String>)> {
    audited(auth).into_iter().filter(|(_, op, ..)| op == "delete").map(|(_, _, _, record, kind, actor)| (record, kind, actor)).collect()
}

/// AU3: a user delete that a user starts names that user. Server code deletes as the user of its route: the rows record
/// that user (named, so the commit checks it). A self-delete records the leaver. The trigger of AU2 stands for a change of
/// the delete in a package table.
#[tokio::test]
async fn a_delete_of_server_code_records_the_route_user_and_a_self_delete_records_the_leaver() {
    let roles =
        patch().set("auth.roles", "owner,admin,member,guest").set("auth.managerRoles", "owner,admin").set("auth.firstRole", "owner");
    let auth = TestAuth::start(roles).await;
    let owner = auth.make_user("owner").await;
    let (target, leaver) = (auth.make_user("member").await, auth.make_user("member").await);
    owned_rows_go_with_their_user(&auth, vec![owned("o1", &target), owned("o2", &leaver)]).await;
    let caller = |user: &TestUser, session| Caller { user: UserId::from(user.id.clone()), session, kind: SessionKind::User, scopes: None };

    let route_user = caller(&owner, auth.sign_in(&owner).await.session);
    let (service, id) = (auth.auth().clone(), target.id.clone());
    ferrobase_spawn::spawn_blocking(move || {
        ops::user_delete_as_server(&service, Some(&route_user), "fbtest", &id, &DeleteRequest::default())
    })
    .await
    .expect("the op ends")
    .expect("the delete of server code");
    // A sign-in is a fresh proof: the self-delete needs no step-up after it.
    let own = caller(&leaver, auth.sign_in(&leaver).await.session);
    let service = auth.auth().clone();
    ferrobase_spawn::spawn_blocking(move || ops::account_delete(&service, &own, &DeleteRequest::default(), &Default::default()))
        .await
        .expect("the op ends")
        .expect("the self-delete");

    let expected =
        [(test_id("o1"), "user".to_string(), Some(owner.id.clone())), (test_id("o2"), "user".to_string(), Some(leaver.id.clone()))];
    assert_eq!(deletes(&auth), expected);
}

/// Writes `rows` of `demo/owned`, and a trigger that deletes the `demo/owned` rows of a user when the state "deleted" is
/// set (AU2).
async fn owned_rows_go_with_their_user(auth: &TestAuth, rows: Vec<Op>) {
    let database = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || database.system_write(rows, |_| Ok(()))).await.expect("the write ends").expect("the rows");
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
}

/// Each column of each audit row, in commit order: a change of any of them shows.
type FullRow = (String, i64, i64, i64, String, String, String, Option<String>, String, Option<String>, String);

fn full_rows(auth: &TestAuth) -> Vec<FullRow> {
    auth.database()
        .auth_read(|conn| {
            conn.prepare(
                "SELECT id, _seq, _version, at, op, collection, record, parent, actor_kind, actor, changes FROM audit ORDER BY _seq, id",
            )?
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ))
            })?
            .collect()
        })
        .expect("the audit rows")
}

/// AU3 (plan Task 9): alice updates a note, then a superuser deletes alice. The delete is the state "deleted" (spec 6a):
/// it changes no audit row, so each row of alice keeps `actor = alice` and `actor_kind = user`, and the `users` row of
/// alice stays with its name, so a client can show who wrote. (A deleted user cannot be the actor of a later write:
/// `data/tests/audit.rs`.)
#[tokio::test]
async fn the_delete_of_a_user_keeps_the_actor_of_the_audit_rows() {
    let auth = TestAuth::start(patch()).await;
    let alice = auth.make_user("member").await;
    let root = auth.make_superuser().await;
    let set: Row = [("name".to_string(), DataValue::Text("Alice".into()))].into_iter().collect();
    let named = Op::Update { collection: CollectionName::parse("users").expect("an address"), id: alice.id.clone().into(), set };
    let database = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || database.system_write(vec![named], |_| Ok(())))
        .await
        .expect("the write ends")
        .expect("the name");
    let signed = auth.sign_in(&alice).await;
    let (mut client, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let insert = json!({"op": "insert", "collection": "demo/notes", "row": {"id": test_id("n1"), "title": "one"}});
    let update = json!({"op": "update", "collection": "demo/notes", "id": test_id("n1"), "set": {"title": "two"}});
    for (id, op) in [("w1", insert), ("w2", update)] {
        let result = client.write(id, json!([op])).await;
        assert_eq!(result["ok"], true, "{result}");
    }
    drop(client);
    let before = full_rows(&auth);
    let actors: Vec<(String, String, Option<String>)> =
        before.iter().map(|(_, _, _, _, op, _, _, _, kind, actor, _)| (op.clone(), kind.clone(), actor.clone())).collect();
    let by_alice = |op: &str| (op.to_string(), "user".to_string(), Some(alice.id.clone()));
    assert_eq!(actors, [by_alice("create"), by_alice("update")], "alice wrote both rows");
    let user_row = |auth: &TestAuth, id: String| -> Option<(String, bool)> {
        auth.database()
            .auth_read(move |conn| {
                use rusqlite::OptionalExtension as _;
                conn.query_row("SELECT name, deleted FROM users WHERE id = ?1", [&id], |r| Ok((r.get(0)?, r.get(1)?))).optional()
            })
            .expect("the read of users")
    };
    assert_eq!(user_row(&auth, alice.id.clone()), Some(("Alice".to_string(), false)), "alice is not deleted yet");

    let superuser = Actor::User {
        id: root.id.clone().into(),
        session: auth.sign_in(&root).await.session,
        superuser: true,
        role: "member".into(),
        api_token: false,
    };
    let (service, id) = (auth.auth().clone(), alice.id.clone());
    ferrobase_spawn::spawn_blocking(move || ops::user_delete(&service, &superuser, &id)).await.expect("the op ends").expect("the delete");

    assert_eq!(full_rows(&auth), before, "the delete of alice changes no audit row and adds none");
    assert_eq!(
        user_row(&auth, alice.id.clone()),
        Some(("Alice".to_string(), true)),
        "the users row of alice stays, deleted, with its name"
    );
}
