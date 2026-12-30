//! The timers of a session (spec 8, 10): the hourly trim, the 5-minute write of `last_used_at`, the 60 s reload of the
//! signing keys, and a clock that goes back (Review Focus 4; the ruling on the ended-session set). Each wait is an
//! event: `TestClock::sleeping`, `TestClock::advance`, and the report channel of the timers.
use std::{sync::Arc, time::Duration};

use ferrobase_auth::{
    keys::SigningKeys,
    test_support::{Reply, SettingsPatch, TestAuth},
    trim::TimerReport,
};
use ferrobase_data::Clock;
use serde_json::json;
use tokio::sync::broadcast::Receiver;

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const MINUTE_MS: i64 = 60 * 1000;
/// The three timers of `Auth::open`: the trim, the write of `last_used_at`, the reload of the keys.
const TIMERS: usize = 3;

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

async fn whoami(auth: &TestAuth, access: &str) -> Reply {
    auth.http().with_bearer(access).post("/api/auth/_test/whoami", &json!({})).await
}

/// The next report of the timers that `pick` takes; the others are skipped.
async fn next<T>(reports: &mut Receiver<TimerReport>, pick: impl Fn(TimerReport) -> Option<T>) -> T {
    loop {
        match reports.recv().await {
            Ok(report) => {
                if let Some(found) = pick(report) {
                    return found;
                }
            }
            Err(error) => panic!("the report channel: {error}"),
        }
    }
}

fn trim_report(report: TimerReport) -> Option<ferrobase_auth::trim::TrimReport> {
    match report {
        TimerReport::Trim(report) => Some(report),
        _ => None,
    }
}

/// A count of rows of a private table: `sql` is a constant of the test with one bound value.
fn count(auth: &TestAuth, sql: &'static str, value: &str) -> i64 {
    let value = value.to_string();
    auth.database().auth_read(move |conn| conn.query_row(sql, [value], |row| row.get(0))).expect("the count")
}

/// G114 spec 4.3: the trim deletes each dead pair whose `until` passed, and keeps the others.
#[tokio::test]
async fn trim_deletes_expired_dead_pairs() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let now = auth.clock().now_ms();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            // `now` is the edge: a pair whose `until` is now has expired.
            for (session, until) in [("expired", now), ("after", now + 1)] {
                tx.execute(
                    "INSERT INTO _session_dead_pairs (session, low, high, until) VALUES (?1, 1, 1, ?2)",
                    rusqlite::params![session, until],
                )?;
            }
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the dead pairs");
    let report = auth.auth().trim().expect("the trim");
    let left: Vec<String> = auth
        .database()
        .auth_read(|conn| {
            conn.prepare("SELECT session FROM _session_dead_pairs ORDER BY session")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("read");
    assert_eq!(left, ["after"]);
    assert_eq!(report.dead_pairs_deleted, 1);
}

/// Review 14, item 4: while the write of `last_used_at` waits (a held step between the read of the uses and the
/// commit), a use that is only in memory still counts: a `hello` of a session whose row alone is at the idle limit gets
/// `ready`. After the write, the row has the use.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_use_stays_visible_while_its_write_waits() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    auth.auth().flush_last_used().expect("a flush");
    let now = auth.clock().now_ms();
    let idle_ms = i64::from(auth.auth().settings().session_idle_days) * DAY_MS;
    let id = signed.session.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE _sessions SET last_used_at = ?1 WHERE id = ?2", rusqlite::params![now - idle_ms, id])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the row at the idle limit");
    // The use of now is in memory only.
    assert_eq!(auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await.status, 200);
    let (reached, release) = auth.auth().hold_flush();
    let service = auth.auth().clone();
    let flush = ferrobase_spawn::spawn_blocking(move || service.flush_last_used());
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the flush reached its step");
    let (_client, answer) = auth.socket(&signed.access_token).await;
    assert_eq!(answer["t"], "ready", "the use in memory counts while its write waits: {answer}");
    release.send(()).expect("the release");
    assert_eq!(flush.await.expect("the flush ends").expect("the flush"), 1);
    assert_eq!(count(&auth, "SELECT last_used_at FROM _sessions WHERE id = ?1", &signed.session), now);
}

