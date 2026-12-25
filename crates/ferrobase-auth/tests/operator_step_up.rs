//! The step-up check of an operator change (plan G16 PR 2, ruling 10). A session needs its fresh proof. An API token
//! needs a step-up grant of its user for the group, unless `api.tokenStepUp` is `off`. A grant of one use passes one
//! time, also under two requests at the same time. No test waits on real time: the server's clock is a `TestClock`.
use std::{
    collections::BTreeSet,
    sync::{Arc, Barrier},
    time::Duration,
};

use ferrobase_auth::{
    Actor, Caller,
    events::Source,
    operator::OperatorGroup,
    operator_grants::{GrantReason, NewGrant, OperatorCall, OperatorRefusal, StepUpNeed, StepUpProof},
    test_support::{SettingsPatch, Signed, TestAuth, TestEvent, TestUser},
    totp,
};
use ferrobase_data::{Clock as _, UserId};
use ferrobase_sync::auth::SessionKind;
use serde_json::{Value, json};

/// One minute.
const MINUTE: Duration = Duration::from_secs(60);

/// The settings of each test: two roles, the owner holds `backups`, and a proof lasts 10 minutes.
fn patch() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,member")
        .set("operator.permissions", r#"{"owner": ["backups"]}"#)
        .set("auth.stepUpMinutes", "10")
}

/// A caller and its actor, as a route reads them for each request.
#[derive(Clone)]
struct Who {
    caller: Caller,
    actor: Actor,
}

/// A signed-in session of `user`.
struct Person {
    user: TestUser,
    signed: Signed,
    who: Who,
}

async fn signed_person(auth: &TestAuth, user: TestUser) -> Person {
    let signed = auth.sign_in(&user).await;
    let caller = Caller { user: UserId::from(user.id.clone()), session: signed.session.clone(), kind: SessionKind::User, scopes: None };
    let actor = auth.auth().actor_of(&signed.session).expect("the read").expect("a live session");
    Person { user, signed, who: Who { caller, actor } }
}

async fn superuser(auth: &TestAuth) -> Person {
    let user = auth.make_superuser().await;
    signed_person(auth, user).await
}

/// An API token of `user` with the scopes `read` and `admin`, read as a route reads it.
async fn token_of(auth: &TestAuth, user: &TestUser) -> (String, Who) {
    let text = auth.api_token(user, &["read", "admin"]).await;
    let caller = auth.auth().bearer(Some(&text)).await.expect("the caller of the token");
    assert_eq!(caller.kind, SessionKind::ApiToken);
    let actor = auth.auth().api_token_actor(&caller).expect("the read").expect("a live token");
    (text, Who { caller, actor })
}

/// A new grant of the session of `person`, and its id.
fn grant(auth: &TestAuth, person: &Person, body: Value) -> (String, String) {
    let args: NewGrant = serde_json::from_value(body).expect("a body of the grant route");
    let created = auth.auth().operator_grant_create(&person.who.caller, &person.who.actor, args, &Source::default()).expect("a grant");
    (created.grant, created.id)
}

/// The step-up check of the change `group`/`function` by `who`.
fn check(auth: &TestAuth, who: &Who, group: &str, function: &str, need: StepUpNeed, header: Option<&str>) -> Outcome {
    let group = OperatorGroup::parse(group).expect("a group");
    let call = OperatorCall { group: &group, function, need };
    outcome(auth.auth().operator_step_up(&who.caller, &who.actor, call, header, &Source::default()))
}

/// The step-up check of the change `backups`/`now`.
fn backups_now(auth: &TestAuth, who: &Who, header: Option<&str>) -> Outcome {
    check(auth, who, "backups", "now", StepUpNeed::Grantable, header)
}

/// A short form of a result: the proof, or the error code with the reason code.
type Outcome = Result<String, (&'static str, Option<&'static str>)>;

fn outcome(result: Result<StepUpProof, OperatorRefusal>) -> Outcome {
    match result {
        Ok(StepUpProof::Session) => Ok("session".into()),
        Ok(StepUpProof::NotRequired) => Ok("notRequired".into()),
        Ok(StepUpProof::Grant { id }) => Ok(format!("grant {id}")),
        Err(OperatorRefusal { error, reason }) => Err((error.code, reason.map(GrantReason::code))),
    }
}

