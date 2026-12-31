//! The write transaction of an operator settings write, the events of the new operator kinds, the live
//! `api.tokenStepUp` and the event writer of the system. No test waits on real time.
use std::collections::{BTreeMap, BTreeSet};

use ferrobase_auth::{
    Actor, AuthError, AuthResult, Caller,
    events::Source,
    operator::{GroupSet, OperatorEvent, OperatorGroup, TokenStepUp, record_operator_in},
    operator_grants::{GrantReason, OperatorCall, StepUpNeed, StepUpProof},
    operator_settings::{
        EVENT_VALUE_BYTES, MAX_SETTING_JSON, SettingChange, SettingCheck, SettingWrite, SettingWritten, WriteNeed, need_holds,
    },
    test_support::{SettingsPatch, TestAuth, TestEvent, TestUser},
};
use ferrobase_data::{Clock as _, UserId};
use ferrobase_sync::auth::SessionKind;
use serde_json::{Value, json};

const SET: &str = "operator.settings.set";
const REMOVED: &str = "operator.settings.removed";
const STEP_UP: &str = "operator.settings.api_token_step_up";

fn patch() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,member")
        .set("operator.permissions", r#"{"owner": ["settings:backup", "settings:mail", "secrets:mail"], "member": ["backups"]}"#)
}

struct Who {
    user: TestUser,
    caller: Caller,
    actor: Actor,
}

async fn signed(auth: &TestAuth, user: TestUser) -> Who {
    let signed = auth.sign_in(&user).await;
    let caller = Caller { user: UserId::from(user.id.clone()), session: signed.session.clone(), kind: SessionKind::User, scopes: None };
    let actor = auth.auth().actor_of(&signed.session).expect("the read").expect("a live session");
    Who { user, caller, actor }
}

async fn owner(auth: &TestAuth) -> Who {
    let user = auth.make_user("owner").await;
    signed(auth, user).await
}

async fn superuser(auth: &TestAuth) -> Who {
    let user = auth.make_superuser().await;
    signed(auth, user).await
}

async fn token_of(auth: &TestAuth, user: TestUser) -> Who {
    let text = auth.api_token(&user, &["read", "admin"]).await;
    let caller = auth.auth().bearer(Some(&text)).await.expect("the caller of the token");
    let actor = auth.auth().api_token_actor(&caller).expect("the read").expect("a live token");
    Who { user, caller, actor }
}

fn group(name: &str) -> OperatorGroup {
    OperatorGroup::parse(name).expect("a group")
}

/// A sensitive value must not come into a log line through the `Debug` of a write (I12).
#[test]
fn the_debug_of_a_write_holds_no_value() {
    let write = write_of("mail.smtp.host", SettingChange::Set(json!("the-private-host")));
    let shown = format!("{write:?}");
    assert!(shown.contains("mail.smtp.host") && !shown.contains("the-private-host"), "{shown}");
}

/// A write of `key` with the need and the group `settings:backup`.
fn write_of(key: &str, change: SettingChange) -> SettingWrite {
    let kind = match change {
        SettingChange::Set(_) => SET,
        SettingChange::Remove => REMOVED,
    };
    SettingWrite {
        key: key.to_string(),
        change,
        need: WriteNeed::Groups(vec![group("settings:backup")]),
        call_group: group("settings:backup"),
        sensitive: false,
        kind,
    }
}

/// A check that passes and says that `old` was in use.
fn in_use(old: Option<Value>) -> SettingCheck {
    Box::new(move |_, _, _| Ok(old))
}

fn run(auth: &TestAuth, who: &Who, write: SettingWrite, check: SettingCheck) -> AuthResult<SettingWritten> {
    auth.auth().operator_setting_write(&who.caller, &who.actor, write, check, &Source::default())
}

fn code<T: std::fmt::Debug>(result: AuthResult<T>) -> (&'static str, u16) {
    match result {
        Ok(value) => panic!("a refusal was expected: {value:?}"),
        Err(AuthError { code, status, .. }) => (code, status),
    }
}

/// The stored config rows: key to (value text, `updated_by`).
fn rows(auth: &TestAuth) -> BTreeMap<String, (String, Option<String>)> {
    auth.database()
        .auth_read(|conn| {
            conn.prepare("SELECT key, value, updated_by FROM _settings WHERE instr(key, '.') > 0")?
                .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
                .collect()
        })
        .expect("the rows")
}

/// The operator events, in their order.
fn events(auth: &TestAuth) -> Vec<TestEvent> {
    auth.events().into_iter().filter(|event| event.event.starts_with("operator.")).collect()
}

