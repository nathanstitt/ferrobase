//! A role that a user gets (made, invited, changed) is one of `auth.roles`: a name with the right form that no setting
//! lists is `invalid_role`, on each path (the control socket for the CLI, and the admin routes of the API).
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use serde_json::{Value, json};

fn error_code(answer: &Value) -> String {
    answer["error"]["code"].as_str().map_or_else(|| format!("no error: {answer}"), str::to_string)
}

/// The CLI: `user.create` (with a password and with an invite) and `user.set_role`. The roles that the settings list pass.
#[tokio::test]
async fn the_control_ops_refuse_a_role_that_is_not_in_auth_roles() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.roles", "admin,member")).await;
    let op = |name: &str, args: Value| json!({"v": 1, "op": name, "args": args});
    let password = "a long password for the role test";
    let ghost = auth.control(&op("user.create", json!({"email": "g1@example.test", "role": "ghost", "password": password}))).await;
    assert_eq!(error_code(&ghost), "invalid_role", "{ghost}");
    let ghost = auth.control(&op("user.create", json!({"email": "g2@example.test", "role": "ghost", "invite": true}))).await;
    assert_eq!(error_code(&ghost), "invalid_role", "{ghost}");

    let made = auth.control(&op("user.create", json!({"email": "ok@example.test", "role": "admin", "password": password}))).await;
    let id = made["result"]["user"]["id"].as_str().unwrap_or_else(|| panic!("no user: {made}")).to_string();
    let ghost = auth.control(&op("user.set_role", json!({"user": id, "role": "ghost"}))).await;
    assert_eq!(error_code(&ghost), "invalid_role", "{ghost}");
    let kept = auth.control(&op("user.set_role", json!({"user": id, "role": "member"}))).await;
    assert_eq!(kept["result"]["user"]["role"], "member", "{kept}");
}

/// The API: R40 (a new user with an invite) and R43 (a change of role), by a superuser.
#[tokio::test]
async fn the_admin_routes_refuse_a_role_that_is_not_in_auth_roles() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.roles", "admin,member")).await;
    let boss = auth.make_superuser().await;
    let bearer = auth.sign_in(&boss).await.access_token;
    let http = auth.http().with_bearer(&bearer);
    let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let ghost = http.post("/api/auth/admin/users", &json!({"id": id, "email": "g3@example.test", "role": "ghost"})).await;
    assert_eq!((ghost.status, error_code(&ghost.json())), (422, "invalid_role".to_string()), "{ghost:?}");
    let made = http.post("/api/auth/admin/users", &json!({"id": id, "email": "g3@example.test", "role": "member"})).await;
    assert_eq!(made.status, 200, "{made:?}");
    let body = json!({"role": "ghost"}).to_string().into_bytes();
    let ghost = http.send("PATCH", &format!("/api/auth/admin/users/{id}"), Some("application/json"), body).await;
    assert_eq!((ghost.status, error_code(&ghost.json())), (422, "invalid_role".to_string()), "{ghost:?}");
}
