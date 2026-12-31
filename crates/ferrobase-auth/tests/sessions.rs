//! Access tokens, refresh tokens and sessions (spec 7, 8, 9.4, 12.1, 15.1): the rotation, the grace time, reuse, the
//! checks of an access token, a new database id, the limits of a session, the ended-session set after a restart, and
//! the capture mailer. No test waits on real time: the server's clock is a `TestClock` that the test moves.
use std::{
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    sync::{Arc, Mutex},
    time::Duration,
};

use data_encoding::BASE64URL_NOPAD;
use ferrobase_auth::{
    AuthAuthenticator, Request,
    http::address::limit_key,
    keys::SigningKeys,
    mail::{CaptureMailer, Mail, MailKind, Mailer},
    test_support::{Reply, SettingsPatch, TEST_PUBLIC_URL, TestAuth, generation_of},
    throttle::{LimitClass, ThrottleKey},
    token::{AccessClaims, sign_access},
};
use ferrobase_data::{Clock as _, SessionKindValue, SessionValues, WriteError, replace_database_id};
use ferrobase_sync::{
    auth::{AuthRefusal, Authenticator as _, Binding, Identity, SessionKind},
    test_support::HANG_GUARD,
};
use hmac::{Hmac, Mac as _};
use serde_json::{Value, json};
use sha2::Sha256;

const REFRESH: &str = "/api/auth/refresh";
const WHOAMI: &str = "/api/auth/_test/whoami";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

/// R3 with a refresh token in the body (a native app).
async fn refresh(auth: &TestAuth, token: &str) -> Reply {
    auth.http().post(REFRESH, &json!({"refreshToken": token})).await
}

/// The test route that calls `Auth::bearer`.
async fn whoami(auth: &TestAuth, access: &str) -> Reply {
    auth.http().with_bearer(access).post(WHOAMI, &json!({})).await
}

fn refresh_token_of(reply: &Reply) -> String {
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()["refreshToken"].as_str().unwrap_or_else(|| panic!("no refreshToken: {reply:?}")).to_string()
}

/// Spec 8 and spec 28 `refresh_rotates`: refresh with A gets B; after the grace time, A gets `invalid_refresh`.
#[tokio::test]
async fn refresh_rotates() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let first = auth.sign_in(&user).await;
    assert!(first.refresh_token.starts_with("fb_rt_"), "{}", first.refresh_token);
    let reply = refresh(&auth, &first.refresh_token).await;
    let second = refresh_token_of(&reply);
    assert_ne!(second, first.refresh_token);
    let body = reply.json();
    assert_eq!(body["session"]["id"], first.session.as_str(), "the same session");
    assert_eq!(body["user"]["id"], user.id.as_str());
    let access = body["accessToken"].as_str().expect("accessToken");
    assert_eq!(whoami(&auth, access).await.status, 200, "the new access token works");
    // B is used, so B is confirmed; then A is past its late window.
    refresh_token_of(&refresh(&auth, &second).await);
    auth.clock().advance(Duration::from_secs(61));
    let old = refresh(&auth, &first.refresh_token).await;
    assert_eq!((old.status, code(&old).as_str()), (401, "invalid_refresh"), "{old:?}");
    // A token that matches no row is `invalid_refresh` too.
    let unknown = refresh(&auth, "fb_rt_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").await;
    assert_eq!((unknown.status, code(&unknown).as_str()), (401, "invalid_refresh"));
}

/// Spec 8 and spec 28 `refresh_reuse_ends_session` (the HTTP part): B is confirmed by its use; after the late window,
/// a request with A ends the session; then C is refused too, and the session's access token is `session_ended`.
#[tokio::test]
async fn refresh_reuse_ends_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let first = auth.sign_in(&user).await;
    let reply = refresh(&auth, &first.refresh_token).await;
    let second = refresh_token_of(&reply);
    let access = reply.json()["accessToken"].as_str().expect("accessToken").to_string();
    // The positive control: B works now (and gives C).
    let third = refresh_token_of(&refresh(&auth, &second).await);
    // The socket part (plan Task 15): an open socket of the session.
    let (mut socket, ready) = auth.socket(&access).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    auth.clock().advance(Duration::from_secs(61));
    // A is the anchor that the use of B closed, after its late window: reuse.
    let reuse = refresh(&auth, &first.refresh_token).await;
    assert_eq!((reuse.status, code(&reuse).as_str()), (401, "invalid_refresh"));
    assert_eq!(socket.close_before_pong().await, Some(4003), "the open socket of the session closes");
    let current = refresh(&auth, &third).await;
    assert_eq!((current.status, code(&current).as_str()), (401, "invalid_refresh"), "the thief's token is refused too");
    let used = whoami(&auth, &access).await;
    assert_eq!((used.status, code(&used).as_str()), (401, "session_ended"));
    // The event `session.reuse` names the session; it is written in the transaction of the end.
    let reuses: Vec<_> = auth.events().into_iter().filter(|event| event.event == "session.reuse").collect();
    assert_eq!(reuses.len(), 1, "{reuses:?}");
    assert_eq!(reuses[0].session.as_deref(), Some(first.session.as_str()));
    assert_eq!(reuses[0].user.as_deref(), Some(user.id.as_str()));
    assert_eq!(reuses[0].detail["session"], first.session.as_str());
    // Another session of the same user is not touched.
    let other = auth.sign_in(&user).await;
    assert_eq!(whoami(&auth, &other.access_token).await.status, 200);
}

/// Spec 8 and spec 28 `refresh_grace` (review 9, item 2): A again inside 60 s is one replay. It gets back exactly the
/// pair that was made for A (a lost answer), with no event; the cookie case sets the same cookie again. A second use of
/// A is reuse.
#[tokio::test]
async fn refresh_grace() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    // The body case: the owner's retry after a lost answer works one time.
    let first = auth.sign_in(&user).await;
    let lost = refresh(&auth, &first.refresh_token).await;
    let second = refresh_token_of(&lost);
    auth.clock().advance(Duration::from_secs(10));
    let retry = refresh(&auth, &first.refresh_token).await;
    assert_eq!(refresh_token_of(&retry), second, "the same refresh token");
    assert_eq!(retry.json()["accessToken"], lost.json()["accessToken"], "the same access token");
    assert_eq!(retry.json()["expiresAt"], lost.json()["expiresAt"]);
    assert_eq!(whoami(&auth, retry.json()["accessToken"].as_str().expect("accessToken")).await.status, 200);
    assert!(auth.events().iter().all(|event| event.event != "session.reuse"), "no event for a replay");
    // The session goes on with B.
    let third = refresh_token_of(&refresh(&auth, &second).await);
    assert!(![first.refresh_token.as_str(), second.as_str()].contains(&third.as_str()), "a new rotation");
    // The cookie case: a browser.
    let browser = auth.http().with_origin(TEST_PUBLIC_URL);
    let signed = browser.post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    let cookie_a = cookie_value(&signed).expect("a cookie");
    let rotated = browser.clone().with_cookie(&format!("__Host-fb_refresh={cookie_a}")).post(REFRESH, &json!({})).await;
    assert_eq!(rotated.status, 200, "{rotated:?}");
    let cookie_b = cookie_value(&rotated).expect("a new cookie");
    assert_ne!(cookie_a, cookie_b);
    auth.clock().advance(Duration::from_secs(5));
    let grace = browser.clone().with_cookie(&format!("__Host-fb_refresh={cookie_a}")).post(REFRESH, &json!({})).await;
    assert_eq!(grace.status, 200, "{grace:?}");
    assert_eq!(cookie_value(&grace).as_deref(), Some(cookie_b.as_str()), "the same cookie again: {grace:?}");
    assert!(grace.json().get("refreshToken").is_none(), "a browser never gets the token in the body");
    assert_eq!(grace.json()["accessToken"], rotated.json()["accessToken"]);
    // The browser's current cookie still works.
    let current = browser.with_cookie(&format!("__Host-fb_refresh={cookie_b}")).post(REFRESH, &json!({})).await;
    assert_eq!(current.status, 200, "{current:?}");
}

/// Review 9, item 1 (probe `r1`): a thief rotates two times with a stolen token; the owner's use of the old token
/// after its late window is reuse of the family, and the session ends, so the thief's newest token is refused.
#[tokio::test]
async fn reuse_after_two_rotations_ends_the_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let stolen_b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    let thief_reply = refresh(&auth, &stolen_b).await;
    let thief_c = refresh_token_of(&thief_reply);
    let thief_access = thief_reply.json()["accessToken"].as_str().expect("accessToken").to_string();
    auth.clock().advance(Duration::from_secs(61));
    let owner = refresh(&auth, &signed.refresh_token).await;
    assert_eq!((owner.status, code(&owner).as_str()), (401, "invalid_refresh"));
    let thief = refresh(&auth, &thief_c).await;
    assert_eq!((thief.status, code(&thief).as_str()), (401, "invalid_refresh"), "the session ended: {thief:?}");
    let used = whoami(&auth, &thief_access).await;
    assert_eq!((used.status, code(&used).as_str()), (401, "session_ended"));
    // Inside the late window a token two rotations old is a late copy: refused, and the session lives. After the
    // window it is reuse.
    let signed = auth.sign_in(&user).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    let c = refresh_token_of(&refresh(&auth, &b).await);
    let late = refresh(&auth, &signed.refresh_token).await;
    assert_eq!((late.status, code(&late).as_str()), (409, "refresh_superseded"), "{late:?}");
    let d = refresh_token_of(&refresh(&auth, &c).await);
    auth.clock().advance(Duration::from_secs(61));
    let old = refresh(&auth, &signed.refresh_token).await;
    assert_eq!(code(&old), "invalid_refresh");
    assert_eq!(code(&refresh(&auth, &d).await), "invalid_refresh", "the session ended");
}

