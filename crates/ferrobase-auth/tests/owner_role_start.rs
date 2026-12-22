//! The start check of the owner role (plan mail-1b, Task 4, ruling R23): when the settings name an owner role
//! (`auth.firstRole`) that no accepted, enabled user holds while accepted users exist, the start writes one error event
//! `owner_role_unheld` (it reaches Sentry) that names the setting and the role and no user. The start does not stop.
//! Each test uses its own role name, and reads only the lines of its own span (`log_lines::test_log`).
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};

use crate::log_lines::{TestLog, test_log};

/// The lines of the event `owner_role_unheld` for the role `role`, of the test of `log`.
fn unheld(log: &TestLog, role: &str) -> Vec<String> {
    let text = log.text();
    text.lines().filter(|line| line.contains("owner_role_unheld") && line.contains(&format!("role={role}"))).map(str::to_string).collect()
}

fn settings(roles: &str, owner: &str) -> SettingsPatch {
    SettingsPatch::default().set("auth.roles", roles).set("auth.firstRole", owner)
}

/// S1 `a_renamed_owner_role_is_logged`: the owner role is renamed from `owner` to `chief` while the owner keeps the old
/// name: the next start writes one error event that names `auth.firstRole` and `chief`, no user id and no email, and
/// the server runs. The twin: the start before the rename writes none.
#[tokio::test]
async fn a_renamed_owner_role_is_logged() {
    let log = test_log("owner_role_start::a_renamed_owner_role_is_logged");
    let auth = TestAuth::start(settings("owner,admin,member", "owner")).await;
    let (email, name) = ("ada.owner@example.test", "Ada Lovelace");
    let created = auth
        .control(&serde_json::json!({"v": 1, "op": "user.create", "args": {
            "email": email, "role": "owner", "password": "a long password of the owner", "name": name
        }}))
        .await;
    let owner_id = created["result"]["user"]["id"].as_str().unwrap_or_else(|| panic!("the owner: {created}")).to_string();
    auth.make_user("member").await;
    let auth = auth.restart().await;
    assert!(unheld(&log, "owner").is_empty(), "the twin: the owner role has an owner");
    let stopped = auth.stop().await.with_settings(settings("chief,admin,member", "chief"));
    let auth = stopped.start().await.unwrap_or_else(|(message, _)| panic!("the start must not stop: {message}"));
    let lines = unheld(&log, "chief");
    assert_eq!(lines.len(), 1, "one event at the start: {lines:?}");
    let line = &lines[0];
    assert!(line.contains("ERROR"), "an error event: {line}");
    assert!(line.contains("auth.firstRole"), "it names the setting: {line}");
    for (what, value) in [("id", owner_id.as_str()), ("email", email), ("name", name), ("first name", "Ada")] {
        assert!(!line.contains(value), "it names no user ({what}): {line}");
    }
    let me = auth.http().get("/api/auth/me").await;
    assert_eq!(me.status, 401, "the server runs: {me:?}");
}

/// S2 `a_fresh_install_is_not_logged`: with no user, an explicit owner role writes no event (the twin of S1).
#[tokio::test]
async fn a_fresh_install_is_not_logged() {
    let log = test_log("owner_role_start::a_fresh_install_is_not_logged");
    let auth = TestAuth::start(settings("warden,member", "warden")).await;
    let auth = auth.restart().await;
    assert!(unheld(&log, "warden").is_empty(), "a fresh install: no event");
    // The positive control of this test's role: a member alone (an accepted user) and no warden gives the event.
    auth.make_user("member").await;
    drop(auth.restart().await);
    assert_eq!(unheld(&log, "warden").len(), 1, "an accepted user and no warden: one event");
}