/// The trim runs each hour on its own task; the test does not call it.
#[tokio::test]
async fn trim_runs_each_hour() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let start = auth.clock().now_ms();
    let mut reports = auth.auth().timer_reports();
    auth.clock().sleeping(TIMERS).await;
    auth.clock().advance(HOUR);
    let first = next(&mut reports, trim_report).await;
    assert_eq!(first.at, start + 3_600_000);
    // And again one hour later.
    auth.clock().sleeping(TIMERS).await;
    auth.clock().advance(HOUR);
    let second = next(&mut reports, trim_report).await;
    assert_eq!(second.at, start + 2 * 3_600_000);
}

/// Spec 8: ended sessions go 30 days after their end, events after 365 days, expired rows of the token tables at their
/// expiry; one day before each limit nothing goes.
#[tokio::test]
async fn trim_deletes_by_age() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    assert_eq!(auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out", &json!({})).await.status, 204);
    let first_event = auth.events().first().map(|event| event.id).expect("an event");
    let now = auth.clock().now_ms();
    let (owner, until) = (user.id.clone(), now + DAY_MS);
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute(
                "INSERT INTO _pending (hash, user, purpose, method, tries, created_at, expires_at) \
                 VALUES (x'01', ?1, 'mfa_verify', 'totp', 0, 0, ?2)",
                rusqlite::params![owner, until],
            )?;
            Ok(())
        })
        .expect("a pending row");
    let sessions = "SELECT count(*) FROM _sessions WHERE id = ?1";
    let events = "SELECT count(*) FROM _auth_events WHERE id <= CAST(?1 AS INTEGER)";
    let pending = "SELECT count(*) FROM _pending WHERE user = ?1";
    let first_event = first_event.to_string();

    auth.auth().trim().expect("the trim");
    assert_eq!(count(&auth, pending, &user.id), 1, "not yet expired");
    auth.clock().advance(DAY);
    auth.auth().trim().expect("the trim");
    assert_eq!(count(&auth, pending, &user.id), 0, "expired");

    auth.clock().advance(28 * DAY);
    auth.auth().trim().expect("the trim");
    assert_eq!(count(&auth, sessions, &signed.session), 1, "29 days after the end");
    auth.clock().advance(DAY);
    auth.auth().trim().expect("the trim");
    assert_eq!(count(&auth, sessions, &signed.session), 0, "30 days after the end");

    auth.clock().advance(334 * DAY);
    auth.auth().trim().expect("the trim");
    assert_eq!(count(&auth, events, &first_event), 1, "364 days old");
    auth.clock().advance(DAY);
    let report = auth.auth().trim().expect("the trim");
    assert_eq!(count(&auth, events, &first_event), 0, "365 days old");
    assert_eq!(report.at, auth.clock().now_ms());
}

/// Spec 8: the trim ends the sessions that passed the idle or the absolute limit, with the event `session.expired`.
#[tokio::test]
async fn trim_ends_sessions_at_the_limits() {
    // The idle limit.
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    auth.clock().advance(30 * DAY - MINUTE);
    auth.auth().trim().expect("the trim");
    assert!(auth.events().iter().all(|event| event.event != "session.expired"), "one minute before the limit");
    auth.clock().advance(MINUTE);
    auth.auth().trim().expect("the trim");
    let expired: Vec<_> = auth.events().into_iter().filter(|event| event.event == "session.expired").collect();
    assert_eq!(expired.len(), 1, "{expired:?}");
    assert_eq!(expired[0].session.as_deref(), Some(signed.session.as_str()));
    assert_eq!(expired[0].detail["reason"], "idle");
    let reason = "SELECT count(*) FROM _sessions WHERE ended_reason = ?1";
    assert_eq!(count(&auth, reason, "idle"), 1);
    let refresh = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(code(&refresh), "invalid_refresh");

    // The absolute limit, with refreshes that keep the session from the idle limit.
    let auth = TestAuth::start(SettingsPatch::default().set("auth.sessionMaxDays", "3").set("auth.sessionIdleDays", "3")).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let mut token = signed.refresh_token.clone();
    for _ in 0..2 {
        auth.clock().advance(DAY);
        let reply = auth.http().post("/api/auth/refresh", &json!({"refreshToken": token})).await;
        assert_eq!(reply.status, 200, "{reply:?}");
        token = reply.json()["refreshToken"].as_str().expect("refreshToken").to_string();
        auth.auth().trim().expect("the trim");
    }
    assert_eq!(count(&auth, reason, "absolute"), 0);
    auth.clock().advance(DAY);
    auth.auth().trim().expect("the trim");
    assert_eq!(count(&auth, reason, "absolute"), 1);
    let expired: Vec<_> = auth.events().into_iter().filter(|event| event.event == "session.expired").collect();
    assert_eq!(expired.len(), 1, "{expired:?}");
    assert_eq!(expired[0].detail["reason"], "absolute");
}

