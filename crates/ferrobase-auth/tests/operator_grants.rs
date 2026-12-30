//! The step-up grants of API tokens (plan G16 PR 2, rulings 7 to 9, 11 and 12). A signed-in session with a fresh
//! proof makes a grant. Only its hash is stored. A grant never outlives the proof. Each end path of the user ends it.
//! A revoke ends one grant. The trim deletes old rows. Refused attempts are bounded events. No test waits on real
//! time: the server's clock is a `TestClock`.
use std::{collections::BTreeSet, time::Duration};

use ferrobase_auth::{
    Actor, AuthError, AuthResult, Caller,
    events::{EVENTS, Source},
    mail::MailKind,
    operator::{GroupSet, OPERATOR_EVENTS, OperatorEvent, record_operator_in},
    operator_grants::{CreatedGrant, GRANT_PREFIX, MAX_LIVE_GRANTS, NewGrant},
    random,
    test_support::{SettingsPatch, Signed, TestAuth, TestEvent, TestUser},
};
use ferrobase_data::{Clock as _, UserId};
use ferrobase_sync::auth::SessionKind;
use serde_json::{Value, json};

/// One minute.
const MINUTE: Duration = Duration::from_secs(60);
const MINUTE_MS: i64 = 60 * 1000;
const DAY_MS: i64 = 24 * 60 * MINUTE_MS;

/// The actor of the ops that a test calls: the CLI.
const CLI: Actor = Actor::Cli { uid: 0 };

/// The settings of each test: two roles, the owner holds `backups`, and a proof lasts 10 minutes.
fn patch() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,member")
        .set("operator.permissions", r#"{"owner": ["backups"]}"#)
        .set("auth.stepUpMinutes", "10")
}

/// The caller of the session `signed` of `user`.
fn caller_of(user: &TestUser, signed: &Signed) -> Caller {
    Caller { user: UserId::from(user.id.clone()), session: signed.session.clone(), kind: SessionKind::User, scopes: None }
}

/// The actor of the session `signed`, read from its row as a route reads it.
fn actor_of(auth: &TestAuth, signed: &Signed) -> Actor {
    auth.auth().actor_of(&signed.session).expect("the read").expect("a live session")
}

/// A signed-in user of `role` with its caller and its actor.
struct Person {
    user: TestUser,
    signed: Signed,
    caller: Caller,
    actor: Actor,
}

async fn person(auth: &TestAuth, role: &str) -> Person {
    let user = auth.make_user(role).await;
    signed_person(auth, user).await
}

async fn signed_person(auth: &TestAuth, user: TestUser) -> Person {
    let signed = auth.sign_in(&user).await;
    let caller = caller_of(&user, &signed);
    let actor = actor_of(auth, &signed);
    Person { user, signed, caller, actor }
}

fn args(body: Value) -> NewGrant {
    serde_json::from_value(body).expect("a body of the grant route")
}

fn create(auth: &TestAuth, who: &Person, body: Value) -> AuthResult<CreatedGrant> {
    auth.auth().operator_grant_create(&who.caller, &who.actor, args(body), &Source::default())
}

/// The code and the status of a refusal.
fn refusal<T: std::fmt::Debug>(result: AuthResult<T>) -> (&'static str, u16) {
    match result {
        Ok(value) => panic!("a refusal was expected: {value:?}"),
        Err(AuthError { code, status, .. }) => (code, status),
    }
}

/// The ids of the live grants of `caller`.
fn live(auth: &TestAuth, caller: &Caller) -> BTreeSet<String> {
    auth.auth().operator_grants(caller).expect("the list").into_iter().map(|view| view.id).collect()
}

fn events_named(auth: &TestAuth, name: &str) -> Vec<TestEvent> {
    auth.events().into_iter().filter(|event| event.event == name).collect()
}

/// The count of the rows of `user` in `_operator_grants`.
fn rows_of(auth: &TestAuth, user: &str) -> i64 {
    let user = user.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _operator_grants WHERE user = ?1", [user], |row| row.get(0)))
        .expect("the count")
}

