//! App passwords (plan dav-1a, Task 1; the spec of the DAV package, section 8.1): the one create call R54, the text and
//! its normal form, the secret row of `_api_tokens`, the core collection `app_passwords` (its rules and its sync), and
//! the API token code that reads only rows of the kind `personal`. No test waits on real time: the server's clock is a
//! `TestClock`, and a socket test waits on a frame.
use std::time::Duration;

use ferrobase_auth::{
    Actor, Caller,
    app_passwords::{ALPHABET, CreatedAppPassword, MAX_LIVE, TEXT_CHARS, normal_text},
    invite::InviteArgs,
    secrets::MacLabel,
    test_support::{NewTestUser, Reply, SettingsPatch, Signed, TestAuth, TestUser},
};
use ferrobase_data::{CollectionName, Op, UserId, WriteError};
use ferrobase_sync::{
    auth::{AuthRefusal, Scopes, SessionKind},
    test_support::Client,
};
use rusqlite::OptionalExtension as _;
use serde_json::{Value, json};

/// The status and the error code of `reply` (an empty code for an answer with none).
fn answer(reply: &Reply) -> (u16, String) {
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    (reply.status, body["error"]["code"].as_str().unwrap_or_default().to_string())
}

/// R54 with the access token `access`.
async fn create(auth: &TestAuth, access: &str, body: &Value) -> Reply {
    auth.http().with_bearer(access).post("/api/auth/app-passwords", body).await
}

/// The body of an R54 answer of 200.
fn made(reply: &Reply) -> Value {
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()
}

/// The id of an R54 answer of 200.
fn id_of(reply: &Reply) -> String {
    // The body of a 200 holds the text: the message gives no part of it.
    made(reply)["id"].as_str().unwrap_or_else(|| panic!("the answer of 200 has no id")).to_string()
}

/// A member and a new session of it.
async fn member(auth: &TestAuth) -> (TestUser, Signed) {
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    (user, signed)
}

/// The secret row of `id` in `_api_tokens`: kind, hash, user, name, scopes, `expires_at`, `revoked_at`.
type SecretRow = (String, Vec<u8>, String, String, String, Option<i64>, Option<i64>);

fn secret_row(auth: &TestAuth, id: &str) -> Option<SecretRow> {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row("SELECT kind, hash, user, name, scopes, expires_at, revoked_at FROM _api_tokens WHERE id = ?1", [id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
            })
            .optional()
        })
        .expect("the read")
}

/// The count of rows of `app_passwords` of `user`.
fn rows_of(auth: &TestAuth, user: &str) -> i64 {
    let user = user.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM app_passwords WHERE user = ?1", [user], |row| row.get(0)))
        .expect("the count")
}

/// A delete of the row `id` of `app_passwords` with full authority.
async fn delete_row(auth: &TestAuth, id: &str) {
    let op = Op::Delete { collection: CollectionName::parse("app_passwords").expect("name"), id: id.to_string().into() };
    let database = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || database.system_write(vec![op], |_| Ok::<(), WriteError>(())))
        .await
        .expect("the write ends")
        .expect("the delete");
}

/// A socket of `access`, subscribed (`s1`) to `app_passwords`: the client and the snapshot.
async fn subscribed(auth: &TestAuth, access: &str) -> (Client, Value) {
    let (mut client, ready) = auth.socket(access).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "app_passwords", "where": null})).await;
    let snapshot = client.next().await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    (client, snapshot)
}

/// The `writeResult` of one op `op` on `client`.
async fn write(client: &mut Client, id: &str, op: Value) -> Value {
    client.send(json!({"t": "write", "id": id, "key": format!("{id:0>16}"), "ops": [op]})).await;
    loop {
        let message = client.next().await;
        if message["t"] == "writeResult" {
            return message;
        }
    }
}