fn only_event(auth: &TestAuth) -> TestEvent {
    let mut all = events(auth);
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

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
async fn a_write_stores_the_row_and_its_event() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    let write = write_of("backup.schedule", SettingChange::Set(json!("0 3 * * *")));
    let written = run(&auth, &owner, write, in_use(Some(json!("0 2 * * *")))).expect("the write");
    assert_eq!(written, SettingWritten { removed: false, old: Some(json!("0 2 * * *")), order: 1 });
    let stored = ("\"0 3 * * *\"".to_string(), Some(owner.user.id.clone()));
    assert_eq!(rows(&auth), BTreeMap::from([("backup.schedule".to_string(), stored)]));
    let event = only_event(&auth);
    assert_eq!(event.event, SET);
    assert_eq!(event.user.as_deref(), Some(owner.user.id.as_str()));
    assert_eq!(event.session.as_deref(), Some(owner.caller.session.as_str()));
    let detail = json!({"group": "settings:backup", "fn": "set", "outcome": "ok", "key": "backup.schedule",
        "value": "0 3 * * *", "old": "0 2 * * *"});
    assert_eq!(event.detail, detail);
}

/// The check sees each stored config row as it is after the change, the row of the key before, and no org setting.
#[tokio::test]
async fn the_check_gets_the_rows_after_the_change() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    run(&auth, &owner, write_of("backup.schedule", SettingChange::Set(json!("a"))), in_use(None)).expect("the first row");
    test_write(&auth, "INSERT INTO _settings (key, value, updated_at, updated_by) VALUES (?1, 'true', 0, NULL)", "requireMfa");
    let seen = |expected: Value, before: Option<Value>| -> SettingCheck {
        Box::new(move |rows, previous, _| {
            assert_eq!(serde_json::to_value(rows).expect("json"), expected);
            assert_eq!(previous, before.as_ref());
            Ok(None)
        })
    };
    let set = write_of("backup.keep", SettingChange::Set(json!(3)));
    run(&auth, &owner, set, seen(json!({"backup.schedule": "a", "backup.keep": 3}), None)).expect("a set");
    let remove = write_of("backup.schedule", SettingChange::Remove);
    run(&auth, &owner, remove, seen(json!({"backup.keep": 3}), Some(json!("a")))).expect("a remove");
    assert_eq!(rows(&auth).into_keys().collect::<Vec<_>>(), ["backup.keep"]);
}

#[tokio::test]
async fn a_second_set_replaces_the_row_and_its_writer() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    let root = superuser(&auth).await;
    run(&auth, &owner, write_of("backup.keep", SettingChange::Set(json!(1))), in_use(None)).expect("the first set");
    run(&auth, &root, write_of("backup.keep", SettingChange::Set(json!(2))), in_use(Some(json!(1)))).expect("the second set");
    assert_eq!(rows(&auth), BTreeMap::from([("backup.keep".to_string(), ("2".to_string(), Some(root.user.id.clone())))]));
}

#[tokio::test]
async fn a_remove_deletes_the_row_and_says_if_one_went() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    run(&auth, &owner, write_of("backup.keep", SettingChange::Set(json!(5))), in_use(None)).expect("a set");
    let remove = || write_of("backup.keep", SettingChange::Remove);
    let first = run(&auth, &owner, remove(), in_use(Some(json!(5)))).expect("a remove");
    assert_eq!(first, SettingWritten { removed: true, old: Some(json!(5)), order: 2 });
    let second = run(&auth, &owner, remove(), in_use(Some(json!(7)))).expect("a remove of no row");
    assert_eq!(second, SettingWritten { removed: false, old: Some(json!(7)), order: 3 });
    assert!(rows(&auth).is_empty());
    let removes: Vec<Value> = events(&auth).into_iter().filter(|event| event.event == REMOVED).map(|event| event.detail).collect();
    let detail = |old: u32| json!({"group": "settings:backup", "fn": "remove", "outcome": "ok", "key": "backup.keep", "old": old});
    assert_eq!(removes, [detail(5), detail(7)]);
}

#[tokio::test]
async fn a_lost_group_in_the_transaction_is_forbidden() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    let root = superuser(&auth).await;
    auth.patch_user(&root.actor, &owner.user.id, &json!({"role": "member"})).await.expect("the new role");
    // The actor still says `owner`.
    let write = write_of("backup.keep", SettingChange::Set(json!(1)));
    assert_eq!(code(run(&auth, &owner, write, Box::new(|_, _, _| panic!("the check must not run")))), ("forbidden", 403));
    assert!(rows(&auth).is_empty());
    let event = only_event(&auth);
    assert_eq!(event.event, SET);
    assert_eq!(event.user.as_deref(), Some(owner.user.id.as_str()));
    assert_eq!(event.detail, json!({"group": "settings:backup", "fn": "set", "outcome": "forbidden"}));
}