fn reauth(reason: &'static str) -> Outcome {
    Err(("reauth_required", Some(reason)))
}

fn passed(id: &str) -> Outcome {
    Ok(format!("grant {id}"))
}

fn events_named(auth: &TestAuth, name: &str) -> Vec<TestEvent> {
    auth.events().into_iter().filter(|event| event.event == name).collect()
}

fn used_rows(auth: &TestAuth, outcome: &str) -> Vec<TestEvent> {
    events_named(auth, "operator.grant.used").into_iter().filter(|event| event.detail["outcome"] == outcome).collect()
}

/// Puts `sql` with the one value `id` through the writer, as a test write.
fn test_write(auth: &TestAuth, sql: &'static str, id: &str) {
    let id = id.to_string();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute(sql, [id])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the test write");
}

#[tokio::test]
async fn a_fresh_session_passes_and_a_stale_one_is_reauth_required() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    assert_eq!(backups_now(&auth, &admin.who, None), Ok("session".into()));
    // A grant header on a session is not read: the session proof rules.
    assert_eq!(backups_now(&auth, &admin.who, Some("fb_grant_x")), Ok("session".into()));
    auth.clock().advance(11 * MINUTE);
    assert_eq!(backups_now(&auth, &admin.who, None), Err(("reauth_required", None)));
}

/// The six digits of the TOTP code of `secret` at the server's time, one step later than the last use.
fn fresh_code(auth: &TestAuth, secret: &[u8]) -> String {
    auth.clock().advance(Duration::from_secs(30));
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step");
    format!("{:06}", totp::code_at(secret, step))
}

#[tokio::test]
async fn a_totp_user_needs_a_proof_with_the_second_factor() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    assert_eq!(backups_now(&auth, &admin.who, None), Ok("session".into()), "the positive control");
    // The enrolment comes after the proof of the session, so that proof has no second factor.
    let secret = auth.enrol_totp(&admin.user.id).await;
    assert_eq!(backups_now(&auth, &admin.who, None), Err(("reauth_required", None)));
    let bearer = auth.http().with_bearer(&admin.signed.access_token);
    let password_only = bearer.post("/api/auth/reauth", &json!({"password": admin.user.password})).await;
    assert_eq!(password_only.status, 401, "{password_only:?}");
    assert_eq!(backups_now(&auth, &admin.who, None), Err(("reauth_required", None)), "R8 with the password only");
    let code = fresh_code(&auth, secret.as_slice());
    let both = bearer.post("/api/auth/reauth", &json!({"password": admin.user.password, "totp": code})).await;
    assert_eq!(both.status, 200, "{both:?}");
    assert_eq!(backups_now(&auth, &admin.who, None), Ok("session".into()), "R8 with the code");
}

#[tokio::test]
async fn a_token_with_its_grant_passes() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (text, id) = grant(&auth, &admin, json!({"group": "backups", "fn": "now"}));
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id));
    let rows = used_rows(&auth, "ok");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].detail, json!({"group": "backups", "fn": "now", "outcome": "ok", "grantId": id}));
    assert_eq!(rows[0].user.as_deref(), Some(admin.user.id.as_str()));
    assert_eq!(rows[0].api_token.as_deref(), Some(token.caller.session.as_str()));
    // A grant of many uses passes again.
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id));
}

#[tokio::test]
async fn a_token_with_a_grant_of_another_group_is_refused() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (restore, _) = grant(&auth, &admin, json!({"group": "restore"}));
    assert_eq!(backups_now(&auth, &token, Some(&restore)), reauth("grant_other_scope"));
    let (later, _) = grant(&auth, &admin, json!({"group": "backups", "fn": "later"}));
    assert_eq!(backups_now(&auth, &token, Some(&later)), reauth("grant_other_scope"));
    let (all, all_id) = grant(&auth, &admin, json!({"group": "settings:*"}));
    assert_eq!(check(&auth, &token, "settings:backup", "set", StepUpNeed::Grantable, Some(&all)), passed(&all_id));
    // A grant of one section does not hold each section.
    let (one, _) = grant(&auth, &admin, json!({"group": "settings:backup"}));
    assert_eq!(check(&auth, &token, "settings:*", "set", StepUpNeed::Grantable, Some(&one)), reauth("grant_other_scope"));
    assert_eq!(check(&auth, &token, "settings:mail", "set", StepUpNeed::Grantable, Some(&one)), reauth("grant_other_scope"));
}