/// The field names of a row of `app_passwords` as a client sees it.
const FIELDS: [&str; 7] = ["id", "user", "name", "scopes", "created", "last_used", "_version"];

/// The keys of the JSON object `row`, sorted.
fn keys(row: &Value) -> Vec<String> {
    let mut keys: Vec<String> = row.as_object().unwrap_or_else(|| panic!("a row is not an object")).keys().cloned().collect();
    keys.sort();
    keys
}

fn sorted_fields() -> Vec<String> {
    let mut fields: Vec<String> = FIELDS.iter().map(ToString::to_string).collect();
    fields.sort();
    fields
}

/// A1: R54 gives a text of 5 groups of 4 characters of the alphabet; the secret row holds the keyed hash of the normal
/// form (not the text) with the id of the collection row; the collection row holds no part of the secret.
#[tokio::test]
async fn a_new_app_password_has_the_spec_form() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, signed) = member(&auth).await;
    let body = made(&create(&auth, &signed.access_token, &json!({"name": "My phone"})).await);
    let password = body["password"].as_str().expect("a password").to_string();
    // A failure message gives the shape of the text, never the text (a secret).
    let groups: Vec<&str> = password.split('-').collect();
    let lengths: Vec<usize> = groups.iter().map(|group| group.len()).collect();
    assert_eq!(lengths, [4, 4, 4, 4, 4], "the lengths of the groups");
    let outside = password.bytes().filter(|byte| *byte != b'-' && !ALPHABET.contains(byte)).count();
    assert_eq!(outside, 0, "characters that are not in the alphabet");
    assert_eq!(body["scopes"], json!(["dav", "mail"]), "the default is each protocol");
    assert_eq!(body["name"], "My phone");
    assert_eq!(body["created"].as_i64(), Some(ferrobase_data::Clock::now_ms(auth.clock())));
    let id = body["id"].as_str().expect("an id").to_string();
    assert!(ferrobase_data::is_ulid(&id), "{id}");

    let (kind, hash, owner, name, scopes, expires_at, revoked_at) = secret_row(&auth, &id).expect("the secret row has the id of the row");
    assert_eq!(kind, "app_password");
    assert_eq!((owner.as_str(), name.as_str(), scopes.as_str()), (user.id.as_str(), "My phone", "dav mail"));
    assert_eq!((expires_at, revoked_at), (None, None));
    assert_eq!(hash.len(), 32);
    let normal = normal_text(&password).expect("the text has the normal form");
    assert_eq!(normal.len(), TEXT_CHARS);
    assert!(hash.as_slice() != password.as_bytes(), "the hash is the text");
    assert!(hash.as_slice() != normal.as_bytes(), "the hash is the normal form");
    let expected = auth.auth().master().mac_key(MacLabel::AppPassword).mac(&[normal.as_bytes()]);
    assert!(hash == expected.to_vec(), "the hash is not the MAC of the normal form with the app-password sub-key");

    // The collection row: the five fields and no other column with a value.
    let row_id = id.clone();
    let columns: Vec<String> = auth
        .database()
        .auth_read(|conn| {
            conn.prepare("SELECT name FROM pragma_table_info('app_passwords') ORDER BY name")?.query_map([], |row| row.get(0))?.collect()
        })
        .expect("the columns");
    assert_eq!(columns, ["_seq", "_version", "created", "id", "last_used", "name", "scopes", "user"]);
    type CollectionRow = (String, String, String, String, i64, Option<i64>);
    let row: CollectionRow = auth
        .database()
        .auth_read(move |conn| {
            conn.query_row("SELECT id, user, name, scopes, created, last_used FROM app_passwords WHERE id = ?1", [row_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
            })
        })
        .expect("the collection row");
    assert_eq!(
        row,
        (id.clone(), user.id.clone(), "My phone".to_string(), "dav mail".to_string(), body["created"].as_i64().unwrap_or(0), None)
    );
    let text = format!("{row:?}");
    assert!(!text.contains(&password) && !text.contains(normal.as_str()), "the collection row holds the text");
}