/// Review 9, item 2 (probe `r2`), with G114: in the grace time a thief with the previous token gets one replay, the pair
/// that the owner has already; the next use makes a new candidate. The owner's use of B confirms B, so the thief's
/// candidate is dead, and its use ends the session.
#[tokio::test]
async fn grace_allows_one_replay() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let owner = refresh(&auth, &signed.refresh_token).await;
    let owner_b = refresh_token_of(&owner);
    let first = refresh(&auth, &signed.refresh_token).await;
    assert_eq!(refresh_token_of(&first), owner_b, "the replay gives no new token");
    let thief_c = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    assert_ne!(thief_c, owner_b, "the second post is a reissue");
    refresh_token_of(&refresh(&auth, &owner_b).await);
    let thief = refresh(&auth, &thief_c).await;
    assert_eq!((thief.status, code(&thief).as_str()), (401, "invalid_refresh"), "{thief:?}");
    assert_eq!(reuse_causes(&auth), [(signed.session.clone(), "dead_pair".to_string())], "one event, for the dead token");
}

/// The ruling after Task 10 (spec 8): the replay limit of the grace time is per channel. Browser tabs race on the same
/// cookie, so the cookie may replay 5 times; a body token replays one time. Each replay gets the same pair, and one more
/// replay than the channel allows makes a new pair (G114).
#[tokio::test]
async fn grace_replays_per_channel() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let browser = auth.http().with_origin(TEST_PUBLIC_URL);
    let with_cookie = |cookie: &str| browser.clone().with_cookie(&format!("__Host-fb_refresh={cookie}"));
    // Three tabs send cookie A at the same time: one rotates, the two others replay, and all three stay signed in.
    let signed = browser.post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    let cookie_a = cookie_value(&signed).expect("a cookie");
    let tab_1 = with_cookie(&cookie_a).post(REFRESH, &json!({})).await;
    let tab_2 = with_cookie(&cookie_a).post(REFRESH, &json!({})).await;
    let tab_3 = with_cookie(&cookie_a).post(REFRESH, &json!({})).await;
    let cookie_b = cookie_value(&tab_1).expect("a new cookie");
    for tab in [&tab_1, &tab_2, &tab_3] {
        assert_eq!(tab.status, 200, "{tab:?}");
        assert_eq!(cookie_value(tab).as_deref(), Some(cookie_b.as_str()), "the same pair: {tab:?}");
        assert_eq!(tab.json()["accessToken"], tab_1.json()["accessToken"]);
    }
    // Replays 3 to 5 of the cookie work too; the sixth gets a new pair.
    for _ in 3..=5 {
        let replay = with_cookie(&cookie_a).post(REFRESH, &json!({})).await;
        assert_eq!(cookie_value(&replay).as_deref(), Some(cookie_b.as_str()), "{replay:?}");
    }
    let sixth = with_cookie(&cookie_a).post(REFRESH, &json!({})).await;
    assert_eq!(sixth.status, 200, "{sixth:?}");
    assert_ne!(cookie_value(&sixth).expect("a cookie"), cookie_b, "a new pair");
    // The access token of B works, and its use confirms B (G114 R4): it comes after the replays, because from then on
    // cookie A is a late copy.
    assert_eq!(whoami(&auth, &access_of(&tab_1)).await.status, 200);
    assert_superseded(&with_cookie(&cookie_a).post(REFRESH, &json!({})).await);
    // The body channel: one replay works; the second makes a new pair.
    let native = auth.sign_in(&user).await;
    let b = refresh_token_of(&refresh(&auth, &native.refresh_token).await);
    assert_eq!(refresh_token_of(&refresh(&auth, &native.refresh_token).await), b, "the one replay");
    assert_ne!(refresh_token_of(&refresh(&auth, &native.refresh_token).await), b, "a new pair");
    assert_eq!(reuse_causes(&auth), []);
}

/// A count of a private table: `sql` is a constant of the test with one bound value.
fn count(auth: &TestAuth, sql: &'static str, value: &str) -> i64 {
    let value = value.to_string();
    auth.database().auth_read(move |conn| conn.query_row(sql, [value], |row| row.get(0))).expect("the count")
}

/// Review 10, item 3 (probe F1), with the ruling after Task 11: a session keeps no row for each rotation (its family key
/// verifies each generation), and still knows a token of a long-gone generation: its use is reuse, and the session ends.
#[tokio::test]
async fn the_family_keeps_no_row_per_rotation_and_knows_older_tokens() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let mut tokens = vec![signed.refresh_token.clone()];
    for _ in 0..60 {
        let next = refresh_token_of(&refresh(&auth, tokens.last().expect("a token")).await);
        tokens.push(next);
    }
    let tables = count(&auth, "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1", "_refresh_tokens");
    assert_eq!(tables, 0, "no table of per-generation rows");
    assert_eq!(count(&auth, "SELECT count(*) FROM _sessions WHERE id = ?1", &signed.session), 1, "one row for the session");
    auth.clock().advance(Duration::from_secs(61));
    // The first token is older than the kept rows.
    let oldest = refresh(&auth, &tokens[0]).await;
    assert_eq!((oldest.status, code(&oldest).as_str()), (401, "invalid_refresh"), "{oldest:?}");
    let newest = refresh(&auth, tokens.last().expect("a token")).await;
    assert_eq!((newest.status, code(&newest).as_str()), (401, "invalid_refresh"), "the session ended: {newest:?}");
    let reuses: Vec<_> = auth.events().into_iter().filter(|event| event.event == "session.reuse").collect();
    assert_eq!(reuses.len(), 1, "{reuses:?}");
    assert_eq!(reuses[0].session.as_deref(), Some(signed.session.as_str()));
}

/// The ruling after Task 11 (spec 8): the secret of each generation is derived from the session's family key, so the
/// server verifies a token of any generation exactly. A made-up token (the session id and a generation are public, the
/// secret is not) is `invalid_refresh` and the session goes on, also for a generation older than any bound. A real
/// token of an old generation is reuse, and the session ends. The family key goes with the end of the session.
#[tokio::test]
async fn an_old_generation_is_reuse_only_when_its_secret_verifies() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let mut tokens = vec![signed.refresh_token.clone()];
    for _ in 0..60 {
        let next = refresh_token_of(&refresh(&auth, tokens.last().expect("a token")).await);
        tokens.push(next);
    }
    auth.clock().advance(Duration::from_secs(61));
    let reuses = |auth: &TestAuth| auth.events().into_iter().filter(|event| event.event == "session.reuse").count();
    // Made-up tokens: generations 0 and 5 (older than 50 rotations), 30, 59 (the previous one), 60 (the current one)
    // and 61 (a generation that the session never gave).
    for generation in [0, 5, 30, 59, 60, 61] {
        let made_up = format!("fb_rt_{}.{generation}.{}", signed.session, "A".repeat(43));
        let reply = refresh(&auth, &made_up).await;
        assert_eq!((reply.status, code(&reply).as_str()), (401, "invalid_refresh"), "generation {generation}: {reply:?}");
        assert_eq!(reuses(&auth), 0, "a made-up token of generation {generation} does not end the session");
    }
    let family_keys = |auth: &TestAuth| {
        count(auth, "SELECT count(*) FROM _sessions WHERE id = ?1 AND family_key IS NOT NULL AND ended_at IS NULL", &signed.session)
    };
    assert_eq!(family_keys(&auth), 1, "the live session has its sealed family key");
    // The session goes on: the current token rotates.
    let current = refresh_token_of(&refresh(&auth, tokens.last().expect("a token")).await);
    auth.clock().advance(Duration::from_secs(61));
    // A real token of an old generation verifies: reuse, and the session ends.
    let old = refresh(&auth, &tokens[3]).await;
    assert_eq!((old.status, code(&old).as_str()), (401, "invalid_refresh"), "{old:?}");
    assert_eq!(reuses(&auth), 1, "the real old token is reuse");
    assert_eq!(code(&refresh(&auth, &current).await), "invalid_refresh", "the session ended");
    assert_eq!(family_keys(&auth), 0, "the family key is erased with the session");
    assert_eq!(
        count(&auth, "SELECT count(*) FROM _sessions WHERE id = ?1 AND family_key IS NULL", &signed.session),
        1,
        "the ended row stays, with no family key"
    );
}

/// Review 11, item 1: the generation of a refresh token is decimal with no leading zero and no sign. A real token
/// whose generation is written another way (`00`, `+0`) is unknown: `invalid_refresh`, and the session goes on.
#[tokio::test]
async fn a_generation_in_another_form_is_unknown() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let secret = signed.refresh_token.rsplit('.').next().expect("the secret").to_string();
    for generation in ["00", "+0", "0 ", "-0"] {
        let other = format!("fb_rt_{}.{generation}.{secret}", signed.session);
        let reply = refresh(&auth, &other).await;
        assert_eq!((reply.status, code(&reply).as_str()), (401, "invalid_refresh"), "generation {generation:?}: {reply:?}");
    }
    let reuses = auth.events().into_iter().filter(|event| event.event == "session.reuse").count();
    assert_eq!(reuses, 0, "another form of a generation ends no session");
    // The positive control: the token as it was given rotates.
    refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
}

/// Review 10, item 4: a sealed grace pair goes at the end of its grace time (the trim erases it), and a pair is never
/// used after its grace time, also when the clock went back after the rotation.
#[tokio::test]
async fn a_grace_pair_ends_with_its_grace_time() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    let pairs = |auth: &TestAuth| count(auth, "SELECT count(*) FROM _sessions WHERE id = ?1 AND grace_pair IS NOT NULL", &signed.session);
    assert_eq!(pairs(&auth), 1, "the pair of the rotation");
    auth.clock().advance(Duration::from_secs(61));
    auth.auth().trim().expect("the trim");
    assert_eq!(pairs(&auth), 0, "the trim erased the pair");
    // A clock that goes back after a rotation does not stretch the grace time.
    let signed = auth.sign_in(&user).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    let now = auth.clock().now_ms();
    auth.clock().set(now - 60 * 60 * 1000);
    auth.clock().advance(Duration::from_secs(40));
    let late = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    assert_ne!(late, b, "not the sealed pair: a new candidate");
    let causes: Vec<Value> = events_of(&auth, "session.reissue").into_iter().map(|detail| detail["cause"].clone()).collect();
    assert_eq!(causes, [json!("anchor_after_window")]);
}