#[tokio::test]
async fn a_forbidden_of_the_check_writes_the_refusal_event() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    let write = write_of("backup.keep", SettingChange::Set(json!(1)));
    let check: SettingCheck = Box::new(|_, _, _| Err(AuthError::new("forbidden", 403, "no")));
    assert_eq!(code(run(&auth, &owner, write, check)), ("forbidden", 403));
    assert!(rows(&auth).is_empty());
    assert_eq!(only_event(&auth).detail["outcome"], "forbidden");
}

#[tokio::test]
async fn an_ended_session_in_the_transaction_is_session_ended() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    test_write(&auth, "UPDATE _sessions SET ended_at = 1 WHERE id = ?1", &owner.caller.session);
    let write = write_of("backup.keep", SettingChange::Set(json!(1)));
    assert_eq!(code(run(&auth, &owner, write, in_use(None))), ("session_ended", 401));
    assert!(rows(&auth).is_empty());
    assert!(events(&auth).is_empty());
}

#[tokio::test]
async fn a_refused_check_writes_nothing() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    let write = write_of("backup.keep", SettingChange::Set(json!(-1)));
    let check: SettingCheck = Box::new(|_, _, _| Err(AuthError::new("invalid_value", 400, "backup.keep is not a count")));
    assert_eq!(code(run(&auth, &owner, write, check)), ("invalid_value", 400));
    assert!(rows(&auth).is_empty());
    assert!(events(&auth).is_empty());
}

/// An org setting has no `.` in its key. It has its own rules, so this write refuses it.
#[tokio::test]
async fn a_key_of_an_org_setting_is_not_written() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    let write = write_of("requireMfa", SettingChange::Set(json!(false)));
    assert_eq!(code(run(&auth, &owner, write, in_use(None))), ("invalid_request", 400));
    assert!(events(&auth).is_empty());
}

#[tokio::test]
async fn a_value_over_the_limit_is_invalid() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    // The JSON text of a string has two quotes.
    let write = |bytes: usize| write_of("mail.from", SettingChange::Set(json!("a".repeat(bytes - 2))));
    assert_eq!(code(run(&auth, &owner, write(MAX_SETTING_JSON + 1), in_use(None))), ("invalid_value", 400));
    assert!(rows(&auth).is_empty());
    assert!(events(&auth).is_empty());
    run(&auth, &owner, write(MAX_SETTING_JSON), in_use(None)).expect("a value at the limit");
    assert_eq!(rows(&auth)["mail.from"].0.len(), MAX_SETTING_JSON);
}

#[tokio::test]
async fn a_long_value_is_cut_in_the_event() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    // Two-byte characters after the quote: byte 1,024 is inside a character.
    let long = "é".repeat(1536);
    let old = "b".repeat(2000);
    run(&auth, &owner, write_of("mail.from", SettingChange::Set(json!(long))), in_use(Some(json!(old)))).expect("the write");
    let detail = only_event(&auth).detail;
    assert_eq!(detail["truncated"], true);
    assert_eq!(detail["value"], json!(format!("\"{}", "é".repeat((EVENT_VALUE_BYTES - 1) / 2))));
    assert_eq!(detail["old"], json!(format!("\"{}", "b".repeat(EVENT_VALUE_BYTES - 1))));
    assert_eq!(rows(&auth)["mail.from"].0, format!("\"{long}\""), "the row holds the whole value");
}

#[tokio::test]
async fn a_sensitive_key_has_no_value_in_its_event() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    let write = SettingWrite { sensitive: true, ..write_of("mail.smtp.username", SettingChange::Set(json!("new-name"))) };
    run(&auth, &owner, write, in_use(Some(json!("old-name")))).expect("a set");
    let write = SettingWrite { sensitive: true, ..write_of("mail.smtp.username", SettingChange::Remove) };
    run(&auth, &owner, write, in_use(Some(json!("new-name")))).expect("a remove");
    let details: Vec<Value> = events(&auth).into_iter().map(|event| event.detail).collect();
    let detail =
        |function: &str| json!({"group": "settings:backup", "fn": function, "outcome": "ok", "key": "mail.smtp.username", "changed": true});
    assert_eq!(details, [detail("set"), detail("remove")]);
}