#[tokio::test]
async fn a_token_with_an_expired_grant_is_refused() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (text, id) = grant(&auth, &admin, json!({"group": "backups", "minutes": 5}));
    auth.clock().advance(5 * MINUTE - Duration::from_millis(1));
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id), "the last millisecond");
    auth.clock().advance(Duration::from_millis(1));
    assert_eq!(backups_now(&auth, &token, Some(&text)), reauth("grant_expired"));
}

#[tokio::test]
async fn a_single_use_grant_passes_one_time() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (text, id) = grant(&auth, &admin, json!({"group": "backups", "singleUse": true}));
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id));
    assert_eq!(backups_now(&auth, &token, Some(&text)), reauth("grant_used"));
}

/// Review Focus 1: the check and the use are one write, so exactly one of two uses at the same time passes.
#[tokio::test]
async fn a_single_use_grant_passes_one_of_two_concurrent_uses() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (text, _) = grant(&auth, &admin, json!({"group": "backups", "fn": "now", "singleUse": true}));
    let barrier = Arc::new(Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let (service, barrier, token, text) = (auth.auth().clone(), barrier.clone(), token.clone(), text.clone());
            ferrobase_spawn::spawn_thread(move || {
                let group = OperatorGroup::Backups;
                let call = OperatorCall { group: &group, function: "now", need: StepUpNeed::Grantable };
                barrier.wait();
                match service.operator_step_up(&token.caller, &token.actor, call, Some(&text), &Source::default()) {
                    Ok(StepUpProof::Grant { .. }) => Ok("grant"),
                    Ok(_) => Err("another proof"),
                    Err(refusal) => Err(refusal.reason.map_or(refusal.error.code, GrantReason::code)),
                }
            })
        })
        .collect();
    let outcomes: BTreeSet<Result<&str, &str>> = threads.into_iter().map(|thread| thread.join().expect("the thread ends")).collect();
    assert_eq!(outcomes, BTreeSet::from([Ok("grant"), Err("grant_used")]));
    assert_eq!(used_rows(&auth, "ok").len(), 1);
}

#[tokio::test]
async fn a_revoked_grant_is_refused() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (text, id) = grant(&auth, &admin, json!({"group": "backups"}));
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id), "the positive control");
    assert!(auth.auth().operator_grant_revoke(&admin.who.caller, &admin.who.actor, &id, &Source::default()).expect("the revoke"));
    assert_eq!(backups_now(&auth, &token, Some(&text)), reauth("grant_revoked"));
}

#[tokio::test]
async fn a_grant_of_another_user_is_refused() {
    let auth = TestAuth::start(patch()).await;
    let (owner, other) = (superuser(&auth).await, superuser(&auth).await);
    let (_, owner_token) = token_of(&auth, &owner.user).await;
    let (_, other_token) = token_of(&auth, &other.user).await;
    let (text, id) = grant(&auth, &owner, json!({"group": "backups", "singleUse": true}));
    assert_eq!(backups_now(&auth, &other_token, Some(&text)), reauth("grant_other_user"));
    assert_eq!(backups_now(&auth, &owner_token, Some(&text)), passed(&id), "the owner's grant stays unused");
}

#[tokio::test]
async fn an_ended_grant_is_refused() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (text, id) = grant(&auth, &admin, json!({"group": "backups"}));
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id), "the positive control");
    let signed_out = auth.http().with_bearer(&admin.signed.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(signed_out.status, 204);
    assert_eq!(backups_now(&auth, &token, Some(&text)), reauth("grant_ended"));
}