/// Review 9, item 6: R4 ends each session whose credential it gets: the bearer's session and the session of a refresh
/// token in the body; the cookie's session and the body's session.
#[tokio::test]
async fn sign_out_ends_each_presented_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let by_bearer = auth.sign_in(&user).await;
    let by_body = auth.sign_in(&user).await;
    let kept = auth.sign_in(&user).await;
    let out =
        auth.http().with_bearer(&by_bearer.access_token).post("/api/auth/sign-out", &json!({"refreshToken": by_body.refresh_token})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_eq!(code(&whoami(&auth, &by_bearer.access_token).await), "session_ended");
    assert_eq!(code(&whoami(&auth, &by_body.access_token).await), "session_ended");
    assert_eq!(code(&refresh(&auth, &by_body.refresh_token).await), "invalid_refresh");
    assert_eq!(whoami(&auth, &kept.access_token).await.status, 200, "a session with no credential in the request stays");
    // The cookie and the body.
    let browser = auth.http().with_origin(TEST_PUBLIC_URL);
    let signed = browser.post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    let cookie = cookie_value(&signed).expect("a cookie");
    let browser_access = signed.json()["accessToken"].as_str().expect("accessToken").to_string();
    let out = browser
        .with_cookie(&format!("__Host-fb_refresh={cookie}"))
        .post("/api/auth/sign-out", &json!({"refreshToken": kept.refresh_token}))
        .await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_eq!(code(&whoami(&auth, &browser_access).await), "session_ended");
    assert_eq!(code(&whoami(&auth, &kept.access_token).await), "session_ended");
    // A bearer that does not verify, with a valid body token: the body's session ends.
    let last = auth.sign_in(&user).await;
    let out = auth.http().with_bearer("not-a-token").post("/api/auth/sign-out", &json!({"refreshToken": last.refresh_token})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_eq!(code(&whoami(&auth, &last.access_token).await), "session_ended");
}

/// The value of the refresh cookie that an answer sets.
fn cookie_value(reply: &Reply) -> Option<String> {
    let line = reply.header("set-cookie")?;
    let first = line.split(';').next()?;
    first.strip_prefix("__Host-fb_refresh=").map(str::to_string)
}

/// A JWT with a header and claims of the test's own choice, signed with the server's signing key.
fn signed_token(auth: &TestAuth, header: &Value, claims: &Value) -> String {
    let input =
        format!("{}.{}", BASE64URL_NOPAD.encode(header.to_string().as_bytes()), BASE64URL_NOPAD.encode(claims.to_string().as_bytes()));
    let signature = auth.auth().keys().sign(input.as_bytes()).1;
    format!("{input}.{}", BASE64URL_NOPAD.encode(&signature))
}

/// G114 (spec test 26): a token that the server's keys signed with the claims of a good token but no `gen` is
/// `invalid_token`, over HTTP and on the socket. So is a `gen` below 0. The positive control is `gen` 0.
#[tokio::test]
async fn access_token_without_gen_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let now = auth.clock().now_ms() / 1000;
    let header = json!({"alg": "EdDSA", "typ": "at+jwt", "kid": auth.auth().keys().signer_kid()});
    let without = json!({
        "iss": TEST_PUBLIC_URL,
        "aud": auth.database().database_id().expect("the id").to_string(),
        "sub": user.id,
        "sid": signed.session,
        "knd": "user",
        "iat": now,
        "exp": now + 600,
    });
    let token = signed_token(&auth, &header, &without);
    let reply = whoami(&auth, &token).await;
    assert_eq!(reply.status, 401, "no gen: {reply:?}");
    assert_eq!(code(&reply), "invalid_token");
    let (mut client, answer) = auth.socket(&token).await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_token")), "{answer}");
    assert_eq!(client.close_code().await, Some(4002));
    let mut claims = without;
    claims["gen"] = json!(-1);
    let reply = whoami(&auth, &signed_token(&auth, &header, &claims)).await;
    assert_eq!(reply.status, 401, "gen -1: {reply:?}");
    assert_eq!(code(&reply), "invalid_token");
    claims["gen"] = json!(0);
    let reply = whoami(&auth, &signed_token(&auth, &header, &claims)).await;
    assert_eq!(reply.status, 200, "gen 0: {reply:?}");
}

/// G114 (spec 4.1): the access token of a sign-in has the generation 0, and the one of a rotation has the new one.
#[tokio::test]
async fn access_tokens_carry_the_pair_generation() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    assert_eq!(generation_of(&signed.access_token), Some(0));
    let reply = refresh(&auth, &signed.refresh_token).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let access = reply.json()["accessToken"].as_str().expect("accessToken").to_string();
    assert_eq!(generation_of(&access), Some(1));
}

/// Spec 7.1 and spec 28 `access_token_claims` (the HTTP part): each token that another server, another algorithm or a
/// change made is `invalid_token`, and a past `exp` is `token_expired`. The positive control is a right token.
#[tokio::test]
async fn access_token_claims() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let ok = whoami(&auth, &signed.access_token).await;
    assert_eq!(ok.status, 200, "{ok:?}");
    assert_eq!(ok.json()["user"], user.id.as_str());
    assert_eq!(ok.json()["session"], signed.session.as_str());
    let keys = auth.auth().keys();
    let kid = keys.signer_kid();
    let now = auth.clock().now_ms() / 1000;
    let database_id = auth.database().database_id().expect("the id").to_string();
    let claims = |iss: &str, aud: &str, exp: i64| AccessClaims {
        iss: iss.to_string(),
        aud: aud.to_string(),
        sub: user.id.clone(),
        sid: signed.session.clone(),
        generation: 0,
        knd: "user".to_string(),
        iat: now,
        exp,
    };
    // The positive control of the hand-made tokens: the right claims, signed by the server.
    let right = sign_access(keys, &claims(TEST_PUBLIC_URL, &database_id, now + 600));
    assert_eq!(whoami(&auth, &right).await.status, 200);
    let header = json!({"alg": "EdDSA", "typ": "at+jwt", "kid": kid});
    let good_claims = serde_json::to_value(claims(TEST_PUBLIC_URL, &database_id, now + 600)).expect("claims");
    // The positive control of `signed_token`: the right header text, written by the test.
    assert_eq!(whoami(&auth, &signed_token(&auth, &header, &good_claims)).await.status, 200);
    let public = keys.public_key(&kid).expect("the public key");
    let hs256 = {
        let input = format!(
            "{}.{}",
            BASE64URL_NOPAD.encode(json!({"alg": "HS256", "typ": "at+jwt", "kid": kid}).to_string().as_bytes()),
            BASE64URL_NOPAD.encode(good_claims.to_string().as_bytes())
        );
        let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(&public).expect("a key");
        mac.update(input.as_bytes());
        format!("{input}.{}", BASE64URL_NOPAD.encode(&mac.finalize().into_bytes()))
    };
    let none = format!(
        "{}.{}.",
        BASE64URL_NOPAD.encode(json!({"alg": "none", "typ": "at+jwt", "kid": kid}).to_string().as_bytes()),
        BASE64URL_NOPAD.encode(good_claims.to_string().as_bytes())
    );
    let changed = {
        let parts: Vec<&str> = signed.access_token.split('.').collect();
        let mut payload: Value = serde_json::from_slice(&BASE64URL_NOPAD.decode(parts[1].as_bytes()).expect("b64")).expect("json");
        payload["sub"] = json!(ferrobase_data::test_id("mallory"));
        format!("{}.{}.{}", parts[0], BASE64URL_NOPAD.encode(payload.to_string().as_bytes()), parts[2])
    };
    let cases: Vec<(&str, String, &str)> = vec![
        ("another aud", sign_access(keys, &claims(TEST_PUBLIC_URL, "12345", now + 600)), "invalid_token"),
        ("another iss", sign_access(keys, &claims("https://other.example.test", &database_id, now + 600)), "invalid_token"),
        ("another typ", signed_token(&auth, &json!({"alg": "EdDSA", "typ": "JWT", "kid": kid}), &good_claims), "invalid_token"),
        ("alg none", none, "invalid_token"),
        ("HS256 with the public key as the secret", hs256, "invalid_token"),
        (
            "an unknown kid",
            signed_token(&auth, &json!({"alg": "EdDSA", "typ": "at+jwt", "kid": "AAAAAAAA"}), &good_claims),
            "invalid_token",
        ),
        ("a changed payload", changed, "invalid_token"),
        (
            "a past exp",
            sign_access(keys, &AccessClaims { iat: now - 600, ..claims(TEST_PUBLIC_URL, &database_id, now - 1) }),
            "token_expired",
        ),
        ("an exp of now (no leeway)", sign_access(keys, &claims(TEST_PUBLIC_URL, &database_id, now)), "token_expired"),
        ("not a JWT", "abc".to_string(), "invalid_token"),
        ("four parts", format!("{}.x", signed.access_token), "invalid_token"),
        // Review 9, item 5: a life longer than the longest token life (60 minutes of impersonation), an `exp` before
        // `iat`, and an empty `sub` or `sid`.
        ("a life of 3601 s", sign_access(keys, &claims(TEST_PUBLIC_URL, &database_id, now + 3601)), "invalid_token"),
        (
            "an exp before iat",
            sign_access(keys, &AccessClaims { iat: now + 10, ..claims(TEST_PUBLIC_URL, &database_id, now + 5) }),
            "invalid_token",
        ),
        (
            "an empty sub",
            sign_access(keys, &AccessClaims { sub: String::new(), ..claims(TEST_PUBLIC_URL, &database_id, now + 600) }),
            "invalid_token",
        ),
        (
            "an empty sid",
            sign_access(keys, &AccessClaims { sid: String::new(), ..claims(TEST_PUBLIC_URL, &database_id, now + 600) }),
            "invalid_token",
        ),
        // Review 10, item 6: the kind of the session is a claim with two values.
        (
            "an unknown knd",
            sign_access(keys, &AccessClaims { knd: "api_token".into(), ..claims(TEST_PUBLIC_URL, &database_id, now + 600) }),
            "invalid_token",
        ),
    ];
    // The positive control of the life: exactly 3600 s passes.
    assert_eq!(whoami(&auth, &sign_access(keys, &claims(TEST_PUBLIC_URL, &database_id, now + 3600))).await.status, 200);
    assert!(!cases.is_empty());
    for (what, token, expected) in cases {
        let reply = whoami(&auth, &token).await;
        assert_eq!((reply.status, code(&reply).as_str()), (401, expected), "{what}: {reply:?}");
    }
    // The access token of a sign-in expires after `auth.accessTokenSeconds`.
    auth.clock().advance(Duration::from_secs(600));
    let expired = whoami(&auth, &signed.access_token).await;
    assert_eq!((expired.status, code(&expired).as_str()), (401, "token_expired"));
}