#[tokio::test]
async fn the_step_up_write_has_old_and_new() {
    let auth = TestAuth::start(patch()).await;
    let root = superuser(&auth).await;
    let write = SettingWrite {
        need: WriteNeed::SuperuserSession,
        call_group: group("settings:api"),
        kind: STEP_UP,
        ..write_of("api.tokenStepUp", SettingChange::Set(json!("off")))
    };
    run(&auth, &root, write, in_use(Some(json!("required")))).expect("the write");
    let event = only_event(&auth);
    assert_eq!(event.event, STEP_UP);
    let detail = json!({"group": "settings:api", "fn": "set", "outcome": "ok", "key": "api.tokenStepUp",
        "old": "required", "new": "off"});
    assert_eq!(event.detail, detail);
}

/// Two writes commit `off`, then `required`. Their callers set the live value in the other order: the value of the
/// later commit stays.
#[tokio::test]
async fn an_earlier_write_applied_late_does_not_replace_a_later_one() {
    let auth = TestAuth::start(patch()).await;
    let root = superuser(&auth).await;
    let write = |value: &str| {
        let write = SettingWrite {
            need: WriteNeed::SuperuserSession,
            call_group: group("settings:api"),
            kind: STEP_UP,
            ..write_of("api.tokenStepUp", SettingChange::Set(json!(value)))
        };
        run(&auth, &root, write, in_use(None)).expect("the write").order
    };
    let (off, required) = (write("off"), write("required"));
    assert!(required > off, "the order of the commits: {off}, {required}");
    auth.auth().set_token_step_up(required, TokenStepUp::Required);
    auth.auth().set_token_step_up(off, TokenStepUp::Off);
    assert_eq!(auth.auth().token_step_up(), TokenStepUp::Required);
}

/// A sensitive key has no value in its event, also when the event is the one of `api.tokenStepUp`.
#[tokio::test]
async fn a_sensitive_step_up_write_is_written() {
    let auth = TestAuth::start(patch()).await;
    let root = superuser(&auth).await;
    let write = SettingWrite {
        need: WriteNeed::SuperuserSession,
        kind: STEP_UP,
        sensitive: true,
        ..write_of("api.tokenStepUp", SettingChange::Set(json!("off")))
    };
    run(&auth, &root, write, in_use(Some(json!("required")))).expect("the write");
    assert_eq!(only_event(&auth).detail["changed"], true);
}

#[test]
fn the_need_of_a_write() {
    let user = |superuser: bool, api_token: bool| Actor::User {
        id: UserId::from("someone".to_string()),
        session: "s".to_string(),
        superuser,
        role: "owner".to_string(),
        api_token,
    };
    let all = GroupSet::all();
    let none = GroupSet::default();
    let holds = |need: &WriteNeed, superuser: bool, kind: SessionKind, groups: &GroupSet| {
        need_holds(need, &user(superuser, kind == SessionKind::ApiToken), kind, groups)
    };
    let session = WriteNeed::SuperuserSession;
    assert!(holds(&session, true, SessionKind::User, &all));
    assert!(!holds(&session, true, SessionKind::ApiToken, &all));
    assert!(!holds(&session, false, SessionKind::User, &all));
    let groups = WriteNeed::Groups(vec![group("settings:upgrades"), group("packages")]);
    assert!(holds(&groups, false, SessionKind::User, &all));
    assert!(!holds(&groups, false, SessionKind::User, &none));
    assert!(!holds(&WriteNeed::Groups(Vec::new()), true, SessionKind::User, &all));
    let either = WriteNeed::SuperuserOr(vec![group("settings:mail"), group("secrets:mail")]);
    assert!(holds(&either, true, SessionKind::User, &none));
    assert!(holds(&either, false, SessionKind::User, &all));
    assert!(!holds(&either, false, SessionKind::User, &none));
}

/// `Groups` needs each group of the list: an owner holds `settings:backup` but not `packages`.
#[tokio::test]
async fn one_group_of_two_is_forbidden() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    let write = SettingWrite {
        need: WriteNeed::Groups(vec![group("settings:backup"), group("packages")]),
        ..write_of("backup.keep", SettingChange::Set(json!(1)))
    };
    assert_eq!(code(run(&auth, &owner, write, in_use(None))), ("forbidden", 403));
    assert!(rows(&auth).is_empty());
}

