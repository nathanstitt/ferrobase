//! The operator ops of API tokens (remote-cli Task 10, rulings 18 and 19): `api_token.create`, `api_token.list` and
//! `api_token.revoke` are for the actor `cli` only, and the event of a new token has that actor and no session.
use ferrobase_auth::{
    Actor, Caller,
    api_tokens::{CliNewToken, NewApiToken},
    ops,
    test_support::{SettingsPatch, TestAuth, TestUser},
};
use ferrobase_data::UserId;
use ferrobase_sync::auth::SessionKind;
use serde_json::json;

/// The actor of the socket and of the direct path.
const CLI: Actor = Actor::Cli { uid: 0 };

/// A new token of 30 days with the scope `read`.
fn read_token() -> CliNewToken {
    CliNewToken { name: "a script".into(), scopes: vec!["read".into()], expires_in_days: 30 }
}

/// The error code of a result; `None` when it passed (the value, which can hold a token text, is not shown).
fn code<T>(result: ferrobase_auth::AuthResult<T>) -> Option<&'static str> {
    result.err().map(|error| error.code)
}

/// A signed-in superuser as an actor: the strongest user actor, which the ops refuse too.
async fn user_actor(auth: &TestAuth, user: &TestUser) -> Actor {
    let signed = auth.sign_in(user).await;
    Actor::User { id: UserId::from(user.id.clone()), session: signed.session, superuser: true, role: "member".into(), api_token: false }
}

/// A4 `only_the_cli`: each op refuses a user actor with `not_allowed` and writes nothing; the twin with the actor `cli`
/// passes.
#[tokio::test]
async fn only_the_cli() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let admin = auth.make_superuser().await;
    let member = auth.make_user("member").await;
    let actor = user_actor(&auth, &admin).await;

    let member_id = UserId::from(member.id.clone());
    assert_eq!(code(auth.auth().api_token_create_by(&actor, &member_id, read_token())), Some("not_allowed"), "create_by");
    // The op checks the actor before it reads the user: an unknown user is `not_allowed` too, not `not_found`.
    let unknown = ops::api_token_create(auth.auth(), &actor, "nobody@example.test", read_token());
    assert_eq!(code(unknown), Some("not_allowed"), "create of an unknown user");
    assert_eq!(code(ops::api_token_create(auth.auth(), &actor, &member.id, read_token())), Some("not_allowed"), "create");
    assert_eq!(code(ops::api_token_list(auth.auth(), &actor, &member.id)), Some("not_allowed"), "list");
    assert_eq!(code(ops::api_token_revoke(auth.auth(), &actor, &member.id, None)), Some("not_allowed"), "revoke");
    let listed = ops::api_token_list(auth.auth(), &CLI, &member.id).expect("the list of the cli");
    assert!(listed.is_empty(), "the refused create wrote no token");

    let made = ops::api_token_create(auth.auth(), &CLI, &member.id, read_token()).expect("the cli makes a token");
    let listed = ops::api_token_list(auth.auth(), &CLI, &member.id).expect("the list of the cli");
    assert_eq!(listed.iter().map(|view| view.id.as_str()).collect::<Vec<_>>(), [made.id.as_str()], "the cli lists it");
    assert_eq!(code(ops::api_token_revoke(auth.auth(), &actor, &member.id, Some(&made.id))), Some("not_allowed"), "revoke of one");
    assert_eq!(ops::api_token_list(auth.auth(), &CLI, &member.id).expect("the list").len(), 1, "the refused revoke kept it");
    assert_eq!(ops::api_token_revoke(auth.auth(), &CLI, &member.id, Some(&made.id)).expect("the cli revokes"), 1);
    assert!(ops::api_token_list(auth.auth(), &CLI, &member.id).expect("the list").is_empty(), "revoked");
}

/// The count of the token rows of the user `id`.
fn token_rows(auth: &TestAuth, id: &str) -> i64 {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _api_tokens WHERE user = ?1", [id], |row| row.get(0)))
        .expect("the count")
}