/// Each operator kind of `EVENTS` has its detail keys in `OPERATOR_EVENTS`, and no other kind is there.
#[test]
fn the_operator_kinds_are_the_operator_events() {
    let listed: BTreeSet<&str> = OPERATOR_EVENTS.iter().map(|(name, _)| *name).collect();
    let events: BTreeSet<&str> = EVENTS.iter().copied().filter(|name| name.starts_with("operator.")).collect();
    assert_eq!(listed, events);
    let kinds = [
        "operator.grant.created",
        "operator.grant.used",
        "operator.grant.revoked",
        "operator.settings.set",
        "operator.settings.removed",
        "operator.settings.api_token_step_up",
        "operator.secrets.set",
        "operator.secrets.removed",
        "operator.mfa.set",
        "operator.packages.auto_upgrade",
    ];
    assert_eq!(listed, BTreeSet::from(kinds));
}

/// The writer refuses a kind that is not an operator event. It also refuses a detail key that its kind does not list.
/// Thus a new key cannot put a secret into a row.
#[tokio::test]
async fn the_writer_refuses_an_unlisted_kind_or_key() {
    let auth = TestAuth::start(patch()).await;
    let owner = person(&auth, "owner").await;
    let now = auth.clock().now_ms();
    let write = |kind: &'static str, extra: Value| {
        let actor = owner.actor.clone();
        auth.database().system_write(Vec::new(), move |tx| {
            let source = Source::default();
            let event = OperatorEvent { at: now, actor: &actor, source: &source, group: "backups", function: None, outcome: "ok", extra };
            record_operator_in(tx, kind, event)
        })
    };
    assert!(write("sign_in", Value::Null).is_err(), "a kind that is not an operator event");
    assert!(write("operator.grant.revoked", json!({"secret": "x"})).is_err(), "a key that the kind does not list");
    assert!(write("operator.grant.revoked", json!({"outcome": "forbidden"})).is_err(), "a base key in the extra detail");
    assert!(write("operator.grant.revoked", json!([1])).is_err(), "extra detail that is not an object");
    assert!(events_named(&auth, "operator.grant.revoked").is_empty());
    write("operator.grant.revoked", json!({"grantId": "abc"})).expect("the positive control");
    let written = events_named(&auth, "operator.grant.revoked");
    assert_eq!(written[0].detail, json!({"group": "backups", "fn": null, "outcome": "ok", "grantId": "abc"}));
}

#[tokio::test]
async fn a_fresh_session_makes_a_grant_that_is_stored_hashed() {
    let auth = TestAuth::start(patch()).await;
    let owner = person(&auth, "owner").await;
    let now = auth.clock().now_ms();
    let created = create(&auth, &owner, json!({"group": "backups", "fn": "now", "singleUse": true, "minutes": 5})).expect("a grant");
    let prefix = format!("{GRANT_PREFIX}_");
    assert!(created.grant.starts_with(&prefix) && created.grant.len() == prefix.len() + 12 + 1 + 43, "the form of {}", created.id);
    assert_eq!(&created.grant[prefix.len()..prefix.len() + 12], created.id, "the id is in the text");
    assert_eq!(created.expires_at, now + 5 * MINUTE_MS);
    assert!(!format!("{created:?}").contains(&created.grant), "the debug form has no grant text");

    // The row holds the hash of the text, never the text.
    let id = created.id.clone();
    let row: Vec<rusqlite::types::Value> = auth
        .database()
        .auth_read(move |conn| {
            conn.query_row("SELECT * FROM _operator_grants WHERE id = ?1", [id], |row| {
                (0..row.as_ref().column_count()).map(|n| row.get(n)).collect::<rusqlite::Result<Vec<_>>>()
            })
        })
        .expect("the row");
    let text = rusqlite::types::Value::Text(created.grant.clone());
    let hash = rusqlite::types::Value::Blob(random::sha256(&created.grant).to_vec());
    assert!(!row.contains(&text), "no column holds the text");
    assert!(row.contains(&hash), "a column holds the hash: {row:?}");

    assert_eq!(live(&auth, &owner.caller), BTreeSet::from([created.id.clone()]));
    let views = auth.auth().operator_grants(&owner.caller).expect("the list");
    assert_eq!((views[0].group.as_str(), views[0].function.as_deref(), views[0].single_use), ("backups", Some("now"), true));
    assert_eq!((views[0].created_at, views[0].expires_at), (now, created.expires_at));

    let made = events_named(&auth, "operator.grant.created");
    assert_eq!(made.len(), 1, "{made:?}");
    let detail = &made[0].detail;
    assert_eq!(
        detail,
        &json!({"group": "backups", "fn": "now", "singleUse": true, "expiresAt": created.expires_at, "grantId": created.id,
            "outcome": "ok"})
    );
    assert_eq!(made[0].user.as_deref(), Some(owner.user.id.as_str()));
    assert_eq!(made[0].actor.as_deref(), Some(owner.user.id.as_str()));
    assert_eq!(made[0].session.as_deref(), Some(owner.signed.session.as_str()));
    let secret = &created.grant[prefix.len() + 13..];
    for event in auth.events() {
        let all = format!("{event:?}");
        assert!(!all.contains(&created.grant) && !all.contains(secret), "{} holds the grant text", event.event);
    }
}

