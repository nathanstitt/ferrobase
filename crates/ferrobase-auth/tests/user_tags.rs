//! The tag of a user (G147): a random text that a client keys its kept writes by. Only the answers of the user's own
//! sessions and the `ready` of their sockets carry it; no read of a user by another user does.
use ferrobase_auth::{
    package_sessions::Proof,
    test_support::{SettingsPatch, TestAuth},
};
use serde_json::{Value, json};

fn tag_of(answer: &Value) -> String {
    let tag = answer["userTag"].as_str().unwrap_or_else(|| panic!("no userTag: {answer}")).to_string();
    assert!(tag.len() == 32 && tag.bytes().all(|b| b.is_ascii_hexdigit()), "128 bits in hex: {tag}");
    tag
}

fn stored_tags(auth: &TestAuth, user: &str) -> i64 {
    let user = user.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _user_tags WHERE user = ?1", [user], |row| row.get(0)))
        .expect("the tags")
}

#[tokio::test]
async fn the_session_answers_and_ready_carry_the_tag_of_their_own_user() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let other = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let tag = tag_of(&signed.body);
    assert_eq!(tag_of(&auth.sign_in(&user).await.body), tag, "one tag over the sign-ins");
    assert_ne!(tag_of(&auth.sign_in(&other).await.body), tag, "each user has its own tag");
    assert!(!tag.contains(&user.id.to_ascii_lowercase()));

    let refreshed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(tag_of(&refreshed.json()), tag, "a refresh");
    // The second use of the token in its grace time gives the stored pair, with the tag.
    let replay = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(tag_of(&replay.json()), tag, "a replay");
    let package = auth.package_session(&user, "cal", "a demo", Proof::Email).await;
    assert_eq!(tag_of(&serde_json::to_value(&package).expect("json")), tag, "a package session");

    let (_socket, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(tag_of(&ready), tag);
    let (_script, ready) = auth.socket(&auth.api_token(&user, &["read"]).await).await;
    assert_eq!(tag_of(&ready), tag, "an API token of the user");
}

#[tokio::test]
async fn no_other_user_gets_the_tag() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let tag = tag_of(&auth.sign_in(&user).await.body);
    let root = auth.make_superuser().await;
    let admin = auth.sign_in(&root).await;
    let list = auth.http().with_bearer(&admin.access_token).get("/api/auth/admin/users").await;
    assert_eq!(list.status, 200, "{list:?}");
    let text = String::from_utf8_lossy(&list.body).into_owned();
    assert!(text.contains(&user.id), "the positive control: {text}");
    assert!(!text.contains(&tag), "{text}");

    // The answer that starts an impersonation goes to the actor.
    let started = auth.http().with_bearer(&admin.access_token).post("/api/auth/impersonate", &json!({"user": user.id})).await;
    assert_eq!(started.status, 200, "{started:?}");
    let answer = started.json();
    assert_eq!((answer["user"]["id"].as_str(), answer.get("userTag")), (Some(user.id.as_str()), None), "{answer}");
    assert!(!answer.to_string().contains(&tag), "{answer}");

    // An impersonation connection is held by the actor, not by its user.
    let impersonation = auth.impersonation_session(&user, &root).await;
    let (_socket, ready) = auth.socket(&impersonation.access_token).await;
    assert_eq!((ready["t"].as_str(), &ready["userTag"]), (Some("ready"), &Value::Null), "{ready}");
}

#[tokio::test]
async fn the_tag_goes_with_the_account() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    assert_eq!(stored_tags(&auth, &user.id), 1);
    let http = auth.http().with_bearer(&signed.access_token);
    let reply = http.send("DELETE", "/api/auth/me", Some("application/json"), b"{}".to_vec()).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(stored_tags(&auth, &user.id), 0);
}