/// Fail closed: the user of a grant must be enabled and a superuser at the time of the use. The `ended_at` of the
/// row is not enough. The test writes the end marks back to NULL after the change, so only the users row refuses.
#[tokio::test]
async fn a_grant_of_a_disabled_or_demoted_user_is_refused() {
    let auth = TestAuth::start(patch()).await;
    // The server keeps one enabled superuser, so a spare one lets the test change the others.
    auth.make_superuser().await;
    for (field, expected) in [("disabled", Err(("reauth_required", Some("grant_ended")))), ("superuser", Err(("forbidden", None)))] {
        let admin = superuser(&auth).await;
        let (_, token) = token_of(&auth, &admin.user).await;
        let (text, id) = grant(&auth, &admin, json!({"group": "backups"}));
        assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id), "{field}: the positive control");
        let users = ferrobase_data::CollectionName::parse("users").expect("users");
        let value = ferrobase_data::Value::Bool(field == "disabled");
        let set = [(field.to_string(), value)].into_iter().collect();
        let op = ferrobase_data::Op::Update { collection: users, id: admin.user.id.clone().into(), set };
        auth.database().system_write(vec![op], |_| Ok(())).expect("the change of the user");
        auth.user_changes_settled().await;
        test_write(&auth, "UPDATE _operator_grants SET ended_at = NULL, ended_reason = NULL WHERE id = ?1", &id);
        test_write(&auth, "UPDATE _sessions SET ended_at = NULL, ended_reason = NULL WHERE id = ?1", &admin.signed.session);
        assert_eq!(backups_now(&auth, &token, Some(&text)), expected, "{field}");
    }
}

/// Fail closed: a grant whose users row is gone does not pass. The delete triggers remove the grant with the user, so
/// the test write keeps a copy of the grant row and puts it back.
#[tokio::test]
async fn a_grant_with_no_users_row_is_refused() {
    let auth = TestAuth::start(patch()).await;
    auth.make_superuser().await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (text, id) = grant(&auth, &admin, json!({"group": "backups"}));
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id), "the positive control");
    let (grant_id, user) = (id.clone(), admin.user.id.clone());
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("CREATE TEMP TABLE kept_grant AS SELECT * FROM _operator_grants WHERE id = ?1", [&grant_id])?;
            tx.execute("DELETE FROM users WHERE id = ?1", [&user])?;
            tx.execute("INSERT INTO _operator_grants SELECT * FROM kept_grant", [])?;
            tx.execute("DROP TABLE kept_grant", [])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the test write");
    auth.user_changes_settled().await;
    let users: i64 = {
        let user = admin.user.id.clone();
        auth.database()
            .auth_read(move |conn| conn.query_row("SELECT count(*) FROM users WHERE id = ?1", [user], |row| row.get(0)))
            .expect("the count")
    };
    assert_eq!(users, 0, "the users row is gone");
    assert_eq!(backups_now(&auth, &token, Some(&text)), reauth("grant_ended"));
}

/// Fail closed with `api.tokenStepUp = off`: a token needs the scope `admin`, and its user must be a superuser now.
/// The route checks both first (ruling 3). This check refuses also when a route skips them.
#[tokio::test]
async fn with_token_step_up_off_a_token_still_needs_admin_and_a_superuser() {
    let auth = TestAuth::start(patch().set("api.tokenStepUp", "off")).await;
    auth.make_superuser().await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    assert_eq!(backups_now(&auth, &token, None), Ok("notRequired".into()), "the positive control");
    let read_text = auth.api_token(&admin.user, &["read"]).await;
    let read_caller = auth.auth().bearer(Some(&read_text)).await.expect("the caller of the token");
    let read_actor = auth.auth().api_token_actor(&read_caller).expect("the read").expect("a live token");
    let read_only = Who { caller: read_caller, actor: read_actor };
    assert_eq!(backups_now(&auth, &read_only, None), Err(("insufficient_scope", None)));
    let users = ferrobase_data::CollectionName::parse("users").expect("users");
    let set = [("superuser".to_string(), ferrobase_data::Value::Bool(false))].into_iter().collect();
    let op = ferrobase_data::Op::Update { collection: users, id: admin.user.id.clone().into(), set };
    auth.database().system_write(vec![op], |_| Ok(())).expect("the demotion");
    auth.user_changes_settled().await;
    let actor = auth.auth().api_token_actor(&token.caller).expect("the read").expect("a live token");
    let demoted = Who { caller: token.caller.clone(), actor };
    assert_eq!(backups_now(&auth, &demoted, None), Err(("forbidden", None)));
}

