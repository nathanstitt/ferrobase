//! The operator path of the stored secrets and of `requireMfa`. No test waits on real time.
use ferrobase_auth::{
    Actor, AuthError, AuthResult,
    config_secrets::SecretSource,
    events::Source,
    operator::OperatorGroup,
    operator_settings::{SecretCheck, WriteNeed},
    ops,
    test_support::{SettingsPatch, TestAuth, TestEvent, TestUser},
};
use ferrobase_sync::auth::SessionKind;
use serde_json::{Value, json};
use zeroize::Zeroizing;

const MARKER: &str = "fb-marker-operator-7c28";
const MAIL: &str = "mail.smtp.password";
const BACKUP: &str = "backup.s3.secretAccessKey";
const LIST: &str = "probe.hosts";
const SET: &str = "operator.secrets.set";
const REMOVED: &str = "operator.secrets.removed";
const MFA: &str = "operator.mfa.set";

fn patch() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,member")
        .set("operator.permissions", r#"{"owner": ["secrets:mail", "mfa"]}"#)
        .secret_key(MAIL, false)
        .secret_key(BACKUP, false)
        .repeat_secret_key(LIST, |host| Some(host.to_string()))
}

async fn signed(auth: &TestAuth, user: &TestUser) -> Actor {
    let signed = auth.sign_in(user).await;
    auth.auth().actor_of(&signed.session).expect("the read").expect("a live session")
}

async fn owner(auth: &TestAuth) -> (TestUser, Actor) {
    let user = auth.make_user("owner").await;
    let actor = signed(auth, &user).await;
    (user, actor)
}

fn need(section: &str) -> WriteNeed {
    WriteNeed::Groups(vec![OperatorGroup::parse(&format!("secrets:{section}")).expect("a group")])
}

/// A check of the remove that refuses nothing.
fn unchecked() -> SecretCheck {
    Box::new(|_, _| Ok(()))
}

/// The dry run of the operator path: it gives the view that the answers need, and refuses what a write refuses of the key.
#[tokio::test]
async fn the_check_of_a_dry_run_gives_the_view_and_refuses_as_a_write() {
    let restart = "pkg.demo.token";
    let auth = TestAuth::start(patch().secret_key(restart, true).env("FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY", MARKER)).await;
    let secrets = auth.auth().secrets();
    let view = secrets.operator_check(auth.auth(), restart).expect("a view");
    assert_eq!((view.restart_needed, view.source), (true, None));
    let view = secrets.operator_check(auth.auth(), MAIL).expect("a view");
    assert_eq!((view.restart_needed, view.source), (false, None));
    assert_eq!(code(secrets.operator_check(auth.auth(), BACKUP)), ("set_by_deployment", 409));
    assert_eq!(code(secrets.operator_check(auth.auth(), LIST)), ("invalid_request", 400));
    assert_eq!(code(secrets.operator_check(auth.auth(), "no.such")), ("invalid_request", 400));
}

#[tokio::test]
async fn a_refused_check_keeps_the_secret() {
    let auth = TestAuth::start(patch()).await;
    let root = auth.make_superuser().await;
    let actor = signed(&auth, &root).await;
    let secrets = auth.auth().secrets();
    let need = WriteNeed::SuperuserOr(Vec::new());
    for key in [MAIL, BACKUP] {
        secrets.operator_set(auth.auth(), &actor, SessionKind::User, key, value(), &need, &Source::default()).expect("a set");
    }
    let before = *secrets.changes().borrow();
    let check: SecretCheck = Box::new(|rows, stored| {
        let seen = format!("{rows:?} {stored:?}");
        Err(AuthError::new("invalid_value", 400, seen))
    });
    let refused = secrets.operator_remove(auth.auth(), &actor, SessionKind::User, MAIL, &need, check, &Source::default());
    let Err(refused) = refused else { panic!("the check refuses") };
    assert_eq!((refused.code, refused.message), ("invalid_value", format!("{{}} {{{BACKUP:?}, {MAIL:?}}}")));
    assert_eq!(secret_rows(&auth), 2);
    assert_eq!(*secrets.changes().borrow(), before);
    assert!(events(&auth, REMOVED).is_empty());
}