/// Spec 10: a token that names a `kid` that the server does not hold loads the keys again, at most one time in 10 s.
/// The keys come from another connection, as another server process would add them.
#[tokio::test]
async fn unknown_kid_reloads_keys() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let clock: Arc<dyn ferrobase_data::Clock> = Arc::new(auth.clock().clone());
    let other = SigningKeys::load(auth.database(), &auth.auth().master(), clock).expect("the keys");
    let now = auth.clock().now_ms() / 1000;
    let database_id = auth.database().database_id().expect("the id").to_string();
    let claims = AccessClaims {
        iss: TEST_PUBLIC_URL.to_string(),
        aud: database_id,
        sub: user.id.clone(),
        sid: signed.session.clone(),
        generation: 0,
        knd: "user".to_string(),
        iat: now,
        exp: now + 600,
    };
    let second = other.rotate(auth.database(), &auth.auth().master()).expect("a key");
    assert!(auth.auth().keys().public_key(&second).is_none(), "not loaded yet");
    let token = sign_access(&other, &claims);
    assert_eq!(whoami(&auth, &token).await.status, 200, "the unknown kid loads the keys");
    assert_eq!(auth.auth().keys().signer_kid(), second);
    // Review 10, item 8: the limit is per kid. A token with a kid that no key has takes its load; 1 s later a new real
    // key still loads for its own kid.
    auth.clock().advance(Duration::from_secs(1));
    let bogus =
        signed_token(&auth, &json!({"alg": "EdDSA", "typ": "at+jwt", "kid": "BOGUSKID"}), &serde_json::to_value(&claims).expect("json"));
    assert_eq!(code(&whoami(&auth, &bogus).await), "invalid_token");
    auth.clock().advance(Duration::from_secs(1));
    let third_kid = other.rotate(auth.database(), &auth.auth().master()).expect("a key");
    let third = sign_access(&other, &claims);
    assert_eq!(whoami(&auth, &third).await.status, 200, "another kid loads, also inside the 10 s of the bogus kid");
    assert!(auth.auth().keys().public_key(&third_kid).is_some());
    // At most one load in 1 s in all: a fourth key in the same second waits for the next second.
    let fourth_kid = other.rotate(auth.database(), &auth.auth().master()).expect("a key");
    let fourth = sign_access(&other, &claims);
    let refused = whoami(&auth, &fourth).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "invalid_token"), "at most one load in 1 s");
    auth.clock().advance(Duration::from_secs(1));
    assert_eq!(whoami(&auth, &fourth).await.status, 200, "1 s later");
    assert!(auth.auth().keys().public_key(&fourth_kid).is_some());
}

/// Spec 7.1 and spec 28: after `ferrobase data new-id` (a new database id) and a restart, an old access token is
/// `invalid_token` (its `aud` is the old id); the session stays, so its refresh token still works.
#[tokio::test]
async fn new_database_id_refuses_old_access_tokens() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    auth.database().with_writer(|conn| replace_database_id(conn).map(|_| ())).expect("the writer").expect("a new id");
    let auth = auth.restart().await;
    let old = whoami(&auth, &signed.access_token).await;
    assert_eq!((old.status, code(&old).as_str()), (401, "invalid_token"));
    let reply = refresh(&auth, &signed.refresh_token).await;
    refresh_token_of(&reply);
    assert_eq!(whoami(&auth, reply.json()["accessToken"].as_str().expect("accessToken")).await.status, 200);
}

/// Spec 8 and spec 28 `session_limits`: a refresh after 30 idle days, and after 180 days from the sign-in, is refused.
#[tokio::test]
async fn session_limits() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    // The idle limit; the positive control is a refresh one second before it.
    let idle = auth.sign_in(&user).await;
    auth.clock().advance(30 * DAY - Duration::from_secs(1));
    let kept = refresh_token_of(&refresh(&auth, &idle.refresh_token).await);
    auth.clock().advance(30 * DAY);
    let refused = refresh(&auth, &kept).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "invalid_refresh"), "after 30 idle days");
    // The absolute limit: a refresh each 29 days keeps the session until day 180.
    let long = auth.sign_in(&user).await;
    let mut token = long.refresh_token;
    for step in 1..=6 {
        auth.clock().advance(29 * DAY);
        token = refresh_token_of(&refresh(&auth, &token).await);
        assert!(step * 29 < 180);
    }
    auth.clock().advance(29 * DAY);
    let refused = refresh(&auth, &token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "invalid_refresh"), "after 180 days");
}

/// G114 spec 4.3: a session end deletes the dead pairs of the session, and those of no other session.
#[tokio::test]
async fn a_session_end_deletes_its_dead_pairs() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let ended = auth.sign_in(&user).await;
    let live = auth.sign_in(&user).await;
    let sessions = [ended.session.clone(), live.session.clone()];
    auth.database()
        .system_write(Vec::new(), move |tx| {
            for session in sessions {
                tx.execute("INSERT INTO _session_dead_pairs (session, low, high, until) VALUES (?1, 1, 1, 1)", [session])?;
            }
            Ok::<(), WriteError>(())
        })
        .expect("the dead pairs");
    let out = auth.http().with_bearer(&ended.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    let left: Vec<String> = auth
        .database()
        .auth_read(|conn| {
            conn.prepare("SELECT session FROM _session_dead_pairs")?.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("read");
    assert_eq!(left, [live.session]);
}

/// G114 spec 4.3: the secrets reset of a stopped server ends each session, so no dead pair stays.
#[tokio::test]
async fn a_secrets_reset_deletes_the_dead_pairs() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let session = auth.sign_in(&user).await.session;
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("INSERT INTO _session_dead_pairs (session, low, high, until) VALUES (?1, 1, 1, 1)", [session])?;
            Ok::<(), WriteError>(())
        })
        .expect("the dead pair");
    let stopped = auth.stop().await;
    // Another key in place of the old one: the key is lost. The write keeps the mode of the file.
    std::fs::write(stopped.data_dir().join("secret.key"), [3_u8; 32]).expect("the key file");
    let (db, clock) = stopped.open_database();
    ferrobase_auth::ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset");
    let left: Vec<String> = db
        .auth_read(|conn| {
            conn.prepare("SELECT session FROM _session_dead_pairs")?.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("read");
    assert_eq!(left, Vec::<String>::new());
}

/// Spec 9.4 and spec 28 `ended_set_after_restart` (the HTTP part): a session ends, the server restarts, and the
/// session's access token is refused before its `exp`. A session that did not end still works.
#[tokio::test]
async fn ended_set_after_restart() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let ended = auth.sign_in(&user).await;
    let live = auth.sign_in(&user).await;
    let out = auth.http().with_bearer(&ended.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    let refused = whoami(&auth, &ended.access_token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "session_ended"));
    let auth = auth.restart().await;
    let refused = whoami(&auth, &ended.access_token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "session_ended"), "after the restart");
    assert_eq!(whoami(&auth, &live.access_token).await.status, 200, "the live session");
    // The socket part (plan Task 15): a `hello` with the ended session's token is refused; the live one opens.
    let (mut socket, answer) = auth.socket(&ended.access_token).await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("session_ended")), "{answer}");
    assert_eq!(socket.close_code().await, Some(4003));
    assert_eq!(auth.socket(&live.access_token).await.1["t"], "ready");
}

/// A live `_sessions` row of `user` with the kind text `kind`, and `package` and `reason`, written by a system write of
/// the test: the id of the session.
fn write_session(auth: &TestAuth, user: &str, kind: &str, package: Option<&str>, reason: Option<&str>) -> String {
    let id = format!("session-{kind}");
    let now = auth.clock().now_ms();
    let expires_at = now + i64::try_from(DAY.as_millis()).expect("a day in milliseconds");
    let row = (id.clone(), user.to_string(), kind.to_string(), package.map(str::to_string), reason.map(str::to_string));
    auth.database()
        .system_write(Vec::new(), move |tx| {
            let seq: i64 = tx.query_row("UPDATE _session_seq SET last = last + 1 WHERE one = 1 RETURNING last", [], |r| r.get(0))?;
            let (id, user, kind, package, reason) = row;
            if package.is_none() && reason.is_none() {
                // A row of no package names neither column, so it is written the same way on a table of any shape.
                tx.execute(
                    "INSERT INTO _sessions (id, user, kind, method, created_at, last_used_at, proved_at, expires_at, user_agent, \
                     ip, tokens_until, seq) VALUES (?1, ?2, ?3, 'password', ?4, ?4, 0, ?5, '', '', ?5, ?6)",
                    rusqlite::params![id, user, kind, now, expires_at, seq],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO _sessions (id, user, kind, package, reason, method, created_at, last_used_at, proved_at, \
                     expires_at, user_agent, ip, tokens_until, seq) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 'package', ?6, ?6, 0, ?7, '', '', ?7, ?8)",
                    rusqlite::params![id, user, kind, package, reason, now, expires_at, seq],
                )?;
            }
            Ok::<(), WriteError>(())
        })
        .expect("the session row");
    id
}

/// An access token of the session `session` of `user` whose claim `knd` is `kind`, signed by the server.
fn access_of_kind(auth: &TestAuth, user: &str, session: &str, kind: &str) -> String {
    let now = auth.clock().now_ms() / 1000;
    let claims = AccessClaims {
        iss: TEST_PUBLIC_URL.to_string(),
        aud: auth.database().database_id().expect("the id").to_string(),
        sub: user.to_string(),
        sid: session.to_string(),
        generation: 0,
        knd: kind.to_string(),
        iat: now,
        exp: now + 600,
    };
    sign_access(auth.auth().keys(), &claims)
}