/// A2: the `Debug` of the answer holds no part of the text, and no route gives the text again.
#[tokio::test]
async fn the_text_is_shown_one_time() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (_, signed) = member(&auth).await;
    let reply = create(&auth, &signed.access_token, &json!({"name": "a laptop", "scopes": ["dav"]})).await;
    let created: Value = made(&reply);
    let password = created["password"].as_str().expect("a password").to_string();
    let typed = CreatedAppPassword {
        password: password.clone(),
        id: created["id"].as_str().expect("an id").to_string(),
        name: "a laptop".to_string(),
        scopes: vec!["dav"],
        created: 0,
    };
    let debug = format!("{typed:?}");
    // No message prints the Debug text: if it held the password, the message would too.
    assert!(debug.contains(&typed.id), "the positive control: the Debug has no id");
    for (index, group) in password.split('-').enumerate() {
        assert!(!debug.contains(group), "the Debug holds group {index} of the password");
    }
    let list = auth.http().with_bearer(&signed.access_token).get("/api/auth/app-passwords").await;
    assert_eq!(answer(&list), (404, "not_found".to_string()), "there is no list route: {list:?}");
    assert!(!String::from_utf8_lossy(&list.body).contains(&password));
}

/// A3: the normal form takes upper case and dashes or spaces, and refuses a text of another length or with a character
/// that is not in the alphabet.
#[test]
fn normal_text_takes_case_and_dashes() {
    assert_eq!(normal_text("WQ7P-abcd-EFGH-jkmn-2345").as_deref().map(String::as_str), Some("wq7pabcdefghjkmn2345"));
    assert_eq!(normal_text("WQ7P abcd EFGH jkmn 2345").as_deref().map(String::as_str), Some("wq7pabcdefghjkmn2345"));
    assert_eq!(normal_text("wq7pabcdefghjkmn2345").as_deref().map(String::as_str), Some("wq7pabcdefghjkmn2345"));
    for text in [
        "wq7p-abcd-efgh-jkmn-234",
        "wq7p-abcd-efgh-jkmn-23456",
        "wq7p-abcd-efgh-jkml-2345",
        "wq7p-abcd-efgh-jkm0-2345",
        "wq7p-abcd-efgh-jkmé-2345",
    ] {
        assert!(normal_text(text).is_none(), "{text}");
    }
}

/// A4: a user has at most 50 app passwords; the 51st is `app_password_limit`, and a delete of one row frees a place.
#[tokio::test]
async fn the_fifty_first_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, signed) = member(&auth).await;
    let mut ids = Vec::new();
    for n in 0..MAX_LIVE {
        ids.push(id_of(&create(&auth, &signed.access_token, &json!({"name": format!("device {n}")})).await));
    }
    assert_eq!(rows_of(&auth, &user.id), 50);
    let refused = create(&auth, &signed.access_token, &json!({"name": "one too many"})).await;
    assert_eq!(answer(&refused), (409, "app_password_limit".to_string()), "{refused:?}");
    assert_eq!(rows_of(&auth, &user.id), 50, "the refusal wrote no row");
    delete_row(&auth, &ids[0]).await;
    let again = create(&auth, &signed.access_token, &json!({"name": "a new device"})).await;
    assert_eq!(again.status, 200, "the twin: a delete frees a place: {again:?}");
    assert_eq!(rows_of(&auth, &user.id), 50);
}