fn value() -> Zeroizing<String> {
    Zeroizing::new(MARKER.to_string())
}

/// The code and status of a refusal. Its message never holds the value.
fn code<T: std::fmt::Debug>(result: AuthResult<T>) -> (&'static str, u16) {
    match result {
        Ok(value) => panic!("a refusal was expected: {value:?}"),
        Err(AuthError { code, status, message, .. }) => {
            assert!(!message.contains(MARKER), "{message}");
            (code, status)
        }
    }
}

fn secret_rows(auth: &TestAuth) -> i64 {
    auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM _secrets", [], |row| row.get(0))).expect("a count")
}

fn events(auth: &TestAuth, prefix: &str) -> Vec<TestEvent> {
    auth.events().into_iter().filter(|event| event.event.starts_with(prefix)).collect()
}

fn kinds_and_details(events: &[TestEvent]) -> Vec<(String, Value)> {
    events.iter().map(|event| (event.event.clone(), event.detail.clone())).collect()
}

fn no_marker_in_events(auth: &TestAuth) {
    for event in auth.events() {
        assert!(!event.detail.to_string().contains(MARKER), "{}", event.event);
    }
}

#[tokio::test]
async fn a_role_with_the_secret_group_sets_and_removes_a_secret() {
    let auth = TestAuth::start(patch()).await;
    let (user, actor) = owner(&auth).await;
    let secrets = auth.auth().secrets();
    let changes = secrets.changes();
    let before = *changes.borrow();

    let view =
        secrets.operator_set(auth.auth(), &actor, SessionKind::User, MAIL, value(), &need("mail"), &Source::default()).expect("a set");
    assert_eq!((view.source, view.updated_by.as_deref()), (Some(SecretSource::Database), Some(user.id.as_str())));
    assert_eq!(*changes.borrow(), before + 1);
    let listed = secrets.list(auth.auth()).expect("a list");
    let shown = listed.iter().find(|view| view.key == MAIL).expect("the key");
    assert_eq!(shown.source, Some(SecretSource::Database));
    let (plain, _) = secrets.get(auth.auth(), MAIL).expect("a read").expect("a value");
    assert_eq!(plain.as_str(), MARKER);

    let gone = secrets.operator_remove(auth.auth(), &actor, SessionKind::User, MAIL, &need("mail"), unchecked(), &Source::default());
    assert!(gone.expect("a remove"));
    assert_eq!(*changes.borrow(), before + 2);
    let again = secrets.operator_remove(auth.auth(), &actor, SessionKind::User, MAIL, &need("mail"), unchecked(), &Source::default());
    assert!(!again.expect("a remove of no row"));
    assert_eq!(*changes.borrow(), before + 2);
    assert_eq!(secret_rows(&auth), 0);

    let detail = |function: &str| json!({"group": "secrets:mail", "fn": function, "outcome": "ok", "key": MAIL});
    let written = events(&auth, "operator.");
    assert_eq!(kinds_and_details(&written), [(SET.to_string(), detail("set")), (REMOVED.to_string(), detail("remove"))]);
    assert!(written.iter().all(|event| event.user.as_deref() == Some(user.id.as_str())));
    assert!(events(&auth, "secret.").is_empty());
    no_marker_in_events(&auth);
}

#[tokio::test]
async fn an_env_secret_refuses_with_set_by_deployment() {
    let auth = TestAuth::start(patch().env("FERROBASE_MAIL_SMTP_PASSWORD", MARKER)).await;
    let (_, actor) = owner(&auth).await;
    let secrets = auth.auth().secrets();
    assert_eq!(secrets.deployment_source(MAIL), Some(SecretSource::Env));
    assert_eq!(secrets.deployment_source(BACKUP), None);
    let set = secrets.operator_set(auth.auth(), &actor, SessionKind::User, MAIL, value(), &need("mail"), &Source::default());
    let error = set.expect_err("the env holds the key");
    assert_eq!((error.code, error.status), ("set_by_deployment", 409));
    assert!(error.message.contains(MAIL) && error.message.contains("env") && !error.message.contains(MARKER), "{}", error.message);
    let remove = secrets.operator_remove(auth.auth(), &actor, SessionKind::User, MAIL, &need("mail"), unchecked(), &Source::default());
    assert_eq!(code(remove), ("set_by_deployment", 409));
    assert_eq!(secret_rows(&auth), 0);
    assert!(events(&auth, "operator.").is_empty());
}