/// Review 10, item 1 (probe F1) and spec 6a: a user put in the state "deleted" by SQL in the auth scope, with no op (the
/// delete op ends the sessions in its own transaction, so it leaves the trim nothing to do): no refresh token of the
/// user works at once (the trigger `users_auth_change_deleted` erases the family key, the hashes and the grace pair),
/// and the trim ends each live session whose user is deleted, so that its access tokens are refused through the
/// ended-session set. (Task 15 ends them at the commit.)
///
/// The user-change worker also ends them. It is held before its write, so the trim is the path under test: else the
/// worker can commit first, the trim finds no live session, and `whoami` runs before the worker fills the ended set.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_trim_ends_the_sessions_of_a_deleted_user() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let other = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let kept = auth.sign_in(&other).await;
    let rotated = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(rotated.status, 200, "{rotated:?}");
    let (reached, release) = auth.auth().hold_user_change_end();
    // The fields of the delete op (spec 6a), as SQL in the scope with no op, so no session ends in its transaction.
    let id = user.id.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute(
                "UPDATE users SET deleted = 1, disabled = 1, superuser = 0, role = '', email = NULL, username = NULL, \
                 email_verified = 0 WHERE id = ?1",
                [id],
            )?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("a delete in the scope");
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the worker reached its write");
    let replay = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(code(&replay), "invalid_refresh", "the grace replay of a deleted user");
    let current = rotated.json()["refreshToken"].as_str().expect("refreshToken").to_string();
    assert_eq!(code(&auth.http().post("/api/auth/refresh", &json!({"refreshToken": current})).await), "invalid_refresh");
    assert_eq!(count(&auth, "SELECT count(*) FROM _sessions WHERE id = ?1 AND family_key IS NOT NULL", &signed.session), 0);
    auth.auth().trim().expect("the trim");
    let access = rotated.json()["accessToken"].as_str().expect("accessToken").to_string();
    assert_eq!(code(&whoami(&auth, &access).await), "session_ended");
    assert_eq!(count(&auth, "SELECT count(*) FROM _sessions WHERE ended_reason = ?1", "deleted"), 1);
    assert_eq!(whoami(&auth, &kept.access_token).await.status, 200, "another user's session stays");
    release.send(()).expect("the release");
    auth.user_changes_settled().await;
    assert_eq!(code(&whoami(&auth, &access).await), "session_ended", "the worker found the session ended");
    assert_eq!(count(&auth, "SELECT count(*) FROM _sessions WHERE ended_reason = ?1", "deleted"), 1);
}

/// Spec 8 (D8): the uses of an access token are kept in memory; 20 requests in one minute write nothing; the timer of
/// 5 minutes writes them with one statement.
#[tokio::test]
async fn last_used_is_batched() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let signed_in_at = auth.clock().now_ms();
    let mut reports = auth.auth().timer_reports();
    let last_used = "SELECT last_used_at FROM _sessions WHERE id = ?1";
    for _ in 0..20 {
        auth.clock().advance(Duration::from_secs(3));
        assert_eq!(auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await.status, 200);
    }
    let used_at = auth.clock().now_ms();
    assert_eq!(count(&auth, last_used, &signed.session), signed_in_at, "nothing written yet");
    assert_eq!(auth.auth().last_used_writes(), 0);
    auth.clock().sleeping(TIMERS).await;
    auth.clock().advance(5 * MINUTE - MINUTE);
    let written = next(&mut reports, |report| match report {
        TimerReport::LastUsed(written) => Some(written),
        _ => None,
    })
    .await;
    assert_eq!(written, 1, "one session");
    assert_eq!(auth.auth().last_used_writes(), 1, "one statement");
    assert_eq!(count(&auth, last_used, &signed.session), used_at);
}