/// A target user that does not exist gets `not_found` and no row, on the operator path (`api_token_create_by`) and on
/// R30 (`api_token_create` of a caller whose user is gone, as in a race with a delete); the twin with a user passes.
#[tokio::test]
async fn a_missing_user_gets_no_token() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let gone = "nouser000000";
    let made = auth.auth().api_token_create_by(&CLI, &UserId::from(gone.to_string()), read_token());
    assert_eq!(code(made), Some("not_found"), "the operator path");
    let caller = Caller { user: UserId::from(gone.to_string()), session: "a session".into(), kind: SessionKind::User, scopes: None };
    let args = NewApiToken { name: "a script".into(), scopes: vec!["read".into()], expires_in_days: Some(Some(30)) };
    assert_eq!(code(auth.auth().api_token_create(&caller, args)), Some("not_found"), "R30");
    assert_eq!(token_rows(&auth, gone), 0, "no row");
    let member = auth.make_user("member").await;
    let made = auth.auth().api_token_create_by(&CLI, &UserId::from(member.id.clone()), read_token());
    assert_eq!(code(made), None, "the twin");
    assert_eq!(token_rows(&auth, &member.id), 1, "the twin has its row");
}

/// The ops of the socket: `api_token.create` answers the token one time, with the event `api_token.created` of the
/// actor `cli`, its uid and no session; the life is required and is 1 to 180 days; `api_token.list` holds no secret.
#[tokio::test]
async fn the_ops_of_the_socket() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    let create = |days: serde_json::Value| json!({"v": 1, "op": "api_token.create", "args": {"user": member.email, "scopes": ["read"], "expiresInDays": days}});
    let answer = auth.control(&create(json!(30))).await;
    assert_eq!(answer["ok"], true, "{}", answer["error"]);
    let id = answer["result"]["id"].as_str().expect("an id").to_string();
    assert_eq!(answer["result"]["name"], "ferrobase auth api-token create", "the default name");
    let token = answer["result"]["token"].as_str().expect("the token text").to_string();
    let event = auth.events().into_iter().rev().find(|event| event.event == "api_token.created").expect("api_token.created");
    assert_eq!(event.user.as_deref(), Some(member.id.as_str()));
    assert_eq!(event.actor.as_deref(), Some("cli"));
    assert_eq!(event.session, None, "the operator has no session");
    assert_eq!(event.api_token.as_deref(), Some(id.as_str()));
    assert!(event.detail["uid"].is_u64(), "the uid of the operator: {}", event.detail);
    assert!(!event.detail.to_string().contains(&token), "no token text in the event");

    for days in [json!(0), json!(181), json!(null)] {
        let answer = auth.control(&create(days.clone())).await;
        assert_eq!(answer["error"]["code"], "invalid_request", "{days}");
    }
    let missing = json!({"v": 1, "op": "api_token.create", "args": {"user": member.email, "scopes": ["read"]}});
    assert_eq!(auth.control(&missing).await["error"]["code"], "invalid_request", "no life");
    assert_eq!(auth.control(&create(json!(180))).await["ok"], true, "180 days pass");

    let listed = auth.control(&json!({"v": 1, "op": "api_token.list", "args": {"user": member.email}})).await;
    let rows = listed["result"]["tokens"].as_array().expect("tokens");
    assert_eq!(rows.len(), 2, "{listed}");
    for row in rows {
        let mut keys: Vec<&str> = row.as_object().map(|row| row.keys().map(String::as_str).collect()).unwrap_or_default();
        keys.sort_unstable();
        assert_eq!(keys, ["createdAt", "expiresAt", "id", "lastUsedAt", "name", "scopes"], "no secret in a view");
    }
    let revoked = auth.control(&json!({"v": 1, "op": "api_token.revoke", "args": {"user": member.email}})).await;
    assert_eq!(revoked["result"], json!({"revoked": 2}), "{revoked}");
}
