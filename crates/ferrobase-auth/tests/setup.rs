//! First-run setup (spec 16.2; spec 28 `setup_once`; plan Task 21): the setup token of each start, R21 that makes the
//! one first superuser, the lock of class S, and no token in the log output. No test waits on real time: the server's
//! clock is a `TestClock`.
use std::time::Duration;

use ferrobase_auth::test_support::{Reply, SettingsPatch, TestAuth};
use ferrobase_data::test_id;
use serde_json::{Value, json};

use crate::log_lines::test_log;

fn tinycld() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
}

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

/// The body of R21 for the user `name`.
fn body(token: &str, name: &str) -> Value {
    json!({
        "token": token,
        "id": test_id(name),
        "email": format!("{name}@example.test"),
        "name": name,
        "password": "a long password of the first owner",
    })
}

async fn setup(auth: &TestAuth, body: &Value) -> Reply {
    auth.http().post("/api/auth/setup", body).await
}

async fn setup_required(auth: &TestAuth) -> Value {
    let reply = auth.http().get("/api/auth/config").await;
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()["setupRequired"].clone()
}

fn superusers(auth: &TestAuth) -> Vec<(String, String)> {
    auth.database()
        .auth_read(|conn| {
            conn.prepare("SELECT id, role FROM users WHERE superuser = 1 ORDER BY id")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("a read")
}

/// Review 25, item 3 (spec 19.1): with `requireMfa` on, R21 gives the first superuser a pending step `mfa_enrol` and no
/// session, as each first factor of a user with no enrolment does. The step then enrols and gives the session. The
/// positive control: with the setting off, R21 gives a session (`setup_once`).
#[tokio::test]
async fn setup_with_require_mfa_gives_an_enrolment_step() {
    let auth = TestAuth::start(tinycld()).await;
    let set = auth.control(&json!({"v": 1, "op": "settings.set", "args": {"key": "requireMfa", "value": true}})).await;
    assert_eq!(set["ok"], true, "{set}");
    let token = auth.setup_token().expect("a setup token while no superuser exists");
    let reply = setup(&auth, &body(&token, "owner")).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let answer = reply.json();
    assert!(answer.get("accessToken").is_none(), "no session: {answer}");
    assert_eq!(answer["pending"]["purpose"], "mfa_enrol", "{answer}");
    let pending = answer["pending"]["token"].as_str().expect("a pending token").to_string();
    let started = auth.http().post("/api/auth/mfa/enrol/start", &json!({"pending": pending})).await;
    assert_eq!(started.status, 200, "{started:?}");
    assert_eq!(superusers(&auth).len(), 1, "the setup made the superuser");
}

/// Spec 28 `setup_once`: 5 wrong tokens lock R21 for 10 minutes of the clock (event `setup.locked`); two requests at
/// once make one superuser with the role `auth.firstRole`, signed in; then R21 is `not_found` and R1 has
/// `setupRequired: false`; the captured `tracing` output holds no token.
#[tokio::test]
async fn setup_once() {
    let log = test_log("setup::setup_once");
    let auth = TestAuth::start(tinycld()).await;
    let token = auth.setup_token().expect("a setup token while no superuser exists");
    assert!(token.starts_with("fb_setup_") && token.len() > 20, "{token}");
    assert_eq!(setup_required(&auth).await, true);
    // 5 wrong tokens: each is `invalid_token`; the 5th starts the lock.
    for wrong in 0..5 {
        let reply = setup(&auth, &body(&format!("fb_setup_wrong{wrong}"), "mallory")).await;
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_token"), "wrong token {wrong}: {reply:?}");
    }
    let locked = setup(&auth, &body(&token, "owner")).await;
    assert_eq!((locked.status, code(&locked).as_str()), (429, "rate_limited"), "the right token while locked: {locked:?}");
    assert_eq!(auth.events().iter().filter(|event| event.event == "setup.locked").count(), 1);
    assert!(superusers(&auth).is_empty());
    auth.clock().advance(Duration::from_secs(9 * 60));
    let still = setup(&auth, &body(&token, "owner")).await;
    assert_eq!(still.status, 429, "the lock holds for 10 minutes: {still:?}");
    auth.clock().advance(Duration::from_secs(61));
    // Two requests at once with the right token: one superuser.
    let (owner, rival) = (body(&token, "owner"), body(&token, "rival"));
    let (first, second) = tokio::join!(setup(&auth, &owner), setup(&auth, &rival));
    let mut statuses = [first.status, second.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 404], "{first:?} {second:?}");
    let winner = if first.status == 200 { &first } else { &second };
    let answer = winner.json();
    assert_eq!(answer["user"]["superuser"], true, "{answer}");
    assert_eq!(answer["user"]["role"], "owner");
    assert_eq!(answer["session"]["kind"], "user");
    let me = auth.http().with_bearer(answer["accessToken"].as_str().expect("a token")).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "the first superuser is signed in: {me:?}");
    let all = superusers(&auth);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].1, "owner");
    let completed: Vec<_> = auth.events().into_iter().filter(|event| event.event == "setup.completed").collect();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].detail["path"], "route");
    // After the first superuser.
    let after = setup(&auth, &body(&token, "late")).await;
    assert_eq!((after.status, code(&after).as_str()), (404, "not_found"), "{after:?}");
    assert_eq!(setup_required(&auth).await, false);
    let output = log.text();
    assert!(!output.is_empty(), "the log output was captured");
    let all = log.all_text();
    assert!(!all.contains(&token), "the log output holds the setup token");
    let secret = &token["fb_setup_".len()..];
    assert!(!all.contains(secret), "the log output holds the secret part of the setup token");
}