/// The package-sessions plan, Task 1: a `_sessions` row whose kind text is not one of the four kinds is refused on
/// each path that reads the kind (fail closed): the socket recheck of its binding, an access token that names the
/// kind, and `Auth::bearer`. It is never a session of kind `user`.
#[tokio::test]
async fn a_session_row_of_an_unknown_kind_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let authenticator = AuthAuthenticator::new(auth.auth().clone());
    // The positive control: a row of kind `user`, written the same way, gives an identity.
    let good = write_session(&auth, &user.id, "user", None, None);
    assert!(authenticator.recheck(&Binding::Session { id: good, generation: 0 }).is_ok(), "a row of kind user");
    let bogus = write_session(&auth, &user.id, "bogus", None, None);
    let rechecked = authenticator.recheck(&Binding::Session { id: bogus.clone(), generation: 0 }).map(|identity| identity.kind);
    assert_eq!(rechecked, Err(AuthRefusal::InvalidToken), "the recheck of a row of an unknown kind");
    let token = access_of_kind(&auth, &user.id, &bogus, "bogus");
    let authenticated = authenticator.authenticate(&token).map(|identity| identity.kind);
    assert_eq!(authenticated, Err(AuthRefusal::InvalidToken), "an access token of an unknown kind");
    let refused = whoami(&auth, &token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "invalid_token"), "{refused:?}");
}

/// The identity of a package session of `user` by the recheck of its binding and by an access token of kind
/// `package`; both must be the kind `package` with the package and the reason of the row.
fn assert_package_identity(auth: &TestAuth, user: &str, session: &str) {
    let authenticator = AuthAuthenticator::new(auth.auth().clone());
    let wanted = SessionValues {
        kind: SessionKindValue::Package,
        mfa: false,
        package: Some("demo".to_string()),
        reason: Some("demo visit".to_string()),
    };
    let rechecked =
        authenticator.recheck(&Binding::Session { id: session.to_string(), generation: 0 }).expect("the recheck of a package row");
    assert_eq!((rechecked.kind, rechecked.mfa), (SessionKind::Package, false));
    assert_eq!(rechecked.user.session, wanted, "the recheck");
    assert_eq!(rechecked.user.id.as_str(), user);
    let token = access_of_kind(auth, user, session, "package");
    let authenticated = authenticator.authenticate(&token).expect("an access token of kind package");
    assert_eq!((authenticated.kind, authenticated.mfa), (SessionKind::Package, false));
    assert_eq!(authenticated.user.session, wanted, "the access token");
}

/// The package-sessions plan, Task 1: a row of kind `package` gives an identity of kind `package`, with no MFA, and the
/// session values of the rules carry its package and reason.
#[tokio::test]
async fn a_package_row_gives_the_kind_package() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let session = write_session(&auth, &user.id, "package", Some("demo"), Some("demo visit"));
    assert_package_identity(&auth, &user.id, &session);
    // An access token that names another kind than the row is refused.
    let token = access_of_kind(&auth, &user.id, &session, "user");
    let refused = AuthAuthenticator::new(auth.auth().clone()).authenticate(&token).map(|identity| identity.kind);
    assert_eq!(refused, Err(AuthRefusal::InvalidToken), "a token of kind user on a package row");
    // A package session never has MFA, also when its row says that a second factor was proved.
    let id = session.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE _sessions SET mfa_at = 1 WHERE id = ?1", [id])?;
            Ok::<(), WriteError>(())
        })
        .expect("the mfa mark");
    let rechecked =
        AuthAuthenticator::new(auth.auth().clone()).recheck(&Binding::Session { id: session, generation: 0 }).expect("the recheck");
    assert_eq!((rechecked.mfa, rechecked.user.session.mfa), (false, false), "a package row with mfa_at");
}

/// The package-sessions plan, Task 1, and Global Constraint 5: the kind, the package and the reason are in the row, so
/// a restart keeps them.
#[tokio::test]
async fn a_package_row_survives_a_restart() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let session = write_session(&auth, &user.id, "package", Some("demo"), Some("demo visit"));
    assert_package_identity(&auth, &user.id, &session);
    let auth = auth.restart().await;
    assert_package_identity(&auth, &user.id, &session);
}

/// A writer for the log lines of one test.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn mail(n: usize) -> Mail {
    Mail::auth(
        format!("user{n}@example.test"),
        MailKind::Reset,
        format!("subject {n}"),
        format!("text {n}"),
        None,
        Some(format!("https://app.example.test/reset#token=fb_reset_{n}")),
    )
}

/// Spec 15.1 and the capture mailer: a warning at start; `<data>/captured-mail.jsonl` with mode 0600 and one JSON
/// line for each mail; the last 100 mails in memory, so the 101st drops the first.
#[test]
fn capture_mailer() {
    let dir = ferrobase_testlog::private_tempdir();
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt().with_writer(move || writer.clone()).with_ansi(false).finish();
    let mailer = tracing::subscriber::with_default(subscriber, || CaptureMailer::new(dir.path())).expect("a mailer");
    let logged = String::from_utf8(lines.0.lock().expect("lock").clone()).expect("text");
    assert!(logged.contains("WARN") && logged.contains("captured"), "a warning at start: {logged}");
    for n in 0..101 {
        mailer.send(mail(n)).expect("sent");
    }
    let path = dir.path().join("captured-mail.jsonl");
    let mode = std::fs::metadata(&path).expect("the file").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let text = std::fs::read_to_string(&path).expect("the file");
    let rows: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).expect("a JSON line")).collect();
    assert_eq!(rows.len(), 101);
    assert_eq!(
        rows[0],
        json!({"to": "user0@example.test", "kind": "reset", "subject": "subject 0", "text": "text 0", "link": "https://app.example.test/reset#token=fb_reset_0"})
    );
    let last = mailer.last();
    assert_eq!(last.len(), 100);
    assert_eq!(last[0].to, "user1@example.test", "the 101st mail dropped the first");
    assert_eq!(last[99].to, "user100@example.test");
    // A second mailer on the same directory appends, and the mode stays 0600.
    let again = CaptureMailer::new(dir.path()).expect("a mailer");
    again.send(mail(200)).expect("sent");
    assert_eq!(std::fs::read_to_string(&path).expect("the file").lines().count(), 102);
    // A file that another tool opened with a wider mode is made 0600 again.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("open");
    file.flush().expect("flush");
    drop(CaptureMailer::new(dir.path()).expect("a mailer"));
    assert_eq!(std::fs::metadata(&path).expect("the file").permissions().mode() & 0o777, 0o600);
}

/// The detail of each event `name`, in the order of the rows.
fn events_of(auth: &TestAuth, name: &str) -> Vec<Value> {
    auth.events().into_iter().filter(|event| event.event == name).map(|event| event.detail).collect()
}

/// The session and the cause of each `session.reuse`.
fn reuse_causes(auth: &TestAuth) -> Vec<(String, String)> {
    events_of(auth, "session.reuse")
        .into_iter()
        .map(|detail| (detail["session"].as_str().expect("session").to_string(), detail["cause"].as_str().unwrap_or("none").to_string()))
        .collect()
}

/// The generation that the text of a refresh token names.
fn refresh_generation(token: &str) -> i64 {
    token.split('.').nth(1).and_then(|text| text.parse().ok()).unwrap_or_else(|| panic!("no generation: {token}"))
}

fn access_of(reply: &Reply) -> String {
    reply.json()["accessToken"].as_str().unwrap_or_else(|| panic!("no accessToken: {reply:?}")).to_string()
}

/// The state of a session row: `generation`, `high_generation`, `anchor_low`.
fn generations_of_row(auth: &TestAuth, session: &str) -> (i64, i64, Option<i64>) {
    let session = session.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row("SELECT generation, high_generation, anchor_low FROM _sessions WHERE id = ?1", [session], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
        })
        .expect("the session row")
}

fn assert_reuse(reply: &Reply) {
    assert_eq!((reply.status, code(reply).as_str()), (401, "invalid_refresh"), "{reply:?}");
}

fn assert_superseded(reply: &Reply) {
    assert_eq!((reply.status, code(reply).as_str()), (409, "refresh_superseded"), "{reply:?}");
}

async fn after(auth: &TestAuth, seconds: u64, token: &str) -> Reply {
    auth.clock().advance(Duration::from_secs(seconds));
    refresh(auth, token).await
}

/// A signed-in member on a server with `patch`.
async fn started(patch: SettingsPatch) -> (TestAuth, ferrobase_auth::test_support::TestUser, ferrobase_auth::test_support::Signed) {
    let auth = TestAuth::start(patch).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    (auth, user, signed)
}

/// G114 test 1: the answer of the rotation is lost, and the client comes back after the grace time: a new candidate.
#[tokio::test]
async fn lost_answer_after_grace_reissues() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let lost = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    let again = refresh_token_of(&after(&auth, 61, &signed.refresh_token).await);
    assert_ne!(again, lost);
    assert_eq!(
        events_of(&auth, "session.reissue"),
        [json!({"session": signed.session, "generation": 2, "reissues": 1, "cause": "anchor_after_window"})]
    );
}

/// G114 test 2: two stops 10 s apart, a third request 20 s after the first.
#[tokio::test]
async fn two_stops_then_third_use() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(refresh_token_of(&after(&auth, 10, &signed.refresh_token).await), b, "the replay");
    let c = refresh_token_of(&after(&auth, 10, &signed.refresh_token).await);
    assert_ne!(c, b);
}

/// G114 test 3: the client's retry after its request timeout is inside the window.
#[tokio::test]
async fn retry_after_client_timeout_replays() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let first = refresh(&auth, &signed.refresh_token).await;
    let retry = after(&auth, 25, &signed.refresh_token).await;
    assert_eq!(refresh_token_of(&retry), refresh_token_of(&first));
    assert_eq!(access_of(&retry), access_of(&first));
}