/// A5: the scopes are one or more of `dav`, `mail`, each one time; the name has 1 to 100 characters with no control
/// character.
#[tokio::test]
async fn scopes_and_names_are_checked() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (_, signed) = member(&auth).await;
    let dav = made(&create(&auth, &signed.access_token, &json!({"name": "a", "scopes": ["dav"]})).await);
    assert_eq!(dav["scopes"], json!(["dav"]));
    let (_, _, _, _, stored, _, _) = secret_row(&auth, dav["id"].as_str().expect("an id")).expect("the row");
    assert_eq!(stored, "dav");
    let both = made(&create(&auth, &signed.access_token, &json!({"name": "a", "scopes": ["mail", "dav"]})).await);
    assert_eq!(both["scopes"], json!(["dav", "mail"]), "the order of the stored text");
    for scopes in [json!(["imap"]), json!(["dav", "dav"]), json!([])] {
        let reply = create(&auth, &signed.access_token, &json!({"name": "a", "scopes": scopes})).await;
        assert_eq!(answer(&reply), (422, "invalid_scope".to_string()), "{scopes}: {reply:?}");
    }
    for name in [String::new(), "   ".to_string(), "n".repeat(101), "a\nb".to_string()] {
        let reply = create(&auth, &signed.access_token, &json!({"name": name})).await;
        assert_eq!(answer(&reply), (400, "invalid_request".to_string()), "{name:?}: {reply:?}");
    }
    let unknown = create(&auth, &signed.access_token, &json!({"name": "a", "hunter2": 1})).await;
    assert_eq!(answer(&unknown), (400, "invalid_request".to_string()), "an unknown field: {unknown:?}");
    let longest = create(&auth, &signed.access_token, &json!({"name": "n".repeat(100)})).await;
    assert_eq!(longest.status, 200, "the twin: 100 characters: {longest:?}");
}