#[tokio::test]
async fn a_role_without_the_group_is_forbidden() {
    let auth = TestAuth::start(patch()).await;
    let (user, actor) = owner(&auth).await;
    let secrets = auth.auth().secrets();
    let set = |key: &str, section: &str| {
        secrets.operator_set(auth.auth(), &actor, SessionKind::User, key, value(), &need(section), &Source::default())
    };
    // Before the transaction.
    assert_eq!(code(set(BACKUP, "backup")), ("forbidden", 403));
    let remove = secrets.operator_remove(auth.auth(), &actor, SessionKind::User, BACKUP, &need("backup"), unchecked(), &Source::default());
    assert_eq!(code(remove), ("forbidden", 403));
    // In the transaction: the actor still says `owner`.
    let root = auth.make_superuser().await;
    let root = signed(&auth, &root).await;
    auth.patch_user(&root, &user.id, &json!({"role": "member"})).await.expect("the new role");
    assert_eq!(code(set(MAIL, "mail")), ("forbidden", 403));
    let remove = secrets.operator_remove(auth.auth(), &actor, SessionKind::User, MAIL, &need("mail"), unchecked(), &Source::default());
    assert_eq!(code(remove), ("forbidden", 403));

    assert_eq!(secret_rows(&auth), 0);
    let refused = |group: &str, function: &str| json!({"group": group, "fn": function, "outcome": "forbidden"});
    let expected = [
        (SET.to_string(), refused("secrets:backup", "set")),
        (REMOVED.to_string(), refused("secrets:backup", "remove")),
        (SET.to_string(), refused("secrets:mail", "set")),
        (REMOVED.to_string(), refused("secrets:mail", "remove")),
    ];
    assert_eq!(kinds_and_details(&events(&auth, "operator.")), expected);
    no_marker_in_events(&auth);
}

#[tokio::test]
async fn the_operator_path_takes_no_list_no_bad_value_and_no_limited_session() {
    let auth = TestAuth::start(patch()).await;
    let root = auth.make_superuser().await;
    let actor = signed(&auth, &root).await;
    let secrets = auth.auth().secrets();
    let need = WriteNeed::SuperuserOr(Vec::new());
    let set =
        |kind, key: &str, value: Zeroizing<String>| secrets.operator_set(auth.auth(), &actor, kind, key, value, &need, &Source::default());
    let list = set(SessionKind::User, LIST, Zeroizing::new(format!("host={MARKER}")));
    assert_eq!(code(list), ("invalid_request", 400));
    let remove = secrets.operator_remove(auth.auth(), &actor, SessionKind::User, LIST, &need, unchecked(), &Source::default());
    assert_eq!(code(remove), ("invalid_request", 400));
    assert_eq!(code(set(SessionKind::User, "no.such", value())), ("invalid_request", 400));
    assert_eq!(code(set(SessionKind::User, MAIL, Zeroizing::new(String::new()))), ("invalid_request", 400));
    for kind in [SessionKind::Impersonation, SessionKind::Package] {
        assert_eq!(code(set(kind, MAIL, value())), ("not_allowed", 403), "{kind:?}");
        let remove = secrets.operator_remove(auth.auth(), &actor, kind, MAIL, &need, unchecked(), &Source::default());
        assert_eq!(code(remove), ("not_allowed", 403), "{kind:?}");
        let mfa = ops::operator_mfa_set(auth.auth(), &actor, kind, true, &Source::default());
        assert_eq!(code(mfa), ("not_allowed", 403), "{kind:?}");
    }
    assert_eq!(secret_rows(&auth), 0);
    assert!(events(&auth, "operator.").is_empty());
}