/// Spec 10: the keys load again each 60 s: a key that another connection adds signs after the reload.
#[tokio::test]
async fn keys_reload_each_minute() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let old = auth.auth().keys().signer_kid();
    let clock: Arc<dyn Clock> = Arc::new(auth.clock().clone());
    let other = SigningKeys::load(auth.database(), &auth.auth().master(), clock).expect("the keys");
    let new = other.rotate(auth.database(), &auth.auth().master()).expect("a new key");
    assert_ne!(old, new);
    assert_eq!(auth.auth().keys().signer_kid(), old, "not loaded yet");
    let mut reports = auth.auth().timer_reports();
    auth.clock().sleeping(TIMERS).await;
    auth.clock().advance(MINUTE);
    next(&mut reports, |report| matches!(report, TimerReport::KeysReloaded).then_some(())).await;
    assert_eq!(auth.auth().keys().signer_kid(), new);
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    assert_eq!(whoami(&auth, &signed.access_token).await.status, 200);
}

/// Review Focus 4 and the ruling on the ended-session set: after the clock goes back 2 hours, a live session does not
/// end, a refresh works, a new access token is accepted, the throttle does not open early, the trim deletes nothing and
/// does not run early, and an ended session stays ended until each of its tokens expired, also after a restart.
#[tokio::test]
async fn clock_goes_back() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let start = auth.clock().now_ms();
    let mut reports = auth.auth().timer_reports();
    let user = auth.make_user("member").await;
    let target = auth.make_user("member").await;
    let live = auth.sign_in(&user).await;
    let ended = auth.sign_in(&user).await;
    for _ in 0..10 {
        let reply = auth.http().post("/api/auth/sign-in", &json!({"name": target.email, "password": "a wrong password text"})).await;
        assert_eq!(code(&reply), "invalid_credentials");
    }
    auth.clock().set(start - 2 * 3_600_000);
    // A live session, its token, a refresh and the new token.
    assert_eq!(whoami(&auth, &live.access_token).await.status, 200);
    let refreshed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": live.refresh_token})).await;
    assert_eq!(refreshed.status, 200, "{refreshed:?}");
    assert_eq!(whoami(&auth, refreshed.json()["accessToken"].as_str().expect("accessToken")).await.status, 200);
    // The throttle window does not open early.
    let throttled = auth.http().post("/api/auth/sign-in", &json!({"name": target.email, "password": target.password})).await;
    assert_eq!(code(&throttled), "rate_limited");
    // An end after the step back: the session's token was made before it, by the later time.
    let out = auth.http().with_bearer(&ended.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    auth.clock().advance(61 * MINUTE);
    // Another end makes the set forget what it can.
    let third = auth.sign_in(&user).await;
    assert_eq!(auth.http().with_bearer(&third.access_token).post("/api/auth/sign-out", &json!({})).await.status, 204);
    let refused = whoami(&auth, &ended.access_token).await;
    assert_eq!(
        (refused.status, code(&refused).as_str()),
        (401, "session_ended"),
        "the token of an ended session is still valid by its exp"
    );
    // The trim deletes nothing and ends no live session.
    let report = auth.auth().trim().expect("the trim");
    assert_eq!((report.sessions_ended, report.sessions_deleted, report.events_deleted), (0, 0, 0), "{report:?}");
    assert_eq!(whoami(&auth, &live.access_token).await.status, 200, "the live session");
    // No timer ran early: the first trim of the task comes at the time it was set for, one hour after the start.
    auth.clock().sleeping(TIMERS).await;
    auth.clock().set(start + 3_600_000 - 1);
    auth.clock().advance(Duration::from_millis(1));
    let first = next(&mut reports, trim_report).await;
    assert_eq!(first.at, start + 3_600_000, "the first run of the hourly trim");
    // A restart fills the set from the database with the same rule.
    auth.clock().set(start + 9 * MINUTE_MS);
    let auth = auth.restart().await;
    let refused = whoami(&auth, &ended.access_token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "session_ended"), "after a restart");
}