/// A6: the API token code reads rows of the kind `personal` only: R29 lists no app password, a token text with the id of
/// an app password is refused, app passwords do not count in `auth.apiTokens.maxPerUser`, and R32 and R5 with
/// `apiTokens` leave the app password live.
#[tokio::test]
async fn an_app_password_is_not_an_api_token() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.apiTokens.maxPerUser", "1")).await;
    let (user, signed) = member(&auth).await;
    let bearer = auth.http().with_bearer(&signed.access_token);
    let app = id_of(&create(&auth, &signed.access_token, &json!({"name": "a phone"})).await);
    for n in 1..49 {
        id_of(&create(&auth, &signed.access_token, &json!({"name": format!("device {n}")})).await);
    }
    let token = bearer.post("/api/auth/tokens", &json!({"name": "a script", "scopes": ["read"], "expiresInDays": 30})).await;
    assert_eq!(token.status, 200, "49 app passwords do not count as API tokens: {token:?}");
    let token_id = token.json()["id"].as_str().expect("an id").to_string();
    let listed = bearer.get("/api/auth/tokens").await.json()["tokens"].as_array().expect("tokens").clone();
    assert_eq!(listed.len(), 1, "R29 lists the token only: {listed:?}");
    assert_eq!(listed[0]["id"], token_id.as_str());

    // A text of the form of a token with the id of the app password.
    let service = auth.auth().clone();
    let forged = format!("fb_pat_{app}_{}", "A".repeat(43));
    let checked = ferrobase_spawn::spawn_blocking(move || service.api_token_check(&forged)).await.expect("the check ends");
    assert!(matches!(checked, Err(AuthRefusal::InvalidToken)), "{checked:?}");
    // A secret row of the kind `app_password` whose id and hash a token text matches is no API token; the twin of the
    // kind `personal` is.
    let user_id = user.id.clone();
    let texts: Vec<(String, &str)> = [("abcdefghij01", "app_password"), ("abcdefghij02", "personal")]
        .into_iter()
        .map(|(id, kind)| (format!("fb_pat_{id}_{}", "B".repeat(43)), kind))
        .collect();
    let rows = texts.clone();
    let database = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            for (text, kind) in &rows {
                let id = &text["fb_pat_".len().."fb_pat_".len() + 12];
                tx.execute(
                    "INSERT INTO _api_tokens (id, user, kind, name, hash, scopes, created_at, expires_at) VALUES (?1, ?2, ?3, 'x', ?4, 'read', 0, NULL)",
                    rusqlite::params![id, user_id, kind, ferrobase_auth::random::sha256(text).as_slice()],
                )?;
            }
            Ok::<(), WriteError>(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the rows");
    for (text, kind) in texts {
        let service = auth.auth().clone();
        let checked = ferrobase_spawn::spawn_blocking(move || service.api_token_check(&text)).await.expect("the check ends");
        match kind {
            "personal" => assert!(checked.is_ok(), "the twin of the kind personal: {checked:?}"),
            _ => assert!(matches!(checked, Err(AuthRefusal::InvalidToken)), "{kind}: {checked:?}"),
        }
    }
    // The actor of a caller whose token id is the id of the app password.
    let caller = |session: &str| Caller {
        user: UserId::from(user.id.clone()),
        session: session.to_string(),
        kind: SessionKind::ApiToken,
        scopes: Some(Scopes { read: true, write: false, admin: false }),
    };
    for (session, live) in [(app.clone(), false), (token_id.clone(), true)] {
        let (service, caller) = (auth.auth().clone(), caller(&session));
        let actor =
            ferrobase_spawn::spawn_blocking(move || service.api_token_actor(&caller)).await.expect("the read ends").expect("the read");
        assert_eq!(actor.is_some(), live, "the actor of {session}");
    }

    // R32 and R5 with `apiTokens` revoke the token and keep the app password.
    let revoked = bearer.post("/api/auth/tokens/revoke-all", &json!({})).await;
    assert_eq!(revoked.status, 204, "{revoked:?}");
    let (_, _, _, _, _, _, revoked_at) = secret_row(&auth, &app).expect("the secret row");
    assert_eq!(revoked_at, None, "R32 keeps the app password");
    let (_, _, _, _, _, _, token_revoked) = secret_row(&auth, &token_id).expect("the token row");
    assert!(token_revoked.is_some(), "the positive control: R32 revoked the token");
    let again = bearer.post("/api/auth/tokens", &json!({"name": "a script", "scopes": ["read"], "expiresInDays": 30})).await;
    let again_id = again.json()["id"].as_str().expect("an id").to_string();
    let out = bearer.post("/api/auth/sign-out-all", &json!({"apiTokens": true})).await;
    assert_eq!(out.status, 204, "{out:?}");
    let (_, _, _, _, _, _, revoked_at) = secret_row(&auth, &app).expect("the secret row");
    assert_eq!(revoked_at, None, "R5 with apiTokens keeps the app password");
    let (_, _, _, _, _, _, token_revoked) = secret_row(&auth, &again_id).expect("the token row");
    assert!(token_revoked.is_some(), "the positive control: R5 revoked the token");
}

/// A7: R54 needs a proof of the last `auth.stepUpMinutes` and a session of a user: an old proof is `reauth_required`,
/// an API token is `not_allowed`; the twin with a new session passes.
#[tokio::test]
async fn step_up_and_session_kind_are_needed() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.stepUpMinutes", "1")).await;
    let (user, old) = member(&auth).await;
    let token = auth.api_token(&user, &["read", "write"]).await;
    auth.clock().advance(Duration::from_secs(2 * 60));
    let refused = create(&auth, &old.access_token, &json!({"name": "a phone"})).await;
    assert_eq!(answer(&refused), (403, "reauth_required".to_string()), "{refused:?}");
    let by_token = create(&auth, &token, &json!({"name": "a phone"})).await;
    assert_eq!(answer(&by_token), (403, "not_allowed".to_string()), "{by_token:?}");
    assert_eq!(rows_of(&auth, &user.id), 0);
    let fresh = auth.sign_in(&user).await;
    let passed = create(&auth, &fresh.access_token, &json!({"name": "a phone"})).await;
    assert_eq!(passed.status, 200, "the twin: a new session: {passed:?}");
    assert_eq!(rows_of(&auth, &user.id), 1);
    // The service refuses a caller of another kind by itself, also where no route checked it before.
    for (kind, allowed) in [(SessionKind::ApiToken, false), (SessionKind::Impersonation, false), (SessionKind::User, true)] {
        let caller = Caller { user: UserId::from(user.id.clone()), session: fresh.session.clone(), kind, scopes: None };
        let service = auth.auth().clone();
        let args = serde_json::from_value(json!({"name": "a tablet"})).expect("the body");
        let made = ferrobase_spawn::spawn_blocking(move || service.app_password_create(&caller, args)).await.expect("the create ends");
        match made {
            Ok(_) => assert!(allowed, "{kind:?} made an app password"),
            Err(error) => assert!(!allowed && error.code == "not_allowed", "{kind:?}: {error:?}"),
        }
    }
}