#[tokio::test]
async fn a_held_secret_is_refused_after_the_group() {
    let auth = TestAuth::start(patch()).await;
    let (_, actor) = owner(&auth).await;
    assert!(auth.auth().supervise([MAIL.to_string(), BACKUP.to_string()].into_iter().collect()));
    let secrets = auth.auth().secrets();
    let set = |key: &str, section: &str| {
        secrets.operator_set(auth.auth(), &actor, SessionKind::User, key, value(), &need(section), &Source::default())
    };
    assert_eq!(code(set(BACKUP, "backup")), ("forbidden", 403));
    assert_eq!(code(set(MAIL, "mail")), ("shard_level_key", 403));
    let remove = secrets.operator_remove(auth.auth(), &actor, SessionKind::User, MAIL, &need("mail"), unchecked(), &Source::default());
    assert_eq!(code(remove), ("shard_level_key", 403));
    assert_eq!(secret_rows(&auth), 0);
}

#[tokio::test]
async fn the_cli_path_keeps_its_rules() {
    let auth = TestAuth::start(patch()).await;
    let (_, user) = owner(&auth).await;
    let secrets = auth.auth().secrets();
    assert_eq!(code(secrets.set(auth.auth(), &user, MAIL, value())), ("forbidden", 403));
    let cli = Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    secrets.set(auth.auth(), &cli, MAIL, value()).expect("a set");
    assert_eq!(events(&auth, "secret.set").len(), 1);
    assert!(events(&auth, "operator.").is_empty());
}

#[tokio::test]
async fn the_mfa_write_writes_both_events() {
    let auth = TestAuth::start(patch()).await;
    let (user, actor) = owner(&auth).await;
    let source = Source { ip: "a.b.c.0/24".into(), user_agent: "probe".into() };
    ops::operator_mfa_set(auth.auth(), &actor, SessionKind::User, true, &source).expect("the write");
    assert_eq!(ops::settings_get(auth.auth()).expect("a read"), json!({"requireMfa": true}));
    let mut written = events(&auth, "mfa.required_changed");
    written.extend(events(&auth, "operator."));
    let detail = json!({"group": "mfa", "fn": "set", "outcome": "ok", "value": true});
    assert_eq!(kinds_and_details(&written), [("mfa.required_changed".to_string(), json!({"value": true})), (MFA.to_string(), detail)]);
    for event in &written {
        assert_eq!((event.ip.as_str(), event.user_agent.as_str()), ("a.b.c.0/24", "probe"), "{}", event.event);
    }
    assert_eq!(written[1].user.as_deref(), Some(user.id.as_str()));
}

#[tokio::test]
async fn a_member_or_a_lost_group_cannot_write_mfa() {
    let auth = TestAuth::start(patch()).await;
    let member = auth.make_user("member").await;
    let member = signed(&auth, &member).await;
    let set = |actor: &Actor| ops::operator_mfa_set(auth.auth(), actor, SessionKind::User, true, &Source::default());
    assert_eq!(code(set(&member)), ("forbidden", 403));
    let (user, stale) = owner(&auth).await;
    let root = auth.make_superuser().await;
    let root = signed(&auth, &root).await;
    auth.patch_user(&root, &user.id, &json!({"role": "member"})).await.expect("the new role");
    assert_eq!(code(set(&stale)), ("forbidden", 403));
    assert_eq!(ops::settings_get(auth.auth()).expect("a read"), json!({"requireMfa": false}));
    assert!(events(&auth, "mfa.required_changed").is_empty());
    let refused = json!({"group": "mfa", "fn": "set", "outcome": "forbidden"});
    assert_eq!(kinds_and_details(&events(&auth, "operator.")), [(MFA.to_string(), refused.clone()), (MFA.to_string(), refused)]);
}

#[tokio::test]
async fn a_held_mfa_setting_is_refused_after_the_group() {
    let auth = TestAuth::start(patch()).await;
    let (_, actor) = owner(&auth).await;
    let member = auth.make_user("member").await;
    let member = signed(&auth, &member).await;
    assert!(auth.auth().supervise(["requireMfa".to_string()].into_iter().collect()));
    let set = |actor: &Actor| ops::operator_mfa_set(auth.auth(), actor, SessionKind::User, true, &Source::default());
    assert_eq!(code(set(&member)), ("forbidden", 403));
    assert_eq!(code(set(&actor)), ("shard_level_key", 403));
    assert_eq!(ops::settings_get(auth.auth()).expect("a read"), json!({"requireMfa": false}));
}