#[tokio::test]
async fn a_grant_never_outlives_the_proof() {
    let auth = TestAuth::start(patch()).await;
    let owner = person(&auth, "owner").await;
    let proved_at = auth.clock().now_ms();
    auth.clock().advance(8 * MINUTE);
    let created = create(&auth, &owner, json!({"group": "backups", "minutes": 10})).expect("a grant");
    assert_eq!(created.expires_at, proved_at + 10 * MINUTE_MS, "the grant ends with the proof");
    // The default life is `auth.stepUpMinutes`, also cut at the end of the proof.
    let default = create(&auth, &owner, json!({"group": "backups"})).expect("a grant");
    assert_eq!(default.expires_at, proved_at + 10 * MINUTE_MS);
    let views = auth.auth().operator_grants(&owner.caller).expect("the list");
    assert!(views.iter().all(|view| !view.single_use && view.function.is_none()), "{views:?}");
    assert_eq!(auth.auth().step_up_until(&owner.caller).expect("the read"), Some(proved_at + 10 * MINUTE_MS));
    auth.clock().advance(2 * MINUTE);
    assert_eq!(live(&auth, &owner.caller), BTreeSet::new(), "an expired grant is not live");
}

/// A grant made late in a session ends with the session. So the expiry of the grant alone stops it, with no read of
/// the session.
#[tokio::test]
async fn a_grant_never_outlives_its_session() {
    let auth = TestAuth::start(patch()).await;
    let owner = person(&auth, "owner").await;
    let session_end = auth.clock().now_ms() + MINUTE_MS;
    let id = owner.signed.session.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE _sessions SET expires_at = ?1 WHERE id = ?2", rusqlite::params![session_end, id])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("a session that ends in one minute");
    let created = create(&auth, &owner, json!({"group": "backups", "minutes": 10})).expect("a grant");
    assert_eq!(created.expires_at, session_end, "the grant ends with the session");
    let stored: i64 = {
        let id = created.id.clone();
        auth.database()
            .auth_read(move |conn| conn.query_row("SELECT expires_at FROM _operator_grants WHERE id = ?1", [id], |row| row.get(0)))
            .expect("the row of the grant")
    };
    assert_eq!(stored, session_end, "the stored end");
}