/// G114 test 5 (N1): a late copy of A after the window does not kill the candidate that the client holds.
#[tokio::test]
async fn reissue_keeps_held_candidate() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    let c = refresh_token_of(&after(&auth, 61, &signed.refresh_token).await);
    let d_reply = refresh(&auth, &b).await;
    let d = refresh_token_of(&d_reply);
    let d_generation = generation_of(&access_of(&d_reply)).expect("gen");
    assert!(d_generation > refresh_generation(&c), "{d_generation}");
    let session = signed.session.clone();
    let row: (i64, Vec<u8>) = auth
        .database()
        .auth_read(move |conn| {
            conn.query_row("SELECT generation, refresh_hash FROM _sessions WHERE id = ?1", [session], |row| Ok((row.get(0)?, row.get(1)?)))
        })
        .expect("the session row");
    assert_eq!(row, (d_generation, <Sha256 as sha2::Digest>::digest(d.as_bytes()).to_vec()));
    assert_reuse(&refresh(&auth, &c).await);
    assert_eq!(reuse_causes(&auth), [(signed.session, "dead_pair".to_string())]);
}

/// G114 test 5a (N1, P1): each mint is above each earlier one, and a dead candidate never comes back.
#[tokio::test]
async fn generation_never_minted_twice() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(generations_of_row(&auth, &signed.session), (1, 1, Some(1)));
    let c = refresh_token_of(&after(&auth, 61, &signed.refresh_token).await);
    assert_eq!(generations_of_row(&auth, &signed.session), (2, 2, Some(1)));
    // B is confirmed, C dies, and D is the candidate of the anchor B.
    let d = refresh_token_of(&refresh(&auth, &b).await);
    assert_eq!(refresh_generation(&d), 3);
    assert_eq!(generations_of_row(&auth, &signed.session), (3, 3, Some(3)), "anchor_low is D: C is no candidate");
    let e = refresh_token_of(&after(&auth, 61, &b).await);
    assert_eq!(refresh_generation(&e), 4);
    assert_eq!(generations_of_row(&auth, &signed.session), (4, 4, Some(3)));
    assert_reuse(&refresh(&auth, &c).await);
    assert_eq!(reuse_causes(&auth), [(signed.session, "dead_pair".to_string())]);
}

/// G114 test 8: a refresh token of a candidate confirms it; then A inside the late window is a late copy.
#[tokio::test]
async fn refresh_confirms() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    let c = refresh_token_of(&refresh(&auth, &b).await);
    assert_superseded(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(reuse_causes(&auth), []);
    refresh_token_of(&refresh(&auth, &c).await);
}

/// G114 test 9 (M1): a rotation keeps the late window, two slots hold two anchors, and a third confirmation takes the
/// slot with the earlier end.
#[tokio::test]
async fn rotation_keeps_late_window() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let a = signed.refresh_token.clone();
    let b = refresh_token_of(&refresh(&auth, &a).await);
    let c = refresh_token_of(&refresh(&auth, &b).await);
    assert_superseded(&refresh(&auth, &a).await);
    let d = refresh_token_of(&after(&auth, 1, &c).await);
    assert_superseded(&refresh(&auth, &a).await);
    assert_superseded(&refresh(&auth, &b).await);
    let e = refresh_token_of(&after(&auth, 1, &d).await);
    assert_superseded(&refresh(&auth, &b).await);
    assert_superseded(&refresh(&auth, &c).await);
    // The positive control of the slot choice: the slot of A, the earlier end, was taken.
    assert_reuse(&refresh(&auth, &a).await);
    assert_reuse(&refresh(&auth, &e).await);
    assert_eq!(reuse_causes(&auth), [(signed.session, "old".to_string())]);
}

/// G114 R15: a use of the old anchor after its late window is reuse.
#[tokio::test]
async fn late_anchor_after_its_window_is_reuse() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    refresh_token_of(&refresh(&auth, &b).await);
    assert_reuse(&after(&auth, 60, &signed.refresh_token).await);
    assert_eq!(reuse_causes(&auth), [(signed.session, "after_confirm".to_string())]);
}

fn cap_of(seconds: &str) -> SettingsPatch {
    SettingsPatch::default().set("auth.refreshPreviousMaxSeconds", seconds)
}

/// G114 test 11 (M4, M5): the edges of the cap.
#[tokio::test]
async fn cap_edges() {
    let (auth, user, signed) = started(cap_of("90")).await;
    refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    refresh_token_of(&after(&auth, 89, &signed.refresh_token).await);
    // The window of that candidate crosses the end of the cap: no replay after the cap.
    assert_reuse(&after(&auth, 1, &signed.refresh_token).await);
    let second = auth.sign_in(&user).await;
    refresh_token_of(&refresh(&auth, &second.refresh_token).await);
    assert_reuse(&after(&auth, 90, &second.refresh_token).await);
    assert_eq!(reuse_causes(&auth), [(signed.session, "after_cap".to_string()), (second.session, "after_cap".to_string())]);

    // A cap below the grace time acts as the grace time.
    let (auth, user, signed) = started(cap_of("30")).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(refresh_token_of(&after(&auth, 59, &signed.refresh_token).await), b, "a replay");
    let second = auth.sign_in(&user).await;
    refresh_token_of(&refresh(&auth, &second.refresh_token).await);
    assert_reuse(&after(&auth, 60, &second.refresh_token).await);

    // Cap 0: the window and its replays only.
    let (auth, _, signed) = started(cap_of("0")).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(refresh_token_of(&refresh(&auth, &signed.refresh_token).await), b, "the one replay");
    assert_reuse(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(reuse_causes(&auth), [(signed.session, "after_cap".to_string())]);

    // Grace 0: strict rotation, also when the clock went back.
    let (auth, user, signed) = started(SettingsPatch::default().set("auth.refreshGraceSeconds", "0")).await;
    refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    let pairs = count(&auth, "SELECT count(*) FROM _sessions WHERE id = ?1 AND grace_pair IS NOT NULL", &signed.session);
    assert_eq!(pairs, 0, "no sealed pair");
    assert_reuse(&refresh(&auth, &signed.refresh_token).await);
    let second = auth.sign_in(&user).await;
    refresh_token_of(&refresh(&auth, &second.refresh_token).await);
    auth.clock().set(auth.clock().now_ms() - 1000);
    assert_reuse(&refresh(&auth, &second.refresh_token).await);
    assert_eq!(reuse_causes(&auth), [(signed.session, "after_cap".to_string()), (second.session, "after_cap".to_string())]);
}

/// G114 test 12: a lower cap applies at once to an open anchor.
#[tokio::test]
async fn cap_lowered_applies_at_once() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    let auth = auth.stop().await.with_settings(cap_of("90")).start().await.unwrap_or_else(|(message, _)| panic!("{message}"));
    assert_reuse(&after(&auth, 100, &signed.refresh_token).await);
    assert_eq!(reuse_causes(&auth), [(signed.session, "after_cap".to_string())]);
}

/// G114 test 13: three reissues, then the next need is reuse.
#[tokio::test]
async fn reissue_limit() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    for _ in 0..3 {
        refresh_token_of(&after(&auth, 61, &signed.refresh_token).await);
    }
    let reissues: Vec<Value> = events_of(&auth, "session.reissue").into_iter().map(|detail| detail["reissues"].clone()).collect();
    assert_eq!(reissues, [json!(1), json!(2), json!(3)]);
    assert_reuse(&after(&auth, 61, &signed.refresh_token).await);
    assert_eq!(reuse_causes(&auth), [(signed.session, "reissue_limit".to_string())]);
}

/// G114 test 14 (section 10): the ninth live dead row ends the session.
#[tokio::test]
async fn dead_rows_limit() {
    let (auth, _, signed) = started(SettingsPatch::default().set("auth.accessTokenSeconds", "3600")).await;
    let rows = |auth: &TestAuth| count(auth, "SELECT count(*) FROM _session_dead_pairs WHERE session = ?1", &signed.session);
    let mut anchor = signed.refresh_token.clone();
    refresh_token_of(&refresh(&auth, &anchor).await);
    for cycle in 1..=5 {
        let middle = refresh_token_of(&after(&auth, 61, &anchor).await);
        refresh_token_of(&after(&auth, 61, &anchor).await);
        let used = refresh(&auth, &middle).await;
        if cycle < 5 {
            refresh_token_of(&used);
            assert_eq!(rows(&auth), 2 * cycle);
        } else {
            assert_reuse(&used);
        }
        anchor = middle;
    }
    assert_eq!(reuse_causes(&auth), [(signed.session.clone(), "dead_rows_limit".to_string())]);
    assert_eq!(rows(&auth), 0, "the end of the session deletes its rows");
    let reason = count(&auth, "SELECT count(*) FROM _sessions WHERE id = ?1 AND ended_reason = 'reuse'", &signed.session);
    assert_eq!(reason, 1);
}

/// The browser of a signed-in member: the client and the cookie of the sign-in.
async fn signed_browser(auth: &TestAuth) -> (ferrobase_auth::test_support::HttpClient, String, String) {
    let user = auth.make_user("member").await;
    let browser = auth.http().with_origin(TEST_PUBLIC_URL);
    let signed = browser.post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    (browser, cookie_value(&signed).expect("a cookie"), access_of(&signed))
}

async fn cookie_refresh(browser: &ferrobase_auth::test_support::HttpClient, cookie: &str) -> Reply {
    browser.clone().with_cookie(&format!("__Host-fb_refresh={cookie}")).post(REFRESH, &json!({})).await
}

/// G114 test 15: the sixth cookie replay of a window is a reissue with a new cookie.
#[tokio::test]
async fn cookie_replays_then_reissue() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (browser, a, _) = signed_browser(&auth).await;
    let b = cookie_value(&cookie_refresh(&browser, &a).await).expect("a cookie");
    for _ in 0..5 {
        assert_eq!(cookie_value(&cookie_refresh(&browser, &a).await).as_deref(), Some(b.as_str()));
    }
    let sixth = cookie_refresh(&browser, &a).await;
    assert_eq!(sixth.status, 200, "{sixth:?}");
    assert_ne!(cookie_value(&sixth).expect("a cookie"), b);
    assert_eq!(reuse_causes(&auth), []);
}

/// G114 test 16 (R14): `refresh_superseded` does not clear the cookie.
#[tokio::test]
async fn superseded_keeps_cookie() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (browser, a, _) = signed_browser(&auth).await;
    let b = cookie_value(&cookie_refresh(&browser, &a).await).expect("a cookie");
    assert_eq!(cookie_refresh(&browser, &b).await.status, 200);
    let late = cookie_refresh(&browser, &a).await;
    assert_superseded(&late);
    assert_eq!(late.header("set-cookie"), None, "{late:?}");
}