#[tokio::test]
async fn an_impersonation_session_is_not_allowed() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let target = auth.make_user("owner").await;
    let signed = auth.impersonation_session(&target, &admin.user).await;
    let caller =
        Caller { user: UserId::from(target.id.clone()), session: signed.session.clone(), kind: SessionKind::Impersonation, scopes: None };
    let actor = auth.auth().actor_of(&signed.session).expect("the read").expect("a live session");
    let who = Who { caller, actor };
    assert_eq!(backups_now(&auth, &who, None), Err(("not_allowed", None)));
    let (text, _) = grant(&auth, &admin, json!({"group": "backups"}));
    assert_eq!(backups_now(&auth, &who, Some(&text)), Err(("not_allowed", None)));
    assert_eq!(outcome(auth.auth().operator_grant_scope(&who.caller, &text).map(|_| StepUpProof::Session)), Err(("not_allowed", None)));
}

#[tokio::test]
async fn with_token_step_up_off_a_token_needs_no_grant() {
    let auth = TestAuth::start(patch().set("api.tokenStepUp", "off")).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    assert_eq!(backups_now(&auth, &token, None), Ok("notRequired".into()));
    assert_eq!(backups_now(&auth, &token, Some("fb_grant_x")), reauth("grant_unknown"), "a bad header is never ignored");
    let (text, id) = grant(&auth, &admin, json!({"group": "backups"}));
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id), "a good header is used");
    assert_eq!(check(&auth, &token, "backups", "now", StepUpNeed::SessionOnly, None), reauth("session_only"));
    assert_eq!(check(&auth, &token, "backups", "now", StepUpNeed::SessionOnly, Some(&text)), reauth("session_only"));
    assert_eq!(check(&auth, &admin.who, "backups", "now", StepUpNeed::SessionOnly, None), Ok("session".into()));
    auth.clock().advance(11 * MINUTE);
    assert_eq!(backups_now(&auth, &admin.who, None), Err(("reauth_required", None)), "a session still needs its proof");
}

#[tokio::test]
async fn without_a_grant_a_token_is_refused_and_writes_no_event() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    assert_eq!(backups_now(&auth, &token, None), reauth("grant_missing"));
    assert_eq!(check(&auth, &token, "backups", "now", StepUpNeed::SessionOnly, None), reauth("session_only"));
    let operator: Vec<_> = auth.events().into_iter().filter(|event| event.event.starts_with("operator.")).collect();
    assert!(operator.is_empty(), "{operator:?}");
}

#[tokio::test]
async fn a_text_of_another_form_is_unknown() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (token_text, token) = token_of(&auth, &admin.user).await;
    let (text, id) = grant(&auth, &admin, json!({"group": "backups"}));
    let wrong_secret = format!("{}{}", &text[..text.len() - 43], "A".repeat(43));
    let longer = format!("{text}A");
    for header in ["", "fb_grant_x", token_text.as_str(), wrong_secret.as_str(), longer.as_str()] {
        assert_eq!(backups_now(&auth, &token, Some(header)), reauth("grant_unknown"), "{header:?}");
        let scope = auth.auth().operator_grant_scope(&token.caller, header).map(|_| StepUpProof::Session);
        assert_eq!(outcome(scope), reauth("grant_unknown"), "the scope read of {header:?}");
    }
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id), "the positive control");
    // No event holds a grant text or its secret.
    let secret = &text[text.len() - 43..];
    for event in auth.events() {
        assert!(!event.detail.to_string().contains(secret), "{event:?}");
    }
}