#[tokio::test]
async fn grant_creation_refusals() {
    let auth = TestAuth::start(patch()).await;
    let superuser = person(&auth, "member").await;
    let owner = person(&auth, "owner").await;

    // A token caller, and an impersonation session, never make a grant.
    let token = auth.api_token(&owner.user, &["read"]).await;
    let token_id = token[token.len() - 43 - 1 - 12..token.len() - 43 - 1].to_string();
    let token_caller = Caller { user: owner.caller.user.clone(), session: token_id.clone(), kind: SessionKind::ApiToken, scopes: None };
    let token_actor =
        Actor::User { id: owner.caller.user.clone(), session: token_id, superuser: false, role: "owner".into(), api_token: true };
    let body = json!({"group": "backups"});
    assert_eq!(
        refusal(auth.auth().operator_grant_create(&token_caller, &token_actor, args(body.clone()), &Source::default())),
        ("not_allowed", 403)
    );
    let admin = auth.make_superuser().await;
    let impersonation = auth.impersonation_session(&owner.user, &admin).await;
    let imp_caller = Caller { kind: SessionKind::Impersonation, ..caller_of(&owner.user, &impersonation) };
    let imp_actor = actor_of(&auth, &impersonation);
    assert_eq!(
        refusal(auth.auth().operator_grant_create(&imp_caller, &imp_actor, args(body.clone()), &Source::default())),
        ("not_allowed", 403)
    );

    // A group that the owner does not hold: `forbidden`, with one event.
    assert_eq!(refusal(create(&auth, &owner, json!({"group": "restore"}))), ("forbidden", 403));
    let made = events_named(&auth, "operator.grant.created");
    assert_eq!(made.len(), 1, "{made:?}");
    assert_eq!(made[0].detail["outcome"], "forbidden");
    assert_eq!(made[0].detail["group"], "restore");
    assert_eq!(made[0].user.as_deref(), Some(owner.user.id.as_str()));

    for wrong in [
        json!({"group": "x"}),
        json!({"group": "backups", "fn": "Bad-Name"}),
        json!({"group": "backups", "fn": ""}),
        json!({"group": "backups", "fn": "a".repeat(65)}),
        json!({"group": "backups", "minutes": 0}),
        json!({"group": "backups", "minutes": 11}),
    ] {
        assert_eq!(refusal(create(&auth, &owner, wrong.clone())), ("invalid_request", 400), "{wrong}");
    }
    assert!(serde_json::from_value::<NewGrant>(json!({"group": "backups", "other": 1})).is_err(), "an unknown field");
    assert!(create(&auth, &owner, json!({"group": "backups", "fn": "a".repeat(64)})).is_ok(), "64 bytes of fn");

    // A member holds no group.
    let member = person(&auth, "member").await;
    assert_eq!(refusal(create(&auth, &member, json!({"group": "backups"}))), ("forbidden", 403));

    // At most 50 live grants of a user; the 51st is refused, and an expired grant does not count.
    for _ in 1..MAX_LIVE_GRANTS {
        create(&auth, &owner, json!({"group": "backups"})).expect("a grant below the bound");
    }
    assert_eq!(live(&auth, &owner.caller).len(), 50);
    assert_eq!(refusal(create(&auth, &owner, json!({"group": "backups"}))), ("too_many_grants", 422));

    // A superuser may make a grant of each group.
    let promoted = ferrobase_auth::ops::user_set_superuser(auth.auth(), &CLI, &superuser.user.id, true).expect("the promotion");
    assert!(promoted.superuser);
    let superuser = signed_person(&auth, superuser.user).await;
    for group in GroupSet::all().names() {
        create(&auth, &superuser, json!({"group": group})).unwrap_or_else(|error| panic!("{group}: {}", error.message));
    }
    assert_eq!(live(&auth, &superuser.caller).len(), GroupSet::all().names().len());

    // A stale proof: `reauth_required`.
    auth.clock().advance(11 * MINUTE);
    assert_eq!(refusal(create(&auth, &superuser, json!({"group": "backups"}))), ("reauth_required", 403));
    assert_eq!(auth.auth().step_up_until(&superuser.caller).expect("the read"), None);
}

/// The reset token of the last reset mail to `to`.
async fn reset_token(auth: &TestAuth, to: &str) -> String {
    let mails: Vec<_> = auth.mails().await.into_iter().filter(|mail| mail.to == to && mail.kind == MailKind::Reset).collect();
    let mail = mails.last().unwrap_or_else(|| panic!("no reset mail"));
    let start = mail.text.find("fb_reset_").unwrap_or_else(|| panic!("the reset mail has no token"));
    mail.text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect()
}