/// G114 test 16 (R18): a cookie that names an ended session is not cleared, and writes no event.
#[tokio::test]
async fn ended_session_cookie_not_cleared() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (browser, a, access) = signed_browser(&auth).await;
    let out = auth.http().with_bearer(&access).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    let events = auth.events().len();
    let refused = cookie_refresh(&browser, &a).await;
    assert_reuse(&refused);
    assert_eq!(refused.header("set-cookie"), None, "{refused:?}");
    assert_eq!(auth.events().len(), events);
}

/// G114 test 16: a cookie whose secret does not verify, and a cookie of a session that this request ends, are cleared.
#[tokio::test]
async fn invalid_cookie_cleared() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (browser, a, _) = signed_browser(&auth).await;
    let session = a.strip_prefix("fb_rt_").and_then(|rest| rest.split('.').next()).expect("a session").to_string();
    let cleared = |reply: &Reply| {
        assert_reuse(reply);
        assert!(reply.header("set-cookie").is_some_and(|line| line.contains("Max-Age=0")), "{reply:?}");
    };
    cleared(&cookie_refresh(&browser, &format!("fb_rt_{session}.0.{}", "A".repeat(43))).await);
    let b = cookie_value(&cookie_refresh(&browser, &a).await).expect("a cookie");
    assert_eq!(cookie_refresh(&browser, &b).await.status, 200);
    auth.clock().advance(Duration::from_secs(61));
    cleared(&cookie_refresh(&browser, &a).await);
}

/// The master key rotation of the control socket.
async fn rotate_master(auth: &TestAuth) {
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
}

/// G114 test 22 (R10): a master key rotation erased the sealed pair: a reissue with its own cause.
#[tokio::test]
async fn master_rotation_then_anchor_reissues() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    rotate_master(&auth).await;
    assert_ne!(refresh_token_of(&refresh(&auth, &signed.refresh_token).await), b);
    assert_eq!(
        events_of(&auth, "session.reissue"),
        [json!({"session": signed.session, "generation": 2, "reissues": 1, "cause": "master_rotation"})]
    );
}

/// G114 test 16a (N3): the causes of a reissue.
#[tokio::test]
async fn reissue_cause() {
    let (auth, user, signed) = started(SettingsPatch::default()).await;
    refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    refresh_token_of(&after(&auth, 61, &signed.refresh_token).await);
    let second = auth.sign_in(&user).await;
    refresh_token_of(&refresh(&auth, &second.refresh_token).await);
    rotate_master(&auth).await;
    refresh_token_of(&refresh(&auth, &second.refresh_token).await);
    let causes: std::collections::BTreeSet<String> =
        events_of(&auth, "session.reissue").into_iter().map(|detail| detail["cause"].as_str().expect("a cause").to_string()).collect();
    assert_eq!(causes, ["anchor_after_window".to_string(), "master_rotation".to_string()].into());
}

/// G114 test 17 (M3): one event for each late window; the first late copy is free in class T, the next ones count.
#[tokio::test]
async fn late_refresh_event_once() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let b = refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    refresh_token_of(&refresh(&auth, &b).await);
    let address = ThrottleKey::Address(limit_key(std::net::IpAddr::from([127, 0, 0, 1])));
    let counted = || auth.auth().throttle().count_for_tests(LimitClass::T, &address);
    let before = counted();
    assert_superseded(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(counted(), before, "the first late copy does not count");
    assert_superseded(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(counted(), before + 1);
    assert_eq!(events_of(&auth, "session.late_refresh"), [json!({"session": signed.session, "generation": 0})]);
}

/// G114 test 21: two uses of the anchor at once after the window make one candidate.
#[tokio::test]
async fn parallel_anchor_uses_one_reissue() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    auth.clock().advance(Duration::from_secs(61));
    let (one, two) = tokio::join!(refresh(&auth, &signed.refresh_token), refresh(&auth, &signed.refresh_token));
    assert_eq!(refresh_token_of(&one), refresh_token_of(&two));
    assert_eq!(events_of(&auth, "session.reissue").len(), 1);
}

/// What a data route does with `access`: `AuthAuthenticator::authenticate`.
fn data_route(auth: &TestAuth, access: &str) -> Result<Identity, AuthRefusal> {
    AuthAuthenticator::new(auth.auth().clone()).authenticate(access)
}

/// Waits until one more confirmation write was attempted.
async fn attempted(attempts: &mut tokio::sync::watch::Receiver<u64>) {
    tokio::time::timeout(HANG_GUARD, attempts.changed()).await.expect("a confirmation write is attempted").expect("the service runs");
}

/// The `anchor_generation` of a session row: null once a candidate is confirmed.
fn anchor_of(auth: &TestAuth, session: &str) -> Option<i64> {
    let session = session.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT anchor_generation FROM _sessions WHERE id = ?1", [session], |row| row.get(0)))
        .expect("the session row")
}

/// The binding of a socket that the access token `access` of `session` opened.
fn binding_of(session: &str, access: &str) -> Binding {
    Binding::Session { id: session.to_string(), generation: generation_of(access).expect("gen") }
}

/// A rotation whose answer is lost and a reissue after it: the candidates B and C, as (refresh, access).
async fn two_candidates(auth: &TestAuth, anchor: &str) -> [(String, String); 2] {
    let first = refresh(auth, anchor).await;
    let b = (refresh_token_of(&first), access_of(&first));
    let second = after(auth, 61, anchor).await;
    [b, (refresh_token_of(&second), access_of(&second))]
}

/// Each path of an access token refuses `access` of `session` as `invalid_token`.
async fn assert_access_refused(auth: &TestAuth, session: &str, access: &str) {
    assert_eq!(data_route(auth, access).map(|identity| identity.binding), Err(AuthRefusal::InvalidToken), "a data route");
    let recheck = AuthAuthenticator::new(auth.auth().clone()).recheck(&binding_of(session, access));
    assert_eq!(recheck.map(|identity| identity.binding), Err(AuthRefusal::InvalidToken), "a socket recheck");
    let (mut socket, answer) = auth.socket(access).await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_token")), "a socket bind: {answer}");
    assert_eq!(socket.close_code().await, Some(4002));
    let reply = whoami(auth, access).await;
    assert_eq!((reply.status, code(&reply).as_str()), (401, "invalid_token"), "bearer: {reply:?}");
}

/// G114 test 4: the first candidate that is used wins, whichever it is.
#[tokio::test]
async fn first_confirmed_wins() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    for winner in [0, 1] {
        let signed = auth.sign_in(&user).await;
        let candidates = two_candidates(&auth, &signed.refresh_token).await;
        let (won, lost) = (&candidates[winner], &candidates[1 - winner]);
        assert!(data_route(&auth, &won.1).is_ok(), "the winner's access token works");
        attempted(&mut attempts).await;
        let refused = whoami(&auth, &lost.1).await;
        assert_eq!((refused.status, code(&refused).as_str()), (401, "invalid_token"), "{refused:?}");
        assert_eq!(data_route(&auth, &lost.1).map(|identity| identity.binding), Err(AuthRefusal::InvalidToken));
        assert_reuse(&refresh(&auth, &lost.0).await);
        assert_eq!(reuse_causes(&auth).last(), Some(&(signed.session.clone(), "dead_pair".to_string())));
    }
}

/// G114 test 6: a use of a candidate's access token confirms it, on each path.
#[tokio::test]
async fn access_use_confirms() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    for path in ["a data route", "a socket bind", "bearer"] {
        let signed = auth.sign_in(&user).await;
        let access = access_of(&refresh(&auth, &signed.refresh_token).await);
        assert_eq!(anchor_of(&auth, &signed.session), Some(0), "{path}");
        match path {
            "a data route" => assert!(data_route(&auth, &access).is_ok()),
            "a socket bind" => assert_eq!(auth.socket(&access).await.1["t"], "ready"),
            _ => assert_eq!(whoami(&auth, &access).await.status, 200),
        }
        attempted(&mut attempts).await;
        assert_eq!(anchor_of(&auth, &signed.session), None, "{path}");
        assert_superseded(&refresh(&auth, &signed.refresh_token).await);
        assert_eq!(whoami(&auth, &access).await.status, 200, "the session lives: {path}");
        assert_reuse(&after(&auth, 60, &signed.refresh_token).await);
        assert_eq!(reuse_causes(&auth).last(), Some(&(signed.session.clone(), "after_confirm".to_string())), "{path}");
    }
}

/// G114 test 7: the access token of a dead pair is refused on each path.
#[tokio::test]
async fn dead_pair_access_refused() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    let [b, c] = two_candidates(&auth, &signed.refresh_token).await;
    assert!(data_route(&auth, &b.1).is_ok());
    attempted(&mut attempts).await;
    assert_access_refused(&auth, &signed.session, &c.1).await;
    assert_eq!(auth.socket(&b.1).await.1["t"], "ready", "the positive control");
    assert_eq!(whoami(&auth, &b.1).await.status, 200, "the positive control");
}

/// G114 test 10 (R3): the access token of the anchor's pair confirms nothing, so the anchor stays open.
#[tokio::test]
async fn old_access_token_confirms_nothing() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    refresh_token_of(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(whoami(&auth, &signed.access_token).await.status, 200);
    assert!(data_route(&auth, &signed.access_token).is_ok());
    refresh_token_of(&after(&auth, 61, &signed.refresh_token).await);
    assert_eq!(generations_of_row(&auth, &signed.session), (2, 2, Some(1)), "a reissue: the anchor is open");
}

/// G114 test 18 (4.4, 11): a restart keeps the state: the late window, the dead pairs, and the open candidates that
/// `bearer` knows.
#[tokio::test]
async fn restart_keeps_state() {
    let (auth, user, signed) = started(SettingsPatch::default()).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    let [b, c] = two_candidates(&auth, &signed.refresh_token).await;
    assert!(data_route(&auth, &b.1).is_ok());
    attempted(&mut attempts).await;
    drop(attempts);
    assert_superseded(&refresh(&auth, &signed.refresh_token).await);
    let open = auth.sign_in(&user).await;
    let open_access = access_of(&refresh(&auth, &open.refresh_token).await);
    let auth = auth.restart().await;
    assert_superseded(&refresh(&auth, &signed.refresh_token).await);
    assert_access_refused(&auth, &signed.session, &c.1).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    assert_eq!(anchor_of(&auth, &open.session), Some(0));
    assert_eq!(whoami(&auth, &open_access).await.status, 200);
    attempted(&mut attempts).await;
    assert_eq!(anchor_of(&auth, &open.session), None, "bearer knows the candidates after a restart");
}