#[tokio::test]
async fn refused_uses_write_bounded_events() {
    // The window (5 minutes) is longer than the moves of the clock in this test.
    let auth = TestAuth::start(patch().set("auth.throttle.accountFailures", "3").set("auth.throttle.windowMinutes", "5")).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (once, once_id) = grant(&auth, &admin, json!({"group": "backups", "singleUse": true}));
    let (restore, restore_id) = grant(&auth, &admin, json!({"group": "restore"}));
    let (short, short_id) = grant(&auth, &admin, json!({"group": "backups", "fn": "now", "minutes": 1}));
    assert_eq!(backups_now(&auth, &token, Some(&once)), passed(&once_id));
    assert_eq!(backups_now(&auth, &token, Some(&once)), reauth("grant_used"));
    assert_eq!(backups_now(&auth, &token, Some(&restore)), reauth("grant_other_scope"));
    auth.clock().advance(2 * MINUTE);
    assert_eq!(backups_now(&auth, &token, Some(&short)), reauth("grant_expired"));
    let rows = used_rows(&auth, "reauth_required");
    let seen: BTreeSet<(String, String)> = rows
        .iter()
        .map(|row| {
            (row.detail["reason"].as_str().unwrap_or_default().to_string(), row.detail["grantId"].as_str().unwrap_or_default().to_string())
        })
        .collect();
    let expected = BTreeSet::from([
        ("grant_used".to_string(), once_id),
        ("grant_other_scope".to_string(), restore_id),
        ("grant_expired".to_string(), short_id),
    ]);
    assert_eq!(seen, expected);
    assert!(rows.iter().all(|row| row.detail["group"] == "backups" && row.detail["fn"] == "now"), "{rows:?}");
    assert!(rows.iter().all(|row| row.api_token.as_deref() == Some(token.caller.session.as_str())), "{rows:?}");
    // Past the bound, the newest refused row counts the rest.
    assert_eq!(backups_now(&auth, &token, Some(&once)), reauth("grant_used"));
    assert_eq!(backups_now(&auth, &token, Some("fb_grant_x")), reauth("grant_unknown"));
    let rows = used_rows(&auth, "reauth_required");
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[2].detail["count"], 2, "{rows:?}");
    assert_eq!(used_rows(&auth, "ok").len(), 1);
}

#[tokio::test]
async fn a_grant_verifies_after_a_restart() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (text, id) = grant(&auth, &admin, json!({"group": "backups", "singleUse": true}));
    let auth = auth.restart().await;
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id));
    assert_eq!(backups_now(&auth, &token, Some(&text)), reauth("grant_used"));
}

#[tokio::test]
async fn the_scope_read_uses_nothing() {
    let auth = TestAuth::start(patch()).await;
    let admin = superuser(&auth).await;
    let (_, token) = token_of(&auth, &admin.user).await;
    let (text, id) = grant(&auth, &admin, json!({"group": "backups", "fn": "now", "singleUse": true}));
    for _ in 0..2 {
        let view = auth.auth().operator_grant_scope(&token.caller, &text).expect("the scope");
        assert_eq!(
            (view.id.as_str(), view.group.as_str(), view.function.as_deref(), view.single_use),
            (id.as_str(), "backups", Some("now"), true)
        );
    }
    assert!(events_named(&auth, "operator.grant.used").is_empty(), "the scope read writes no event");
    assert_eq!(backups_now(&auth, &token, Some(&text)), passed(&id));
    let after = auth.auth().operator_grant_scope(&token.caller, &text).map(|_| StepUpProof::Session);
    assert_eq!(outcome(after), reauth("grant_used"));
    let other = superuser(&auth).await;
    let (_, other_token) = token_of(&auth, &other.user).await;
    let (theirs, _) = grant(&auth, &other, json!({"group": "backups"}));
    let foreign = auth.auth().operator_grant_scope(&token.caller, &theirs).map(|_| StepUpProof::Session);
    assert_eq!(outcome(foreign), reauth("grant_other_user"));
    assert!(auth.auth().operator_grant_scope(&other_token.caller, &theirs).is_ok(), "the positive control");
}