/// Ends the grants of `who` by the end path `path`, and checks the end of the grant `grant` of `who`. Each end that
/// keeps the row writes `ended_at` with the time of the clock and a reason. A session end gives the reason of the
/// session.
async fn end_by(auth: &TestAuth, path: &str, who: &Person, grant: &str) {
    let bearer = auth.http().with_bearer(&who.signed.access_token);
    let now = auth.clock().now_ms();
    let reason = match path {
        "sign_out" => {
            assert_eq!(bearer.post("/api/auth/sign-out", &json!({})).await.status, 204);
            session_reason(auth, &who.signed.session)
        }
        "sign_out_all" => {
            assert_eq!(bearer.post("/api/auth/sign-out-all", &json!({})).await.status, 204);
            session_reason(auth, &who.signed.session)
        }
        "reset" => {
            let requested = auth.http().post("/api/auth/password/reset/request", &json!({"email": who.user.email})).await;
            assert_eq!(requested.status, 202);
            let token = reset_token(auth, &who.user.email).await;
            let confirm = json!({"token": token, "password": "a reset long password of the user"});
            assert_eq!(auth.http().post("/api/auth/password/reset/confirm", &confirm).await.status, 204);
            session_reason(auth, &who.signed.session)
        }
        "mfa_reset" => {
            ferrobase_auth::ops::user_reset_mfa(auth.auth(), &CLI, &who.user.id).expect("the MFA reset");
            "mfa_reset".to_string()
        }
        "disable" => {
            // The change worker waits, so the end that this reads is the end of the disable write.
            let (_reached, release) = auth.auth().hold_user_change_end();
            ferrobase_auth::ops::user_set_disabled(auth.auth(), &CLI, &who.user.id, true).expect("the disable");
            assert_eq!(end_mark(auth, grant), (Some(now), Some("disabled".to_string())), "the end of the disable write");
            release.send(()).expect("the release of the worker");
            "disabled".to_string()
        }
        "delete" => {
            ferrobase_auth::ops::user_delete(auth.auth(), &CLI, &who.user.id).expect("the delete");
            auth.user_changes_settled().await;
            assert_eq!(rows_of(auth, &who.user.id), 0, "the rows go with the user");
            return;
        }
        "rotate" => {
            let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
            assert!(rotated.get("result").is_some(), "{rotated}");
            "key_rotated".to_string()
        }
        other => panic!("no end path {other}"),
    };
    auth.user_changes_settled().await;
    assert_eq!(end_mark(auth, grant), (Some(now), Some(reason)), "{path}: the end of the grant");
}

/// The `ended_reason` of the ended session `id`.
fn session_reason(auth: &TestAuth, id: &str) -> String {
    let id = id.to_string();
    let reason: Option<String> = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT ended_reason FROM _sessions WHERE id = ?1", [id], |row| row.get(0)))
        .expect("the row of the session");
    reason.unwrap_or_else(|| panic!("the session did not end"))
}

/// The `ended_at` and the `ended_reason` of the grant `id`.
fn end_mark(auth: &TestAuth, id: &str) -> (Option<i64>, Option<String>) {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row("SELECT ended_at, ended_reason FROM _operator_grants WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?)))
        })
        .expect("the row of the grant")
}

#[tokio::test]
async fn each_end_path_ends_the_grants_of_the_user() {
    let auth = TestAuth::start(patch()).await;
    // The rotation ends each grant, so it is the last path.
    for path in ["sign_out", "sign_out_all", "reset", "mfa_reset", "disable", "delete", "rotate"] {
        let (who, other) = (person(&auth, "owner").await, person(&auth, "owner").await);
        let mine = create(&auth, &who, json!({"group": "backups"})).expect("a grant");
        let theirs = create(&auth, &other, json!({"group": "backups"})).expect("a grant");
        assert_eq!(live(&auth, &who.caller), BTreeSet::from([mine.id.clone()]), "{path}: the positive control");
        end_by(&auth, path, &who, &mine.id).await;
        assert_eq!(live(&auth, &who.caller), BTreeSet::new(), "{path}: the grant ended");
        if path != "rotate" {
            assert_eq!(end_mark(&auth, &theirs.id), (None, None), "{path}: the grant of another user has no end");
        }
        let kept = if path == "rotate" { BTreeSet::new() } else { BTreeSet::from([theirs.id.clone()]) };
        assert_eq!(live(&auth, &other.caller), kept, "{path}: the grant of another user");
    }
}