/// R21 from the client `client`, behind the trusted proxy 127.0.0.1 (`X-Forwarded-For`).
async fn setup_from(auth: &TestAuth, client: &str, body: &Value) -> Reply {
    auth.http().with_header("X-Forwarded-For", client).post("/api/auth/setup", body).await
}

/// The lock of class S is for one client address (owner ruling, 2026-12-22): 5 wrong tokens from one address lock that
/// address (also for the right token), and another address can still make the first superuser. A stranger cannot keep
/// setup closed for the whole server. An IPv6 client is counted by its /64.
#[tokio::test]
async fn the_setup_lock_is_per_client_address() {
    let auth = TestAuth::start(tinycld().set("http.trustedProxy", "127.0.0.1/32")).await;
    let token = auth.setup_token().expect("a setup token while no superuser exists");
    // 4 wrong tokens from one address of a /64 and 1 from another address of the same /64: one counter.
    for wrong in 0..4 {
        let reply = setup_from(&auth, "2001:db8:1:2::10", &body(&format!("fb_setup_wrong{wrong}"), "mallory")).await;
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_token"), "wrong token {wrong}: {reply:?}");
    }
    let fifth = setup_from(&auth, "2001:db8:1:2::99", &body("fb_setup_wrong4", "mallory")).await;
    assert_eq!((fifth.status, code(&fifth).as_str()), (400, "invalid_token"), "{fifth:?}");
    let locked = setup_from(&auth, "2001:db8:1:2::10", &body(&token, "mallory")).await;
    assert_eq!((locked.status, code(&locked).as_str()), (429, "rate_limited"), "the locked /64, also with the right token: {locked:?}");
    assert_eq!(auth.events().iter().filter(|event| event.event == "setup.locked").count(), 1);
    // 5 wrong tokens from an IPv4 address lock that address too.
    for wrong in 0..5 {
        let reply = setup_from(&auth, "203.0.113.5", &body(&format!("fb_setup_wrong{wrong}"), "mallory")).await;
        assert_eq!(reply.status, 400, "wrong token {wrong}: {reply:?}");
    }
    let locked = setup_from(&auth, "203.0.113.5", &body(&token, "mallory")).await;
    assert_eq!(locked.status, 429, "{locked:?}");
    assert_eq!(auth.events().iter().filter(|event| event.event == "setup.locked").count(), 2, "one event for each lock");
    // The neighbours are open: another /64 of the same /48, and the next IPv4 address (the lock is per /32, not per
    // the stored /24).
    let neighbour = setup_from(&auth, "2001:db8:1:3::10", &body("fb_setup_wrong", "mallory")).await;
    assert_eq!((neighbour.status, code(&neighbour).as_str()), (400, "invalid_token"), "another /64: {neighbour:?}");
    let next = setup_from(&auth, "203.0.113.6", &body("fb_setup_wrong", "mallory")).await;
    assert_eq!((next.status, code(&next).as_str()), (400, "invalid_token"), "the next IPv4 address: {next:?}");
    assert!(superusers(&auth).is_empty());
    // The operator, from another address, makes the first superuser while both locks hold.
    let owner = setup_from(&auth, "198.51.100.7", &body(&token, "owner")).await;
    assert_eq!(owner.status, 200, "another address is not locked: {owner:?}");
    assert_eq!(superusers(&auth).len(), 1);
}