/// A8: an actor whose token id is the id of an app password is no API token actor: R40 (`Auth::invite`, through
/// `check_in` and `actor_in`) refuses it with `invalid_token` and writes no user and no invite token. The twin with the
/// id of a live personal token of the same superuser makes the invite.
#[tokio::test]
async fn an_app_password_id_is_no_actor_of_an_admin_call() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let admin = auth.make_user_with(NewTestUser { superuser: true, ..NewTestUser::default() }).await;
    let signed = auth.sign_in(&admin).await;
    let app = id_of(&create(&auth, &signed.access_token, &json!({"name": "a phone"})).await);
    let token = auth
        .http()
        .with_bearer(&signed.access_token)
        .post("/api/auth/tokens", &json!({"name": "a script", "scopes": ["admin"], "expiresInDays": 30}))
        .await;
    assert_eq!(token.status, 200, "{token:?}");
    let token_id = token.json()["id"].as_str().expect("an id").to_string();
    let written = |id: String| -> (i64, i64) {
        auth.database()
            .auth_read(move |conn| {
                let users = conn.query_row("SELECT count(*) FROM users WHERE id = ?1", [&id], |row| row.get(0))?;
                let tokens = conn.query_row("SELECT count(*) FROM _auth_tokens WHERE user = ?1", [&id], |row| row.get(0))?;
                Ok((users, tokens))
            })
            .expect("the counts")
    };
    for (n, (session, live)) in [(app, false), (token_id, true)].into_iter().enumerate() {
        let actor = Actor::User { id: UserId::from(admin.id.clone()), session, superuser: true, role: "member".into(), api_token: true };
        let id = ferrobase_data::test_id(&format!("invited {n}"));
        let args = InviteArgs {
            id: id.clone(),
            email: format!("invited{n}@example.test"),
            name: None,
            username: None,
            role: "member".into(),
            send_mail: false,
        };
        let service = auth.auth().clone();
        let invited = ferrobase_spawn::spawn_blocking(move || service.invite(&actor, args)).await.expect("the invite ends");
        if live {
            assert!(invited.is_ok(), "the twin of the kind personal: {:?}", invited.err());
            assert_eq!(written(id), (1, 1), "the twin wrote the user and its invite token");
        } else {
            assert_eq!(invited.err().map(|error| error.code), Some("invalid_token"));
            assert_eq!(written(id), (0, 0), "no user and no invite token");
        }
    }
}