/// Each way to disable a user ends the user's grants. The end has the time of the auth timer and the reason
/// `disabled`. The CLI op is in `each_end_path_ends_the_grants_of_the_user`. This test has the admin route R43 and
/// the disable of a package (`disable_with_reason`). It also has a system write of the field: the change worker ends
/// those grants.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_disable_path_ends_the_grants_with_the_time() {
    let auth = TestAuth::start(patch()).await;
    let admin = auth.make_superuser().await;
    let admin_signed = auth.sign_in(&admin).await;
    for path in ["R43", "package", "system_write"] {
        let (who, other) = (person(&auth, "owner").await, person(&auth, "owner").await);
        let mine = create(&auth, &who, json!({"group": "backups"})).expect("a grant");
        let theirs = create(&auth, &other, json!({"group": "backups"})).expect("a grant");
        let now = auth.clock().now_ms();
        // For the paths of `ops.rs`, the worker waits. For the system write, the worker is the path.
        let (_reached, release) = auth.auth().hold_user_change_end();
        match path {
            "R43" => {
                let bearer = auth.http().with_bearer(&admin_signed.access_token);
                let url = format!("/api/auth/admin/users/{}", who.user.id);
                let reply = bearer.send("PATCH", &url, Some("application/json"), br#"{"disabled": true}"#.to_vec()).await;
                assert_eq!(reply.status, 200, "{reply:?}");
                // The change worker waits, so the end that this reads is the end of the disable write.
                assert_eq!(end_mark(&auth, &mine.id), (Some(now), Some("disabled".to_string())), "{path}");
                release.send(()).expect("the release of the worker");
            }
            "package" => {
                let package = Actor::Package { name: "mail".to_string() };
                let changed = auth.auth().disable_with_reason(&package, &who.user.id, "bounces").await.expect("the disable");
                assert!(changed);
                assert_eq!(end_mark(&auth, &mine.id), (Some(now), Some("disabled".to_string())), "{path}");
                release.send(()).expect("the release of the worker");
            }
            _ => {
                // A system write of the field, as the server may make one: no Rust disable path runs.
                let users = ferrobase_data::CollectionName::parse("users").expect("users");
                let set = [("disabled".to_string(), ferrobase_data::Value::Bool(true))].into_iter().collect();
                let op = ferrobase_data::Op::Update { collection: users, id: who.user.id.clone().into(), set };
                auth.database().system_write(vec![op], |_| Ok(())).expect("the system write");
                release.send(()).expect("the release of the worker");
            }
        }
        auth.user_changes_settled().await;
        assert_eq!(end_mark(&auth, &mine.id), (Some(now), Some("disabled".to_string())), "{path}: the end of the grant");
        assert_eq!(live(&auth, &who.caller), BTreeSet::new(), "{path}");
        assert_eq!(end_mark(&auth, &theirs.id), (None, None), "{path}: the grant of another user");
        assert_eq!(live(&auth, &other.caller), BTreeSet::from([theirs.id.clone()]), "{path}");
    }
}

/// The trim ends a session at the idle limit. The grant of the session ends with it, at the time of the clock.
#[tokio::test]
async fn the_trim_end_of_a_session_ends_its_grants() {
    let auth = TestAuth::start(patch()).await;
    let (who, other) = (person(&auth, "owner").await, person(&auth, "owner").await);
    let mine = create(&auth, &who, json!({"group": "backups"})).expect("a grant");
    let theirs = create(&auth, &other, json!({"group": "backups"})).expect("a grant");
    auth.auth().flush_last_used().expect("a flush");
    let now = auth.clock().now_ms();
    let idle_ms = i64::from(auth.auth().settings().session_idle_days) * DAY_MS;
    let id = who.signed.session.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE _sessions SET last_used_at = ?1 WHERE id = ?2", rusqlite::params![now - idle_ms, id])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the session at the idle limit");
    auth.auth().trim().expect("the trim");
    assert_eq!(end_mark(&auth, &mine.id), (Some(now), Some("idle".to_string())), "the end of the grant");
    assert_eq!(end_mark(&auth, &theirs.id), (None, None), "the grant of another session");
}