/// G114 test 19 (R4): while the confirmation write is held, a refresh reads the pending confirmation first.
#[tokio::test]
async fn pending_confirmation_counts() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    let access = access_of(&refresh(&auth, &signed.refresh_token).await);
    let (reached, release) = auth.auth().hold_confirmation();
    assert_eq!(whoami(&auth, &access).await.status, 200, "the answer does not wait for the write");
    ferrobase_spawn::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends").expect("the write is held");
    assert_eq!(anchor_of(&auth, &signed.session), Some(0), "nothing is written yet");
    assert_superseded(&refresh(&auth, &signed.refresh_token).await);
    assert_eq!(anchor_of(&auth, &signed.session), None);
    release.send(()).expect("the write waits");
    attempted(&mut attempts).await;
}

/// G114 test 19a (M7): a write that fails leaves no pending entry, and the next use confirms.
#[tokio::test]
async fn failed_confirmation_write_retries() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    let access = access_of(&refresh(&auth, &signed.refresh_token).await);
    auth.auth().fail_next_confirmation();
    assert_eq!(whoami(&auth, &access).await.status, 200);
    attempted(&mut attempts).await;
    assert_eq!(anchor_of(&auth, &signed.session), Some(0), "the write failed");
    assert_eq!(whoami(&auth, &access).await.status, 200);
    attempted(&mut attempts).await;
    assert_eq!(anchor_of(&auth, &signed.session), None, "the next use confirms");
}

/// The columns of a session row that a confirmation writes.
fn confirmation_of(auth: &TestAuth, session: &str) -> (i64, Vec<u8>, Option<i64>, Option<i64>, Option<i64>) {
    let session = session.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row(
                "SELECT generation, refresh_hash, anchor_generation, late1_until, late2_until FROM _sessions WHERE id = ?1",
                [session],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
        })
        .expect("the session row")
}

/// G114 test 20: the loser's use after the winner's confirmation changes nothing.
#[tokio::test]
async fn confirmation_after_loss_ignored() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    let [b, c] = two_candidates(&auth, &signed.refresh_token).await;
    assert!(data_route(&auth, &b.1).is_ok());
    attempted(&mut attempts).await;
    let confirmed = confirmation_of(&auth, &signed.session);
    assert_eq!(data_route(&auth, &c.1).map(|identity| identity.binding), Err(AuthRefusal::InvalidToken));
    assert_eq!(confirmation_of(&auth, &signed.session), confirmed);
    assert_eq!(count(&auth, "SELECT count(*) FROM _session_dead_pairs WHERE session = ?1 AND low = 2 AND high = 2", &signed.session), 1);
}

/// G114 test 29: a sign-out with the refresh token of any candidate, live or dead, or of the anchor ends the session.
#[tokio::test]
async fn sign_out_with_a_candidate_token_ends_the_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    // Which token signs out: A (the anchor), B (the earlier candidate), C (the latest), C dead after B is confirmed.
    for which in ["a", "b", "c", "dead"] {
        let signed = auth.sign_in(&user).await;
        let first = refresh(&auth, &signed.refresh_token).await;
        let b = refresh_token_of(&first);
        let second = after(&auth, 61, &signed.refresh_token).await;
        let c = refresh_token_of(&second);
        let mut tokens = vec![signed.refresh_token.clone(), b.clone(), c.clone()];
        let mut accesses = vec![signed.access_token.clone(), access_of(&first), access_of(&second)];
        if which == "dead" {
            let third = refresh(&auth, &b).await;
            tokens.push(refresh_token_of(&third));
            accesses.push(access_of(&third));
        }
        let token = match which {
            "a" => &signed.refresh_token,
            "b" => &b,
            _ => &c,
        };
        // A made-up token of the session ends nothing.
        let made_up = format!("fb_rt_{}.1.{}", signed.session, "A".repeat(43));
        let out = auth.http().post("/api/auth/sign-out", &json!({"refreshToken": made_up})).await;
        assert_eq!(out.status, 204, "{out:?}");
        assert_eq!(whoami(&auth, &signed.access_token).await.status, 200, "{which}");
        let out = auth.http().post("/api/auth/sign-out", &json!({"refreshToken": token})).await;
        assert_eq!(out.status, 204, "{out:?}");
        for access in &accesses {
            assert_eq!(code(&whoami(&auth, access).await), "session_ended", "{which}");
        }
        for token in &tokens {
            assert_reuse(&refresh(&auth, token).await);
        }
    }
    assert_eq!(reuse_causes(&auth), []);
}

/// G114 R14: the late window has a start too. A clock that went back before the confirmation does not stretch it.
#[tokio::test]
async fn a_late_window_does_not_stretch_when_the_clock_goes_back() {
    let (auth, user, signed) = started(SettingsPatch::default()).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    let second = auth.sign_in(&user).await;
    let confirmed_at = auth.clock().now_ms();
    for session in [&signed, &second] {
        let access = access_of(&refresh(&auth, &session.refresh_token).await);
        assert_eq!(whoami(&auth, &access).await.status, 200);
        attempted(&mut attempts).await;
    }
    assert_superseded(&refresh(&auth, &signed.refresh_token).await);
    auth.clock().set(confirmed_at - 1);
    assert_reuse(&refresh(&auth, &second.refresh_token).await);
    assert_eq!(reuse_causes(&auth), [(second.session, "after_confirm".to_string())]);
}

/// G114 R4: a check on a thread with no runtime writes the confirmation too.
#[tokio::test]
async fn a_thread_with_no_runtime_confirms() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    let access = access_of(&refresh(&auth, &signed.refresh_token).await);
    let authenticator = AuthAuthenticator::new(auth.auth().clone());
    std::thread::scope(|scope| {
        ferrobase_spawn::spawn_scoped(scope, || assert!(authenticator.authenticate(&access).is_ok()));
    });
    attempted(&mut attempts).await;
    assert_eq!(anchor_of(&auth, &signed.session), None);
}

/// G114 R4 (M7): a write that panics leaves no pending entry, and the next use confirms.
#[tokio::test]
async fn a_panicked_confirmation_write_retries() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    let access = access_of(&refresh(&auth, &signed.refresh_token).await);
    auth.auth().panic_next_confirmation();
    assert_eq!(whoami(&auth, &access).await.status, 200);
    attempted(&mut attempts).await;
    assert_eq!(anchor_of(&auth, &signed.session), Some(0), "the write panicked");
    assert_eq!(whoami(&auth, &access).await.status, 200);
    attempted(&mut attempts).await;
    assert_eq!(anchor_of(&auth, &signed.session), None, "the next use confirms");
}

/// A sign-out with a refresh token that does not verify takes no writer (security review of G114, Minor 1).
#[tokio::test]
async fn a_sign_out_with_a_bad_token_takes_no_writer() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let made_up = format!("fb_rt_{}.0.{}", signed.session, "A".repeat(43));
    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let database = auth.database().clone();
    let writer = ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |_| {
            // The test waits for both ends: a lost end only ends the hold.
            let _ = reached_tx.send(());
            let _ = held.recv();
            Ok::<(), WriteError>(())
        })
    });
    ferrobase_spawn::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends").expect("the writer is held");
    let service = auth.auth().clone();
    let sign_out = ferrobase_spawn::spawn_blocking(move || {
        let request = Request { ip: std::net::IpAddr::from([127, 0, 0, 1]), user_agent: "", browser: false };
        service.sign_out_refresh(&made_up, &request).expect("a sign-out")
    });
    let answer = tokio::time::timeout(HANG_GUARD, sign_out).await;
    release.send(()).expect("the write waits");
    writer.await.expect("the task runs").expect("the write");
    assert!(!answer.expect("the sign-out does not wait for the writer").expect("the task runs"));
}

/// A refresh token that does not verify at sign-out is a failure of class G, so it costs two counts.
#[tokio::test]
async fn a_bad_sign_out_token_counts_as_a_failure() {
    let (auth, _, _) = started(SettingsPatch::default()).await;
    let body = json!({"refreshToken": "fb_rt_nothing"});
    // One count of class G for the sign-in, and two for each sign-out: the limit of 600 is at the 301st.
    for n in 1..=300 {
        assert_eq!(auth.http().post("/api/auth/sign-out", &body).await.status, 204, "sign-out {n}");
    }
    let limited = auth.http().post("/api/auth/sign-out", &body).await;
    assert_eq!(code(&limited), "rate_limited", "{limited:?}");
}

/// G114 spec 4.3: a clock that jumps forward and back does not bring a dead generation back, although a trim ran in
/// between.
#[tokio::test]
async fn a_trim_in_a_clock_jump_keeps_the_dead_pairs() {
    let (auth, _, signed) = started(SettingsPatch::default()).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    let [b, c] = two_candidates(&auth, &signed.refresh_token).await;
    assert!(data_route(&auth, &c.1).is_ok());
    attempted(&mut attempts).await;
    drop(attempts);
    let now = auth.clock().now_ms();
    let hour = 60 * 60 * 1000;
    auth.clock().set(now + hour);
    assert_eq!(auth.auth().trim().expect("the trim").dead_pairs_deleted, 0);
    auth.clock().set(now);
    assert_access_refused(&auth, &signed.session, &b.1).await;
    // A restart reads each row that is left, also one whose `until` the clock of the start has passed.
    auth.clock().set(now + hour);
    let auth = auth.restart().await;
    auth.clock().set(now);
    assert_access_refused(&auth, &signed.session, &b.1).await;
    // The control: the time passes, and the trim deletes the row.
    auth.clock().advance(Duration::from_secs(60 * 60));
    assert_eq!(auth.auth().trim().expect("the trim").dead_pairs_deleted, 1);
}