/// C2 (fact B5): the record insert of R54 reaches the owner's subscribed socket as a change of the commit, with no hash;
/// another user's snapshot of `app_passwords` is empty.
#[tokio::test]
async fn the_row_syncs_to_its_owner_only() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, alice_session) = member(&auth).await;
    let (_, bob_session) = member(&auth).await;
    let (mut client, snapshot) = subscribed(&auth, &alice_session.access_token).await;
    assert_eq!(snapshot["rows"], json!([]), "{snapshot}");
    let body = made(&create(&auth, &alice_session.access_token, &json!({"name": "a phone"})).await);
    let id = body["id"].as_str().expect("an id");
    let password = body["password"].as_str().expect("a password");
    let change = loop {
        let message = client.next().await;
        if message["t"] == "change" {
            break message;
        }
    };
    assert_eq!((change["sub"].as_str(), change["event"].as_str()), (Some("s1"), Some("insert")), "the first change is the insert");
    let row = &change["row"];
    assert_eq!(
        (row["id"].as_str(), row["user"].as_str(), row["name"].as_str(), row["scopes"].as_str()),
        (Some(id), Some(alice.id.as_str()), Some("a phone"), Some("dav mail"))
    );
    assert_eq!(keys(row), sorted_fields(), "the keys of the row");
    let commit = client.next().await;
    assert_eq!(commit["t"], "commit", "{commit}");
    assert_eq!(commit["seq"], change["seq"]);
    assert!(!change.to_string().contains(password), "the change holds the text");
    let (_, bob_snapshot) = subscribed(&auth, &bob_session.access_token).await;
    assert_eq!(bob_snapshot["rows"], json!([]), "bob reads no row of alice: {bob_snapshot}");
    let (_, own) = subscribed(&auth, &alice_session.access_token).await;
    assert_eq!(own["rows"].as_array().map(Vec::len), Some(1), "the positive control: alice reads her row: {own}");
}

/// C3: no client creates or updates a row of `app_passwords`, not even of its own user.
#[tokio::test]
async fn a_client_cannot_create_or_update_a_row() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let id = id_of(&create(&auth, &signed.access_token, &json!({"name": "a phone"})).await);
    let (mut client, _) = subscribed(&auth, &signed.access_token).await;
    let row = json!({"id": ferrobase_data::test_id("forged"), "user": alice.id, "name": "forged", "scopes": "dav", "created": 1});
    let insert = write(&mut client, "w1", json!({"op": "insert", "collection": "app_passwords", "row": row})).await;
    assert_eq!(insert["error"]["code"], "rule_denied", "{insert}");
    let update =
        write(&mut client, "w2", json!({"op": "update", "collection": "app_passwords", "id": id, "set": {"name": "renamed"}})).await;
    assert_eq!(update["error"]["code"], "rule_denied", "{update}");
    assert_eq!(rows_of(&auth, &alice.id), 1, "no row was made");
    let name_id = id.clone();
    let name: String = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT name FROM app_passwords WHERE id = ?1", [name_id], |row| row.get(0)))
        .expect("the name");
    assert_eq!(name, "a phone", "no row changed");
    // The twin: the owner's delete passes the rule.
    let delete = write(&mut client, "w3", json!({"op": "delete", "collection": "app_passwords", "id": id})).await;
    assert!(delete["error"].is_null(), "the owner deletes the row: {delete}");
    assert_eq!(rows_of(&auth, &alice.id), 0);
}

/// C4: a snapshot of `app_passwords` has the fields of the collection only, and a subscribe to `_api_tokens` is refused.
#[tokio::test]
async fn no_hash_reaches_a_client() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (_, signed) = member(&auth).await;
    let password =
        made(&create(&auth, &signed.access_token, &json!({"name": "a phone"})).await)["password"].as_str().expect("a password").to_string();
    let (mut client, snapshot) = subscribed(&auth, &signed.access_token).await;
    let rows = snapshot["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 1, "the count of rows in the snapshot");
    assert_eq!(keys(&rows[0]), sorted_fields(), "the keys of the row");
    assert!(!snapshot.to_string().contains(&password), "the snapshot holds the text");
    client.send(json!({"t": "sub", "id": "s2", "collection": "_api_tokens", "where": null})).await;
    let refused = client.next().await;
    assert_eq!((refused["t"].as_str(), refused["id"].as_str()), (Some("error"), Some("s2")), "{refused}");
    assert_eq!(refused["code"], "unknown_collection", "{refused}");
}