#[tokio::test]
async fn a_package_or_impersonation_caller_is_not_allowed() {
    let auth = TestAuth::start(patch()).await;
    let owner = owner(&auth).await;
    let other = superuser(&auth).await;
    let write = || write_of("backup.keep", SettingChange::Set(json!(1)));
    for kind in [SessionKind::Impersonation, SessionKind::Package] {
        let caller = Caller { kind, ..owner.caller.clone() };
        let result = auth.auth().operator_setting_write(&caller, &owner.actor, write(), in_use(None), &Source::default());
        assert_eq!(code(result), ("not_allowed", 403), "{kind:?}");
    }
    // An actor that is not the caller.
    let result = auth.auth().operator_setting_write(&owner.caller, &other.actor, write(), in_use(None), &Source::default());
    assert_eq!(code(result), ("not_allowed", 403));
    assert!(rows(&auth).is_empty());
    assert!(events(&auth).is_empty());
}

#[tokio::test]
async fn a_token_writes_with_its_groups_but_not_as_a_session() {
    let auth = TestAuth::start(patch()).await;
    let user = auth.make_superuser().await;
    let token = token_of(&auth, user).await;
    let step_up = SettingWrite { need: WriteNeed::SuperuserSession, ..write_of("backup.keep", SettingChange::Set(json!(1))) };
    assert_eq!(code(run(&auth, &token, step_up, in_use(None))), ("forbidden", 403));
    run(&auth, &token, write_of("backup.keep", SettingChange::Set(json!(1))), in_use(None)).expect("a write of a token");
    let written = events(&auth).pop().expect("an event");
    assert_eq!(written.api_token.as_deref(), Some(token.caller.session.as_str()));
    assert_eq!(rows(&auth)["backup.keep"].1.as_deref(), Some(token.user.id.as_str()));
}

#[tokio::test]
async fn the_token_step_up_cell_is_read_by_the_step_up_check() {
    let auth = TestAuth::start(patch()).await;
    let user = auth.make_superuser().await;
    let token = token_of(&auth, user).await;
    let check = || {
        let group = group("settings:api");
        let call = OperatorCall { group: &group, function: "set", need: StepUpNeed::Grantable };
        match auth.auth().operator_step_up(&token.caller, &token.actor, call, None, &Source::default()) {
            Ok(StepUpProof::NotRequired) => "notRequired",
            Ok(proof) => panic!("{proof:?}"),
            Err(refusal) => refusal.reason.map_or("other", GrantReason::code),
        }
    };
    assert_eq!(auth.auth().token_step_up(), TokenStepUp::Required);
    assert_eq!(check(), "grant_missing");
    auth.auth().set_token_step_up(1, TokenStepUp::Off);
    assert_eq!(auth.auth().token_step_up(), TokenStepUp::Off);
    assert_eq!(check(), "notRequired");
    auth.auth().set_token_step_up(2, TokenStepUp::Required);
    assert_eq!(check(), "grant_missing");
}

#[tokio::test]
async fn the_system_event_writer_writes_an_auto_upgrade_row() {
    let auth = TestAuth::start(patch()).await;
    let now = auth.clock().now_ms();
    let source = Source::default();
    let event = OperatorEvent {
        at: now,
        actor: &Actor::System,
        source: &source,
        group: "packages",
        function: Some("auto_upgrade"),
        outcome: "failed",
        extra: json!({"runId": "r1", "reason": "npm_unreachable"}),
    };
    auth.auth().operator_event("operator.packages.auto_upgrade", event).expect("the event");
    let written = only_event(&auth);
    assert_eq!(written.event, "operator.packages.auto_upgrade");
    assert_eq!((written.at, written.user.as_deref(), written.actor.as_deref()), (now, None, Some("system")));
    let detail = json!({"group": "packages", "fn": "auto_upgrade", "outcome": "failed", "runId": "r1", "reason": "npm_unreachable"});
    assert_eq!(written.detail, detail);
}

/// The event of a secret and the event of a removed value have no key for the value.
#[tokio::test]
async fn a_secret_event_cannot_hold_a_value() {
    let auth = TestAuth::start(patch()).await;
    let refused: BTreeSet<(&str, &str)> =
        BTreeSet::from([("operator.secrets.set", "value"), ("operator.secrets.removed", "old"), (REMOVED, "value")]);
    for (kind, key) in refused {
        let written = auth.database().system_write(Vec::new(), move |tx| {
            let source = Source::default();
            let event = OperatorEvent {
                at: 1,
                actor: &Actor::System,
                source: &source,
                group: "secrets:mail",
                function: Some("set"),
                outcome: "ok",
                extra: json!({ key: "x" }),
            };
            record_operator_in(tx, kind, event)
        });
        let message = written.expect_err("a refused key").to_string();
        assert!(message.contains("is not a detail key"), "{kind}: {message}");
    }
    assert!(events(&auth).is_empty());
}