/// A system write disables the user, and a second write enables the user before the change worker runs. The worker
/// ends only the older sessions, and their grants with them. A grant of a newer session stays live.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_worker_end_of_older_sessions_ends_their_grants() {
    let auth = TestAuth::start(patch()).await;
    let who = person(&auth, "owner").await;
    let old = create(&auth, &who, json!({"group": "backups"})).expect("a grant");
    let (reached, release) = auth.auth().hold_user_change_end();
    let set_disabled = |disabled: bool| {
        let users = ferrobase_data::CollectionName::parse("users").expect("users");
        let set = [("disabled".to_string(), ferrobase_data::Value::Bool(disabled))].into_iter().collect();
        let op = ferrobase_data::Op::Update { collection: users, id: who.user.id.clone().into(), set };
        auth.database().system_write(vec![op], |_| Ok(())).expect("the system write");
    };
    set_disabled(true);
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the worker reached its step");
    set_disabled(false);
    let newer = signed_person(&auth, who.user.clone()).await;
    let new = create(&auth, &newer, json!({"group": "backups"})).expect("a grant of the newer session");
    let now = auth.clock().now_ms();
    release.send(()).expect("the release of the worker");
    auth.user_changes_settled().await;
    assert_eq!(end_mark(&auth, &old.id), (Some(now), Some("disabled".to_string())), "the grant of the older session");
    assert_eq!(end_mark(&auth, &new.id), (None, None), "the grant of the newer session");
    assert_eq!(live(&auth, &newer.caller), BTreeSet::from([new.id.clone()]));
}