/// Spec 28 `setup_token_changes_at_restart`: each start makes a new token; the token of the start before is
/// `invalid_token`, the new one passes.
#[tokio::test]
async fn setup_token_changes_at_restart() {
    let auth = TestAuth::start(tinycld()).await;
    let before = auth.setup_token().expect("a token");
    let auth = auth.restart().await;
    let after = auth.setup_token().expect("a token after the restart");
    assert_ne!(before, after);
    let old = setup(&auth, &body(&before, "owner")).await;
    assert_eq!((old.status, code(&old).as_str()), (400, "invalid_token"), "{old:?}");
    let new = setup(&auth, &body(&after, "owner")).await;
    assert_eq!(new.status, 200, "{new:?}");
}

/// Spec 28 `setup_once`, the part of two requests at once, forced (the follow-up of Task 21): two R21 requests with the
/// right token are held after each check outside the write, then released together. Exactly one makes the first
/// superuser; the other is `not_found`, and no second user is made. Only the check inside the write can refuse the
/// second one here.
#[tokio::test]
async fn setup_once_held_at_the_write() {
    let auth = TestAuth::start(tinycld()).await;
    let token = auth.setup_token().expect("a setup token while no superuser exists");
    let (reached, releases) = auth.auth().hold_setup_write(2);
    let requests: Vec<_> = ["owner", "rival"]
        .into_iter()
        .map(|name| {
            let (http, body) = (auth.http(), body(&token, name));
            ferrobase_spawn::spawn(async move { http.post("/api/auth/setup", &body).await })
        })
        .collect();
    let reached = ferrobase_spawn::spawn_blocking(move || {
        reached.recv().expect("the first request reached its write");
        reached.recv().expect("the second request reached its write");
    });
    reached.await.expect("the wait ends");
    assert!(superusers(&auth).is_empty(), "no write ran while both requests are held");
    for release in releases {
        release.send(()).expect("a request waits");
    }
    let mut replies = Vec::new();
    for request in requests {
        replies.push(request.await.expect("the request ends"));
    }
    let mut statuses: Vec<u16> = replies.iter().map(|reply| reply.status).collect();
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 404], "{replies:?}");
    let loser = replies.iter().find(|reply| reply.status == 404).expect("a refused request");
    assert_eq!(code(loser), "not_found", "{loser:?}");
    let all = superusers(&auth);
    assert_eq!(all.len(), 1, "{all:?}");
    let count: i64 = auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM users", [], |row| row.get(0))).expect("a read");
    assert_eq!(count, 1, "the refused request made no user");
}

/// Spec 16.2 and 15.2 (plan Task 22): with `auth.urls.setup`, the line for stderr has the link of the template, with
/// the token after `#`; the token of the link makes the first superuser.
#[tokio::test]
async fn setup_link() {
    let auth = TestAuth::start(tinycld().set("auth.urls.setup", "https://app.example.test/setup#token={token}")).await;
    let line = auth.auth().setup_token_line().expect("a read").expect("the setup line");
    let link = line.strip_prefix(ferrobase_auth::setup::SETUP_LINE_PREFIX).expect("the prefix");
    let token = link.strip_prefix("https://app.example.test/setup#token=").unwrap_or_else(|| panic!("the link: {link}"));
    assert!(token.starts_with("fb_setup_") && token.len() > 20, "{token}");
    let reply = setup(&auth, &body(token, "owner")).await;
    assert_eq!(reply.status, 200, "{reply:?}");
}

/// Spec 28 `no_setup_with_a_superuser`: a start with a superuser makes no setup token, and R21 is `not_found`; a
/// superuser made while the server runs (the CLI path, spec 16.3) also ends the route. The positive control is the first
/// start, with no superuser.
#[tokio::test]
async fn no_setup_with_a_superuser() {
    let auth = TestAuth::start(tinycld()).await;
    let token = auth.setup_token().expect("a token with no superuser");
    auth.make_superuser().await;
    let reply = setup(&auth, &body(&token, "owner")).await;
    assert_eq!((reply.status, code(&reply).as_str()), (404, "not_found"), "{reply:?}");
    assert_eq!(setup_required(&auth).await, false);
    let auth = auth.restart().await;
    assert!(auth.setup_token().is_none(), "no setup token at a start with a superuser");
    let reply = setup(&auth, &body(&token, "owner")).await;
    assert_eq!((reply.status, code(&reply).as_str()), (404, "not_found"), "{reply:?}");
}