/// `reset-secrets` ends each session without `ended_in`. It ends each grant too, at the time of its clock.
#[tokio::test]
async fn the_secrets_reset_ends_each_grant() {
    use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
    let auth = TestAuth::start(patch()).await;
    let (one, two) = (person(&auth, "owner").await, person(&auth, "owner").await);
    let grants = [
        create(&auth, &one, json!({"group": "backups"})).expect("a grant").id,
        create(&auth, &two, json!({"group": "backups"})).expect("a grant").id,
    ];
    let stopped = auth.stop().await;
    // The key is lost: the file holds another key.
    let key = stopped.data_dir().join("secret.key");
    std::fs::remove_file(&key).expect("the old key file");
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&key).expect("the key file");
    file.write_all(&[3_u8; 32]).expect("the key");
    let (db, clock) = stopped.open_database();
    let now = clock.now_ms();
    ferrobase_auth::ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset");
    for id in grants {
        let mark: (Option<i64>, Option<String>) = db
            .auth_read(move |conn| {
                conn.query_row("SELECT ended_at, ended_reason FROM _operator_grants WHERE id = ?1", [id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
            })
            .expect("the row of the grant");
        assert_eq!(mark, (Some(now), Some("secrets_reset".to_string())));
    }
}

#[tokio::test]
async fn a_revoke_ends_one_grant_and_writes_its_event() {
    let auth = TestAuth::start(patch()).await;
    let (owner, other) = (person(&auth, "owner").await, person(&auth, "owner").await);
    let mine = create(&auth, &owner, json!({"group": "backups", "fn": "now"})).expect("a grant");
    let theirs = create(&auth, &other, json!({"group": "backups"})).expect("a grant");
    let revoke = |who: &Person, id: &str| auth.auth().operator_grant_revoke(&who.caller, &who.actor, id, &Source::default());
    assert!(revoke(&owner, &mine.id).expect("the revoke"));
    assert_eq!(live(&auth, &owner.caller), BTreeSet::new());
    let revoked = events_named(&auth, "operator.grant.revoked");
    assert_eq!(revoked.len(), 1, "{revoked:?}");
    assert_eq!(revoked[0].detail, json!({"grantId": mine.id, "group": "backups", "fn": "now", "outcome": "ok"}));
    assert_eq!(revoked[0].user.as_deref(), Some(owner.user.id.as_str()));
    assert!(!revoke(&owner, &mine.id).expect("the revoke"), "a second revoke");
    assert!(!revoke(&owner, &theirs.id).expect("the revoke"), "a grant of another user");
    assert_eq!(live(&auth, &other.caller), BTreeSet::from([theirs.id.clone()]), "the grant of another user stays");
    assert_eq!(events_named(&auth, "operator.grant.revoked").len(), 1, "no event of a revoke that ended nothing");
}

#[tokio::test]
async fn a_grant_survives_a_restart() {
    let auth = TestAuth::start(patch()).await;
    let owner = person(&auth, "owner").await;
    let created = create(&auth, &owner, json!({"group": "backups"})).expect("a grant");
    let auth = auth.restart().await;
    assert_eq!(live(&auth, &owner.caller), BTreeSet::from([created.id]));
}

#[tokio::test]
async fn the_trim_deletes_old_grants() {
    let auth = TestAuth::start(patch()).await;
    let owner = person(&auth, "owner").await;
    let old = create(&auth, &owner, json!({"group": "backups"})).expect("a grant");
    let new = create(&auth, &owner, json!({"group": "backups"})).expect("a grant");
    // The clock stays: a move of a day would run the trim timer of the server too. The ends are set in the rows.
    let now = auth.clock().now_ms();
    for (id, end) in [(old.id.clone(), now - DAY_MS - MINUTE_MS), (new.id.clone(), now - DAY_MS + MINUTE_MS)] {
        auth.database()
            .system_write(Vec::new(), move |tx| {
                tx.execute("UPDATE _operator_grants SET expires_at = ?1 WHERE id = ?2", rusqlite::params![end, id])?;
                Ok(())
            })
            .expect("the end of the grant");
    }
    let one = |id: &str| -> i64 {
        let id = id.to_string();
        auth.database()
            .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _operator_grants WHERE id = ?1", [id], |row| row.get(0)))
            .expect("the count")
    };
    assert_eq!((one(&old.id), one(&new.id)), (1, 1), "the positive control");
    let report = auth.auth().trim().expect("the trim");
    assert_eq!(report.grants_deleted, 1);
    assert_eq!((one(&old.id), one(&new.id)), (0, 1));
}

#[tokio::test]
async fn refusal_events_are_bounded() {
    // The window (5 minutes) is shorter than the proof (10 minutes), so one sign-in covers the move past the window.
    let auth = TestAuth::start(patch().set("auth.throttle.accountFailures", "3").set("auth.throttle.windowMinutes", "5")).await;
    let owner = person(&auth, "owner").await;
    let refused = |auth: &TestAuth| -> Vec<TestEvent> {
        events_named(auth, "operator.grant.created").into_iter().filter(|event| event.detail["outcome"] == "forbidden").collect()
    };
    for _ in 0..5 {
        assert_eq!(refusal(create(&auth, &owner, json!({"group": "restore"}))), ("forbidden", 403));
    }
    let rows = refused(&auth);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[2].detail["count"], 2, "the newest row counts the rest");
    // A grant that passes is written past the bound.
    create(&auth, &owner, json!({"group": "backups"})).expect("a grant");
    let ok = events_named(&auth, "operator.grant.created").into_iter().filter(|event| event.detail["outcome"] == "ok").count();
    assert_eq!(ok, 1);
    // A new window starts new rows.
    auth.clock().advance(6 * MINUTE);
    assert_eq!(refusal(create(&auth, &owner, json!({"group": "restore"}))), ("forbidden", 403));
    let rows = refused(&auth);
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(rows[3].detail.get("count"), None, "the first row of a new window has no count");
    assert_eq!(rows[2].detail["count"], 2, "the old row keeps its count");
}

/// Two creates at the same time, at one below the limit. The count and the insert are one write, so exactly one
/// passes.
#[tokio::test]
async fn two_creates_at_the_limit_pass_one_time() {
    let auth = TestAuth::start(patch()).await;
    let owner = person(&auth, "owner").await;
    for _ in 1..MAX_LIVE_GRANTS {
        create(&auth, &owner, json!({"group": "backups"})).expect("a grant below the bound");
    }
    let racers = (0..2).map(|_| {
        let (service, caller, actor) = (auth.auth().clone(), owner.caller.clone(), owner.actor.clone());
        ferrobase_spawn::spawn_blocking(move || {
            service
                .operator_grant_create(&caller, &actor, args(json!({"group": "backups"})), &Source::default())
                .map_err(|error| error.code)
        })
    });
    let mut outcomes = Vec::new();
    for racer in racers.collect::<Vec<_>>() {
        outcomes.push(racer.await.expect("the create ends").map(|created| created.id.is_empty()));
    }
    outcomes.sort();
    assert_eq!(outcomes, vec![Ok(false), Err("too_many_grants")]);
    assert_eq!(live(&auth, &owner.caller).len(), 50);
}
