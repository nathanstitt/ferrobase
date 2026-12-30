//! The read of the auth event log by a superuser and by a manager (the plan of the read by managers, Task 2): the
//! reader of an actor, the manager view (its kinds, its subjects, the request fields and the projection of the detail), the
//! filters and the pages. The tests use TinyCld's settings: `roles: owner, admin, member, guest`, `managerRoles: owner,
//! admin`. No test waits on real time: the server's clock is a `TestClock`.
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    time::Duration,
};

use ferrobase_auth::{
    Actor, Caller,
    account::{EVENTS_PAGE, EventView},
    app_passwords::BasicProtocol,
    events::{EVENTS, EventFields, Source, record},
    events_read::{EventFilter, EventQuery, EventReader, MANAGER_EVENTS, USER_BYTES},
    operator::{OPERATOR_EVENTS, OperatorEvent, record_operator_in},
    test_support::{NewTestUser, Reply, SettingsPatch, TestAuth, TestUser},
    totp,
};
use ferrobase_data::{Clock as _, UserId, WriteError, test_id};
use ferrobase_sync::auth::SessionKind;
use serde_json::{Value, json};

fn tinycld() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
}

const CLI: Actor = Actor::Cli { uid: 0 };

/// The address and the user agent of the rows that the tests write.
fn source() -> Source {
    Source { ip: "203.0.113.0/24".to_string(), user_agent: "events-read-agent/1.0".to_string() }
}

/// The detail keys of `kind` in [`MANAGER_EVENTS`], or `None` for a kind that only a superuser reads.
fn listed(kind: &str) -> Option<&'static [&'static str]> {
    MANAGER_EVENTS.iter().find(|(name, _)| *name == kind).map(|(_, keys)| *keys)
}

fn key_set(detail: &Value) -> BTreeSet<String> {
    detail.as_object().map_or_else(BTreeSet::new, |map| map.keys().cloned().collect())
}

fn code(error: &ferrobase_auth::AuthError) -> &str {
    error.code
}

/// One row, written with `record` in its own system write. Returns the row id.
#[derive(Clone)]
struct Row {
    kind: &'static str,
    user: Option<String>,
    at: i64,
    actor: Option<Actor>,
    session: Option<String>,
    api_token: Option<String>,
    detail: Value,
}

impl Row {
    fn new(kind: &'static str, user: Option<&str>, at: i64) -> Row {
        Row { kind, user: user.map(str::to_string), at, actor: None, session: None, api_token: None, detail: json!({}) }
    }
}

async fn write_rows(auth: &TestAuth, rows: Vec<Row>) -> Vec<i64> {
    let db = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || {
        db.system_write(Vec::new(), move |tx| {
            let source = source();
            let mut ids = Vec::new();
            for row in rows {
                let fields = EventFields {
                    at: row.at,
                    user: row.user.as_deref(),
                    actor: row.actor.as_ref(),
                    session: row.session.as_deref(),
                    api_token: row.api_token.as_deref(),
                    source: &source,
                    detail: row.detail.clone(),
                };
                record(tx, row.kind, fields).map_err(|error| WriteError::Storage(error.message))?;
                ids.push(tx.last_insert_rowid());
            }
            Ok(ids)
        })
    })
    .await
    .expect("the write ends")
    .expect("the write")
    .1
}

/// One row of each kind of [`EVENTS`] about `user`, with each listed key and the planted key `planted`.
async fn each_kind_about(auth: &TestAuth, user: Option<&str>) -> Vec<(&'static str, i64)> {
    let rows: Vec<Row> = EVENTS
        .iter()
        .map(|kind| {
            let mut detail = serde_json::Map::new();
            for key in listed(kind).unwrap_or(&[]) {
                detail.insert((*key).to_string(), json!(format!("v-{key}")));
            }
            detail.insert("planted".to_string(), json!(format!("s3cret-{kind}")));
            Row { detail: Value::Object(detail), ..Row::new(kind, user, 1_000) }
        })
        .collect();
    let ids = write_rows(auth, rows).await;
    EVENTS.iter().copied().zip(ids).collect()
}

/// Each row of the reads of `reader` with `query`, page after page to the end.
fn read_all(auth: &TestAuth, reader: &EventReader, query: &EventQuery) -> Vec<EventView> {
    let mut all = Vec::new();
    let mut before = query.before;
    loop {
        let page = auth.auth().read_events(reader, EventQuery { before, ..query.clone() }).expect("a page");
        all.extend(page.events);
        match page.next {
            Some(next) => before = Some(next),
            None => return all,
        }
    }
}

/// Each row of R11 for `user`, page after page to the end.
fn own_all(auth: &TestAuth, user: &str) -> Vec<EventView> {
    let caller = Caller { user: UserId::from(user.to_string()), session: String::new(), kind: SessionKind::User, scopes: None };
    let mut all = Vec::new();
    let mut before = None;
    loop {
        let page = auth.auth().own_events(&caller, before, 100).expect("a page of R11");
        all.extend(page.events);
        match page.next {
            Some(next) => before = Some(next),
            None => return all,
        }
    }
}

/// The actor of a new session of `user`, read as the routes read it.
async fn actor_of(auth: &TestAuth, user: &TestUser) -> Actor {
    let signed = auth.sign_in(user).await;
    auth.auth().actor_of(&signed.session).expect("a read").expect("the session")
}

async fn reader_of(auth: &TestAuth, user: &TestUser) -> Result<EventReader, ferrobase_auth::AuthError> {
    let actor = actor_of(auth, user).await;
    EventReader::of(auth.auth().settings(), &actor)
}

async fn cli<T: Send + 'static>(
    auth: &TestAuth,
    work: impl FnOnce(&ferrobase_auth::Auth) -> ferrobase_auth::AuthResult<T> + Send + 'static,
) -> T {
    let service = auth.auth().clone();
    ferrobase_spawn::spawn_blocking(move || work(&service)).await.expect("the op ends").expect("the op")
}

fn marks_of(auth: &TestAuth, ids: &[i64]) -> Vec<i64> {
    let ids = serde_json::to_string(ids).expect("json");
    auth.database()
        .auth_read(move |conn| {
            conn.prepare("SELECT subject_superuser FROM _auth_events WHERE id IN (SELECT value FROM json_each(?1)) ORDER BY id")?
                .query_map([ids], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()
        })
        .expect("the marks")
}

/// The subjects of the matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subject {
    /// The manager that reads.
    Reader,
    /// A member: a role below the manager's.
    Managed,
    /// A superuser.
    Superuser,
    /// A deleted member.
    Deleted,
    /// A user with a role that is not in `auth.roles`.
    UnknownRole,
    /// An admin, as the manager.
    Peer,
    /// An owner.
    Higher,
    /// A superuser that was demoted after its rows were written.
    Demoted,
    /// A member that was promoted to superuser after its rows were written.
    Promoted,
    /// A deleted superuser, with rows written after the delete (`subject_superuser` 0).
    DeletedExSuperuser,
    /// No subject.
    Nobody,
}

/// The rows of one subject of the matrix: the subject, its user id, and the id of the row of each kind.
type Written = (Subject, Option<String>, Vec<(&'static str, i64)>);

impl Subject {
    fn manager_sees(self) -> bool {
        matches!(self, Subject::Reader | Subject::Managed | Subject::Deleted | Subject::UnknownRole | Subject::Peer | Subject::Higher)
    }
}

/// The manager view: for each kind of `EVENTS` × each subject × each reader, the row is in or out of the reader's page
/// as the design says. A superuser reads each row with each key; a manager reads only the listed kinds about the own
/// user and each user that is not a superuser (also a peer and a higher role), with only the listed keys; R11 reads the
/// own rows; a member is `forbidden`.
#[tokio::test]
async fn manager_view_matrix() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let manager = auth.make_user("admin").await;
    let member = auth.make_user("member").await;
    let superuser = auth.make_superuser().await;
    let deleted = auth.make_user("member").await;
    let unknown = auth.make_user_with(NewTestUser { role: "contractor".to_string(), ..NewTestUser::default() }).await;
    let peer = auth.make_user("admin").await;
    let higher = auth.make_user("owner").await;
    let demoted = auth.make_superuser().await;
    let promoted = auth.make_user("member").await;
    let deleted_root = auth.make_superuser().await;

    let id = deleted.id.clone();
    cli(&auth, move |service| ferrobase_auth::ops::user_delete(service, &CLI, &id)).await;
    let id = deleted_root.id.clone();
    cli(&auth, move |service| ferrobase_auth::ops::user_delete(service, &CLI, &id)).await;
    auth.user_changes_settled().await;

    let mut written: Vec<Written> = Vec::new();
    for (subject, user) in [
        (Subject::Reader, Some(&manager)),
        (Subject::Managed, Some(&member)),
        (Subject::Superuser, Some(&superuser)),
        (Subject::Deleted, Some(&deleted)),
        (Subject::UnknownRole, Some(&unknown)),
        (Subject::Peer, Some(&peer)),
        (Subject::Higher, Some(&higher)),
        (Subject::Demoted, Some(&demoted)),
        (Subject::Promoted, Some(&promoted)),
        (Subject::DeletedExSuperuser, Some(&deleted_root)),
        (Subject::Nobody, None),
    ] {
        let id = user.map(|user| user.id.clone());
        let rows = each_kind_about(&auth, id.as_deref()).await;
        written.push((subject, id, rows));
    }
    let ids_of = |wanted: Subject| -> Vec<i64> {
        written.iter().filter(|(subject, _, _)| *subject == wanted).flat_map(|(_, _, rows)| rows.iter().map(|(_, id)| *id)).collect()
    };
    assert!(marks_of(&auth, &ids_of(Subject::DeletedExSuperuser)).iter().all(|mark| *mark == 0), "rows after the delete have 0");
    assert!(marks_of(&auth, &ids_of(Subject::Demoted)).iter().all(|mark| *mark == 1), "rows of the superuser time have 1");
    let id = demoted.id.clone();
    cli(&auth, move |service| ferrobase_auth::ops::user_set_superuser(service, &CLI, &id, false)).await;
    let id = promoted.id.clone();
    cli(&auth, move |service| ferrobase_auth::ops::user_set_superuser(service, &CLI, &id, true)).await;
    auth.user_changes_settled().await;

    let as_manager = reader_of(&auth, &manager).await.expect("a manager reads");
    let EventReader::Manager(of_manager) = &as_manager else { panic!("a manager reader: {as_manager:?}") };
    assert_eq!((of_manager.id(), of_manager.role()), (manager.id.as_str(), "admin"));
    let as_root = reader_of(&auth, &root).await.expect("a superuser reads");
    assert_eq!(as_root, EventReader::Superuser);
    let refused = reader_of(&auth, &member).await.expect_err("reader member: forbidden");
    assert_eq!(code(&refused), "forbidden", "reader member");

    let page = |reader: &EventReader| -> BTreeMap<i64, EventView> {
        read_all(&auth, reader, &EventQuery::default()).into_iter().map(|event| (event.id, event)).collect()
    };
    let (manager_page, root_page) = (page(&as_manager), page(&as_root));
    let mut own: BTreeMap<String, BTreeSet<i64>> = BTreeMap::new();
    for (_, user, _) in &written {
        if let Some(user) = user {
            own.insert(user.clone(), own_all(&auth, user).into_iter().map(|event| event.id).collect());
        }
    }
    let every_id: BTreeSet<i64> = written.iter().flat_map(|(_, _, rows)| rows.iter().map(|(_, id)| *id)).collect();
    for (subject, user, rows) in &written {
        let mine: BTreeSet<i64> = rows.iter().map(|(_, id)| *id).collect();
        for (kind, id) in rows {
            let at = format!("kind {kind}, subject {subject:?}");
            let row = root_page.get(id).unwrap_or_else(|| panic!("{at}, reader superuser: the row is out"));
            assert_eq!(row.detail["planted"], format!("s3cret-{kind}"), "{at}, reader superuser: the planted key");
            let expected = subject.manager_sees() && listed(kind).is_some();
            assert_eq!(manager_page.contains_key(id), expected, "{at}, reader manager");
            if let Some(row) = manager_page.get(id) {
                let keys: BTreeSet<String> = listed(kind).unwrap_or(&[]).iter().map(|key| (*key).to_string()).collect();
                assert_eq!(key_set(&row.detail), keys, "{at}, reader manager: the listed keys only");
                assert_eq!((row.ip.as_str(), row.user_agent.as_str()), (source().ip.as_str(), source().user_agent.as_str()), "{at}");
            }
            if let Some(user) = user {
                assert!(own[user].contains(id), "{at}, reader the user itself (R11)");
            }
        }
        // R11 of the subject holds no row of the matrix about another subject.
        if let Some(user) = user {
            let others: BTreeSet<i64> = own[user].intersection(&every_id).copied().collect();
            assert_eq!(others, mine, "subject {subject:?}, reader the user itself (R11): only the own rows");
        }
    }
    let text = serde_json::to_string(&manager_page.values().collect::<Vec<_>>()).expect("json");
    assert!(!text.contains("s3cret-"), "reader manager: a planted key in the page");
    assert!(text.contains("v-method"), "the positive control: the listed keys are in the page");
}

/// The rule of the request fields: a manager reads `ip`, `user_agent`, `session` and `api_token` blank when the actor
/// is not the subject, or when the session is an impersonation session. A superuser reads them as stored.
#[tokio::test]
async fn request_fields_are_blank_for_another_actor() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let manager = auth.make_user("admin").await;
    let member = auth.make_user("member").await;
    let own_session = auth.sign_in(&member).await.session;
    let impersonation = auth.impersonation_session(&member, &root).await.session;
    let user_actor = |user: &TestUser, session: &str| Actor::User {
        id: UserId::from(user.id.clone()),
        session: session.to_string(),
        superuser: false,
        role: "member".to_string(),
        api_token: false,
    };
    let cases: Vec<(&str, Option<Actor>, String, bool)> = vec![
        ("the subject itself", Some(user_actor(&member, &own_session)), own_session.clone(), false),
        ("no actor", None, own_session.clone(), false),
        ("another user", Some(user_actor(&manager, "")), own_session.clone(), true),
        ("the system", Some(Actor::System), own_session.clone(), true),
        ("the CLI", Some(CLI), own_session.clone(), true),
        ("an impersonation session", Some(user_actor(&member, &impersonation)), impersonation.clone(), true),
    ];
    let rows: Vec<Row> = cases
        .iter()
        .map(|(_, actor, session, _)| Row {
            actor: actor.clone(),
            session: Some(session.clone()),
            api_token: Some("token-id-1".to_string()),
            ..Row::new("sign_in", Some(&member.id), 1_000)
        })
        .collect();
    let ids = write_rows(&auth, rows).await;
    let as_manager = reader_of(&auth, &manager).await.expect("a manager");
    let query = EventQuery { user: Some(member.id.clone()), ..EventQuery::default() };
    let of = |reader: &EventReader| -> BTreeMap<i64, EventView> {
        read_all(&auth, reader, &query).into_iter().map(|event| (event.id, event)).collect()
    };
    let (managed, full) = (of(&as_manager), of(&EventReader::Superuser));
    let stored = source();
    for ((name, actor, session, blank), id) in cases.iter().zip(&ids) {
        let root_row = full.get(id).unwrap_or_else(|| panic!("{name}: the superuser reads the row"));
        let as_stored = (stored.ip.clone(), stored.user_agent.clone(), Some(session.clone()), Some("token-id-1".to_string()));
        assert_eq!(
            (root_row.ip.clone(), root_row.user_agent.clone(), root_row.session.clone(), root_row.api_token.clone()),
            as_stored,
            "{name}: the superuser reads the fields as stored"
        );
        let row = managed.get(id).unwrap_or_else(|| panic!("{name}: the manager reads the row"));
        let expected = if *blank { (String::new(), String::new(), None, None) } else { as_stored };
        assert_eq!((row.ip.clone(), row.user_agent.clone(), row.session.clone(), row.api_token.clone()), expected, "{name}: the manager");
        assert_eq!(row.actor, root_row.actor, "{name}: the actor is as stored");
        assert_eq!(row.actor.is_some(), actor.is_some(), "{name}");
    }
}

/// The `impersonation` marks of the rows `ids`, in the order of the ids.
fn impersonation_marks(auth: &TestAuth, ids: &[i64]) -> Vec<i64> {
    let ids = serde_json::to_string(ids).expect("json");
    auth.database()
        .auth_read(move |conn| {
            conn.prepare("SELECT impersonation FROM _auth_events WHERE id IN (SELECT value FROM json_each(?1)) ORDER BY id")?
                .query_map([ids], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()
        })
        .expect("the marks")
}

/// Review of Task 2, Critical 1: the rows of an impersonation session stay blank for a manager after the trim deletes
/// the ended session row (`auth.sessionKeepDays`), because the row keeps its own mark. The start and the stop of the
/// impersonation are marked too; a sign-in of the user is not. A superuser reads the fields as stored.
#[tokio::test]
async fn impersonation_rows_stay_blank_after_the_trim() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let manager = auth.make_user("admin").await;
    let member = auth.make_user("member").await;
    auth.sign_in(&member).await;
    let client = auth.http().with_header("User-Agent", "impersonating-browser/1.0");
    let signed_root = auth.sign_in(&root).await;
    let started = client.clone().with_bearer(&signed_root.access_token).post("/api/auth/impersonate", &json!({"user": member.id})).await;
    assert_eq!(started.status, 200, "R33: {started:?}");
    let token = started.json()["accessToken"].as_str().expect("an access token").to_string();
    let out = client.with_bearer(&token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "R4 in the impersonation session: {out:?}");
    let rows: Vec<_> = auth.events().into_iter().filter(|event| event.user.as_deref() == Some(member.id.as_str())).collect();
    let id_of = |kind: &str| rows.iter().find(|row| row.event == kind).unwrap_or_else(|| panic!("no {kind}: {rows:?}")).clone();
    let (sign_in, start, sign_out, stop) = (id_of("sign_in"), id_of("impersonation.start"), id_of("sign_out"), id_of("impersonation.stop"));
    assert_eq!(sign_out.actor.as_deref(), Some(member.id.as_str()), "the actor of a row in the session is the target");
    let session = sign_out.session.clone().expect("the impersonation session");
    assert_eq!(start.session.as_deref(), Some(session.as_str()));
    assert_eq!(stop.session.as_deref(), Some(session.as_str()));

    auth.clock().advance(Duration::from_secs(31 * 24 * 60 * 60));
    auth.auth().trim().expect("the trim");
    let kept = session.clone();
    let left: i64 = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _sessions WHERE id = ?1", [kept], |row| row.get(0)))
        .expect("a count");
    assert_eq!(left, 0, "the trim deleted the ended impersonation session");

    let as_manager = reader_of(&auth, &manager).await.expect("a manager");
    let query = EventQuery { user: Some(member.id.clone()), ..EventQuery::default() };
    let of = |reader: &EventReader| -> BTreeMap<i64, EventView> {
        read_all(&auth, reader, &query).into_iter().map(|event| (event.id, event)).collect()
    };
    let (managed, full) = (of(&as_manager), of(&EventReader::Superuser));
    for (name, row) in [("impersonation.start", &start), ("sign_out", &sign_out), ("impersonation.stop", &stop)] {
        let seen = managed.get(&row.id).unwrap_or_else(|| panic!("{name}: the manager reads the row"));
        assert_eq!(
            (seen.ip.as_str(), seen.user_agent.as_str(), seen.session.as_deref(), seen.api_token.as_deref()),
            ("", "", None, None),
            "{name}: blank for the manager after the trim"
        );
        let stored = full.get(&row.id).unwrap_or_else(|| panic!("{name}: the superuser reads the row"));
        assert_eq!(stored.session.as_deref(), Some(session.as_str()), "{name}: the superuser reads the session");
    }
    let stored = &full[&sign_out.id];
    assert_eq!((stored.ip.as_str(), stored.user_agent.as_str()), ("127.0.0.0/24", "impersonating-browser/1.0"), "the superuser");
    let own = &managed[&sign_in.id];
    assert_eq!(own.ip, "127.0.0.0/24", "the user's own sign-in keeps its address");
    // The marks are written with the rows, so the trim does not change them.
    assert_eq!(impersonation_marks(&auth, &[sign_in.id, start.id, sign_out.id, stop.id]), [0, 1, 1, 1], "the marks of the rows");
}

/// The kinds that only a superuser reads (design, "Superuser-only").
const SUPERUSER_ONLY: &[&str] = &[
    "user.superuser_changed",
    "mfa.required_changed",
    "provider.changed",
    "provider.removed",
    "key.rotated",
    "key.master_rotated",
    "secrets.reset",
    "secret.set",
    "secret.removed",
    "setup.completed",
    "setup.locked",
    "mail.failed",
    "mail.dropped",
    // The package-sessions plan, D10: superuser-only until the owner rules (fail closed).
    "user.demo_set",
    "user.demo_cleared",
];

/// The table `MANAGER_EVENTS` of the design, written again here.
const DESIGN_TABLE: &[(&str, &[&str])] = &[
    ("sign_in", &["method", "mfa"]),
    ("sign_in.failed", &["method", "purpose", "protocol", "reason"]),
    ("sign_in.failed_suppressed", &["method", "purpose", "protocol", "reason", "count"]),
    ("sign_out", &[]),
    ("sign_out.all", &["apiTokens"]),
    ("session.reuse", &["session", "cause"]),
    ("session.reissue", &["session", "generation", "reissues", "cause"]),
    ("session.late_refresh", &["session", "generation"]),
    ("session.expired", &["reason"]),
    ("password.changed", &[]),
    ("password.reset", &[]),
    ("password.set", &[]),
    ("password.reset_link", &["by", "sendMail", "sendTo"]),
    ("email.change_requested", &["old", "new"]),
    ("email.changed", &["old", "new"]),
    ("email.verified", &["address"]),
    ("mfa.enabled", &[]),
    ("mfa.disabled", &[]),
    ("mfa.reset", &[]),
    ("mfa.recovery_regenerated", &[]),
    ("mfa.recovery_used", &["codesLeft"]),
    ("invite.created", &["role", "sendMail", "again"]),
    ("invite.revoked", &[]),
    ("invite.accepted", &["emailVerified", "provider"]),
    ("user.role_changed", &["old", "new"]),
    ("user.renamed", &["old", "new"]),
    ("user.disabled", &["reason"]),
    ("user.enabled", &[]),
    ("user.deleted", &["email"]),
    ("api_token.created", &["tokenId", "name", "scopes", "expiresAt"]),
    ("api_token.revoked", &["tokenId", "name", "scopes"]),
    ("app_password.created", &["appPasswordId", "name", "scopes"]),
    ("app_password.revoked", &["appPasswordId"]),
    ("basic_signin", &["method", "protocol", "appPassword"]),
    ("identity.linked", &["provider"]),
    ("identity.unlinked", &["provider"]),
    ("impersonation.start", &["actor", "target"]),
    ("impersonation.stop", &["actor", "target", "reason"]),
    ("token.cli", &["session"]),
    ("session.package_start", &["package", "reason", "proof"]),
    ("user.created", &["package", "email"]),
];

/// No kind of a superuser-only prefix is listed, nor `user.superuser_changed`; each listed kind is in `EVENTS`, once;
/// the listed kinds are each kind of `EVENTS` but the superuser-only ones; the keys are those of the design.
#[test]
fn superuser_only_prefixes_are_not_listed() {
    let names: Vec<&str> = MANAGER_EVENTS.iter().map(|(name, _)| *name).collect();
    for name in &names {
        for prefix in ["key.", "secret.", "secrets.", "provider.", "setup.", "mail.", "operator."] {
            assert!(!name.starts_with(prefix), "{name} is listed");
        }
        assert!(EVENTS.contains(name), "{name} is not an event");
    }
    assert!(!names.contains(&"user.superuser_changed"));
    let unique: BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len(), "a kind is listed two times");
    // The operator kinds have their own list (`OPERATOR_EVENTS`): a reader sees them by its groups, not as a manager.
    let operator: BTreeSet<&str> = OPERATOR_EVENTS.iter().map(|(name, _)| *name).collect();
    let expected: BTreeSet<&str> =
        EVENTS.iter().copied().filter(|name| !SUPERUSER_ONLY.contains(name) && !operator.contains(name)).collect();
    assert_eq!(unique, expected, "the listed kinds");
    let table: BTreeMap<&str, BTreeSet<&str>> = MANAGER_EVENTS.iter().map(|(name, keys)| (*name, keys.iter().copied().collect())).collect();
    let design: BTreeMap<&str, BTreeSet<&str>> = DESIGN_TABLE.iter().map(|(name, keys)| (*name, keys.iter().copied().collect())).collect();
    assert_eq!(table, design, "the keys of each kind");
}

/// A row of [`filters_and_paging`]: the id, `at`, the user and the kind.
type TestRow<'a> = (i64, i64, String, &'a str);

/// The rule of a filter of [`filters_and_paging`]: true for a row that passes.
type Keep<'a> = Box<dyn Fn(&TestRow<'_>) -> bool + 'a>;

/// The filters `user`, `event`, `since`, `until`, `before` and `limit` for both readers. A page of a manager is full
/// when hidden rows are between the visible rows; `next` pages to the end.
#[tokio::test]
async fn filters_and_paging() {
    let auth = TestAuth::start(tinycld()).await;
    let manager = auth.make_user("admin").await;
    let member = auth.make_user("member").await;
    let root = auth.make_superuser().await;
    let mut rows = Vec::new();
    for n in 1..=5 {
        rows.push(Row::new("sign_in", Some(&member.id), n * 1_000));
        rows.push(Row::new("sign_in", Some(&root.id), n * 1_000 + 1));
        rows.push(Row::new("key.rotated", Some(&member.id), n * 1_000 + 2));
    }
    let ids = write_rows(&auth, rows).await;
    // The rows of the test: (id, at, user, kind), the newest first.
    let mut all: Vec<TestRow<'_>> = Vec::new();
    for (n, id) in ids.iter().enumerate() {
        let step = i64::try_from(n / 3).expect("small") + 1;
        let (user, kind, offset) = match n % 3 {
            0 => (member.id.clone(), "sign_in", 0),
            1 => (root.id.clone(), "sign_in", 1),
            _ => (member.id.clone(), "key.rotated", 2),
        };
        all.push((*id, step * 1_000 + offset, user, kind));
    }
    all.reverse();
    let as_manager = reader_of(&auth, &manager).await.expect("a manager");
    let readers = [("manager", as_manager.clone()), ("superuser", EventReader::Superuser)];
    let visible = |reader: &str, row: &TestRow<'_>| reader == "superuser" || (row.2 == member.id && row.3 == "sign_in");
    // Each filter keeps the rows of the test only: `until` 10 000 leaves out the sign-ins of the readers.
    let cases: Vec<(&str, EventQuery, Keep<'_>)> = vec![
        ("until", EventQuery { until: Some(10_000), ..EventQuery::default() }, Box::new(|_| true)),
        ("user", EventQuery { user: Some(member.id.clone()), ..EventQuery::default() }, Box::new(|row| row.2 == member.id)),
        ("event", EventQuery { event: Some("key.rotated".to_string()), ..EventQuery::default() }, Box::new(|row| row.3 == "key.rotated")),
        (
            "since and until",
            EventQuery { since: Some(2_000), until: Some(4_000), ..EventQuery::default() },
            Box::new(|row| (2_000..4_000).contains(&row.1)),
        ),
        ("before", EventQuery { before: Some(ids[6]), until: Some(10_000), ..EventQuery::default() }, Box::new(|row| row.0 < ids[6])),
        ("a user outside the view", EventQuery { user: Some(root.id.clone()), ..EventQuery::default() }, Box::new(|row| row.2 == root.id)),
    ];
    for (name, query, keep) in &cases {
        for (reader_name, reader) in &readers {
            let got: Vec<i64> = read_all(&auth, reader, query).into_iter().map(|event| event.id).collect();
            let expected: Vec<i64> = all.iter().filter(|row| keep(row) && visible(reader_name, row)).map(|row| row.0).collect();
            assert_eq!(got, expected, "filter {name}, reader {reader_name}");
        }
    }
    // Pages of 2: each page is full, also with hidden rows between the visible rows; `next` ends at the last page.
    for (reader_name, reader) in &readers {
        let expected: Vec<i64> = all.iter().filter(|row| visible(reader_name, row)).map(|row| row.0).collect();
        let mut before = None;
        let mut got = Vec::new();
        loop {
            let query = EventQuery { until: Some(10_000), before, limit: 2, ..EventQuery::default() };
            let page = auth.auth().read_events(reader, query).expect("a page");
            let ids: Vec<i64> = page.events.iter().map(|event| event.id).collect();
            let left = expected.len() - got.len();
            assert_eq!(ids.len(), left.min(2), "reader {reader_name}: a full page");
            got.extend(ids);
            assert_eq!(page.next.is_some(), got.len() < expected.len(), "reader {reader_name}: next");
            match page.next {
                Some(next) => {
                    assert_eq!(Some(&next), got.last(), "reader {reader_name}: next is the last id of the page");
                    before = Some(next);
                }
                None => break,
            }
        }
        assert_eq!(got, expected, "reader {reader_name}: the pages");
    }
    for (reader_name, reader) in &readers {
        for (since, until) in [(3_000, 3_000), (4_000, 3_000)] {
            let query = EventQuery { since: Some(since), until: Some(until), ..EventQuery::default() };
            let refused = auth.auth().read_events(reader, query).expect_err("since >= until");
            assert_eq!(code(&refused), "invalid_request", "reader {reader_name}, since {since}, until {until}");
        }
    }
}

/// The filter `user` with the id of an owner, read by an admin manager: the page holds the owner's rows of the listed
/// kinds (owner decision 2026-12-23), and no row of a kind for a superuser only. The owner's own request fields stay.
#[tokio::test]
async fn a_manager_reads_the_rows_of_a_higher_role() {
    let auth = TestAuth::start(tinycld()).await;
    let manager = auth.make_user("admin").await;
    let owner = auth.make_user("owner").await;
    let rows = each_kind_about(&auth, Some(&owner.id)).await;
    let as_manager = reader_of(&auth, &manager).await.expect("a manager");
    let query = EventQuery { user: Some(owner.id.clone()), ..EventQuery::default() };
    let page = read_all(&auth, &as_manager, &query);
    let got: BTreeSet<i64> = page.iter().map(|event| event.id).collect();
    let expected: BTreeSet<i64> = rows.iter().filter(|(kind, _)| listed(kind).is_some()).map(|(_, id)| *id).collect();
    assert!(!expected.is_empty(), "the positive control: listed kinds are written");
    assert_eq!(got, expected, "the owner's rows of the listed kinds");
    for event in &page {
        assert_eq!(event.user.as_deref(), Some(owner.id.as_str()), "only rows about the owner");
        assert_eq!((event.ip.as_str(), event.user_agent.as_str()), (source().ip.as_str(), source().user_agent.as_str()), "{}", event.event);
    }
}

/// Events about a member are in the manager view; after the member is promoted to superuser (the CLI op), the same rows
/// are out of it. A superuser still reads them.
#[tokio::test]
async fn rows_of_a_promoted_user_become_hidden() {
    let auth = TestAuth::start(tinycld()).await;
    let manager = auth.make_user("admin").await;
    let member = auth.make_user("member").await;
    let signed = auth.sign_in(&member).await;
    let renamed = auth
        .http()
        .with_bearer(&signed.access_token)
        .send("PATCH", "/api/auth/me", Some("application/json"), serde_json::to_vec(&json!({"name": "Promoted Soon"})).expect("json"))
        .await;
    assert_eq!(renamed.status, 200, "{renamed:?}");
    let as_manager = reader_of(&auth, &manager).await.expect("a manager");
    let query = EventQuery { user: Some(member.id.clone()), ..EventQuery::default() };
    let before: Vec<i64> = read_all(&auth, &as_manager, &query).into_iter().map(|event| event.id).collect();
    let names: Vec<String> = read_all(&auth, &as_manager, &query).into_iter().map(|event| event.event).collect();
    assert_eq!(names, ["user.renamed", "sign_in"], "the manager reads the rows of the member");
    let id = member.id.clone();
    cli(&auth, move |service| ferrobase_auth::ops::user_set_superuser(service, &CLI, &id, true)).await;
    let after: Vec<i64> = read_all(&auth, &as_manager, &query).into_iter().map(|event| event.id).collect();
    assert!(after.is_empty(), "the rows of a superuser are out: {after:?}");
    let root: BTreeSet<i64> = read_all(&auth, &EventReader::Superuser, &query).into_iter().map(|event| event.id).collect();
    assert!(before.iter().all(|id| root.contains(id)), "the superuser reads them");
}

/// The page statement checks the reader's own users row again: a manager reader that was made before its user lost the
/// manager role, was disabled, was deleted or became a superuser reads an empty page (not `forbidden`: the reader was
/// good when it was made, and the page shows nothing). The twin: before the change the same reader reads the rows.
#[tokio::test]
async fn a_reader_whose_user_changed_reads_an_empty_page() {
    let auth = TestAuth::start(tinycld()).await;
    auth.make_superuser().await;
    let member = auth.make_user("member").await;
    auth.sign_in(&member).await;
    let query = EventQuery { user: Some(member.id.clone()), ..EventQuery::default() };
    type Change = fn(&ferrobase_auth::Auth, &str) -> ferrobase_auth::AuthResult<()>;
    let changes: [(&str, Change); 4] = [
        ("a role that is not a manager role", |service, id| ferrobase_auth::ops::user_set_role(service, &CLI, id, "member").map(|_| ())),
        ("disabled", |service, id| ferrobase_auth::ops::user_set_disabled(service, &CLI, id, true).map(|_| ())),
        ("deleted", |service, id| ferrobase_auth::ops::user_delete(service, &CLI, id)),
        ("a superuser", |service, id| ferrobase_auth::ops::user_set_superuser(service, &CLI, id, true).map(|_| ())),
    ];
    for (name, change) in changes {
        let manager = auth.make_user("admin").await;
        let reader = reader_of(&auth, &manager).await.expect("a manager");
        assert!(!read_all(&auth, &reader, &query).is_empty(), "{name}: the manager reads the member's rows before the change");
        let id = manager.id.clone();
        cli(&auth, move |service| change(service, &id)).await;
        let page = auth.auth().read_events(&reader, query.clone()).expect("a page");
        assert!(page.events.is_empty() && page.next.is_none(), "{name}: the old reader reads nothing: {page:?}");
    }
}

/// The reader of an actor: a superuser (also with an API token), a manager; each other actor is `forbidden`. A reader
/// that is not a manager of the settings is `forbidden` at the read.
#[tokio::test]
async fn the_reader_of_an_actor() {
    let auth = TestAuth::start(tinycld()).await;
    let settings = auth.auth().settings().clone();
    let user = |superuser: bool, role: &str, api_token: bool| Actor::User {
        id: UserId::from("someone".to_string()),
        session: "a-session".to_string(),
        superuser,
        role: role.to_string(),
        api_token,
    };
    assert_eq!(EventReader::of(&settings, &user(true, "member", false)).ok(), Some(EventReader::Superuser));
    assert_eq!(EventReader::of(&settings, &user(true, "member", true)).ok(), Some(EventReader::Superuser), "an API token");
    for role in ["owner", "admin"] {
        let reader = EventReader::of(&settings, &user(false, role, false)).expect(role);
        let EventReader::Manager(manager) = &reader else { panic!("{role}: a manager reader: {reader:?}") };
        assert_eq!((manager.id(), manager.role()), ("someone", role), "{role}");
    }
    let refused = [
        ("a member", user(false, "member", false)),
        ("a guest", user(false, "guest", false)),
        ("an unknown role", user(false, "contractor", false)),
        ("an API token of an admin", user(false, "admin", true)),
        ("the CLI", CLI),
        ("the system", Actor::System),
        ("a package", Actor::Package { name: "mail".to_string() }),
    ];
    for (name, actor) in refused {
        let error = EventReader::of(&settings, &actor).expect_err(name);
        assert_eq!(code(&error), "forbidden", "{name}");
    }
    let not_a_manager = EventReader::manager_for_tests("someone", "member");
    let error = auth.auth().read_events(&not_a_manager, EventQuery::default()).expect_err("not a manager");
    assert_eq!(code(&error), "forbidden");
}

/// The reader of a user id (the server call): a superuser, a manager; a member, a disabled or deleted manager or
/// superuser, a user with a role that is not a manager role, and an id with no row are `forbidden`.
#[tokio::test]
async fn the_reader_of_a_user_id() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let owner = auth.make_user("owner").await;
    let admin = auth.make_user("admin").await;
    let member = auth.make_user("member").await;
    let unknown = auth.make_user_with(NewTestUser { role: "contractor".to_string(), ..NewTestUser::default() }).await;
    let disabled = auth.make_user_with(NewTestUser { role: "admin".to_string(), disabled: true, ..NewTestUser::default() }).await;
    let disabled_root =
        auth.make_user_with(NewTestUser { role: "member".to_string(), superuser: true, disabled: true, ..NewTestUser::default() }).await;
    let deleted = auth.make_user("admin").await;
    let id = deleted.id.clone();
    cli(&auth, move |service| ferrobase_auth::ops::user_delete(service, &CLI, &id)).await;
    auth.user_changes_settled().await;

    let reader = |id: &str| auth.auth().event_reader_of_user(id);
    assert_eq!(reader(&root.id).ok(), Some(EventReader::Superuser));
    for (user, role) in [(&owner, "owner"), (&admin, "admin")] {
        let found = reader(&user.id).expect(role);
        let EventReader::Manager(manager) = &found else { panic!("{role}: a manager reader: {found:?}") };
        assert_eq!((manager.id(), manager.role()), (user.id.as_str(), role), "{role}");
    }
    let missing = test_id("nobody");
    for (name, id) in [
        ("a member", member.id.as_str()),
        ("an unknown role", unknown.id.as_str()),
        ("a disabled admin", disabled.id.as_str()),
        ("a disabled superuser", disabled_root.id.as_str()),
        ("a deleted admin", deleted.id.as_str()),
        ("no row", missing.as_str()),
    ] {
        let error = reader(id).expect_err(name);
        assert_eq!(code(&error), "forbidden", "{name}");
    }
}

/// The checks of a filter (R48 and the server call share them): each bad value is `invalid_request` with a message that
/// names it; the edges pass; an absent limit is the page size.
#[test]
fn the_checks_of_a_filter() {
    let ok = |filter: EventFilter| filter.query().expect("a good filter");
    assert_eq!(ok(EventFilter::default()), EventQuery::default());
    let full = EventFilter {
        user: Some("u".repeat(USER_BYTES)),
        event: Some("sign_in".to_string()),
        since: Some(1),
        until: Some(i64::MAX),
        before: Some(i64::MAX),
        limit: Some(i64::from(EVENTS_PAGE)),
    };
    assert_eq!(
        ok(full),
        EventQuery {
            user: Some("u".repeat(USER_BYTES)),
            event: Some("sign_in".to_string()),
            since: Some(1),
            until: Some(i64::MAX),
            before: Some(i64::MAX),
            limit: EVENTS_PAGE,
        }
    );
    assert_eq!(ok(EventFilter { limit: Some(1), ..EventFilter::default() }).limit, 1);
    let refused = [
        (EventFilter { user: Some(String::new()), ..EventFilter::default() }, "user must be a user id of 1 to 64 bytes"),
        (EventFilter { user: Some("u".repeat(USER_BYTES + 1)), ..EventFilter::default() }, "user must be a user id"),
        (EventFilter { event: Some("not.an.event".to_string()), ..EventFilter::default() }, "event must be the name of an event"),
        (EventFilter { since: Some(0), ..EventFilter::default() }, "since must be a whole number from 1 to"),
        (EventFilter { until: Some(-1), ..EventFilter::default() }, "until must be a whole number from 1 to"),
        (EventFilter { before: Some(0), ..EventFilter::default() }, "before must be a whole number from 1 to"),
        (EventFilter { limit: Some(0), ..EventFilter::default() }, "limit must be a whole number from 1 to 100"),
        (EventFilter { limit: Some(i64::from(EVENTS_PAGE) + 1), ..EventFilter::default() }, "limit must be a whole number from 1 to 100"),
        (EventFilter { since: Some(5), until: Some(5), ..EventFilter::default() }, "since must be before until"),
        (EventFilter { since: Some(6), until: Some(5), ..EventFilter::default() }, "since must be before until"),
    ];
    for (filter, message) in refused {
        let error = filter.clone().query().expect_err(message);
        assert_eq!(code(&error), "invalid_request", "{filter:?}");
        assert!(error.message.contains(message), "{filter:?}: {}", error.message);
    }
}

/// The field names of the answers whose text values are secrets.
const SECRET_FIELDS: &[&str] = &["accessToken", "refreshToken", "token", "link", "password", "secret", "otpauthUrl", "otpId"];

/// The secrets that a test sees.
#[derive(Default)]
struct Secrets {
    /// Texts that must not be a part of the page.
    texts: BTreeSet<String>,
    /// Codes of 6 digits: they must not be a JSON value of the page.
    codes: BTreeSet<String>,
}

impl Secrets {
    fn text(&mut self, text: &str) {
        assert!(!text.is_empty(), "an empty secret");
        self.texts.insert(text.to_string());
    }

    /// The secret fields of `value`, the recovery codes, and each `fb_` token in its text.
    fn of(&mut self, value: &Value) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    if let (true, Some(text)) = (SECRET_FIELDS.contains(&key.as_str()), inner.as_str()) {
                        self.text(text);
                    }
                    if key == "recoveryCodes" {
                        for code in inner.as_array().into_iter().flatten().filter_map(Value::as_str) {
                            self.text(code);
                        }
                    }
                    self.of(inner);
                }
            }
            Value::Array(items) => items.iter().for_each(|item| self.of(item)),
            Value::String(text) => self.tokens_in(text),
            _ => {}
        }
    }

    fn tokens_in(&mut self, text: &str) {
        let mut rest = text;
        while let Some(start) = rest.find("fb_") {
            let token: String = rest[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
            rest = &rest[start + token.len().max(3)..];
            self.text(&token);
        }
    }

    fn reply(&mut self, reply: &Reply) -> Value {
        let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
        self.of(&body);
        body
    }
}

/// The token with `prefix` in the last mail to `to`.
async fn mailed_token(auth: &TestAuth, to: &str, prefix: &str) -> String {
    let mail = auth.mails().await.into_iter().rev().find(|mail| mail.to == to).unwrap_or_else(|| panic!("no mail to {to}"));
    let start = mail.text.find(prefix).unwrap_or_else(|| panic!("no {prefix} token in {:?}", mail.text));
    mail.text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect()
}

fn ok(reply: &Reply, what: &str) {
    assert!((200..300).contains(&reply.status), "{what}: {reply:?}");
}

fn code_at(auth: &TestAuth, secret: &[u8]) -> String {
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step after 1970");
    format!("{:06}", totp::code_at(secret, step))
}

/// The payload audit: the real flows that write each listed kind, where the test support makes that cheap. No secret
/// text that the test saw (passwords, tokens, links, codes, TOTP secrets, recovery codes, refresh tokens, app passwords)
/// is a part of the JSON of the manager's page.
///
/// Kinds that no flow here writes, with the reason (the matrix covers their projection):
/// - `sign_in.failed_suppressed`: it needs more than 10 failures in one window past the throttle of the account.
/// - `identity.linked`, `identity.unlinked`: they need a round trip with an OIDC test provider.
#[tokio::test]
async fn manager_payloads_hold_no_secret() {
    let patch = tinycld()
        .set("auth.otp.enabled", "true")
        .set("auth.urls.reset", "https://app.example.test/reset#token={token}")
        .set("auth.urls.verify", "https://app.example.test/verify#token={token}")
        .set("auth.urls.emailChange", "https://app.example.test/email#token={token}")
        .set("auth.urls.invite", "https://app.example.test/invite#token={token}");
    let auth = TestAuth::start(patch).await;
    let mut secrets = Secrets::default();
    let root = auth.make_superuser().await;
    let manager = auth.make_user("admin").await;
    let mut x = auth.make_user("member").await;
    for user in [&root, &manager, &x] {
        secrets.text(&user.password);
    }
    let signed_m = auth.sign_in(&manager).await;
    secrets.of(&signed_m.body);
    let as_m = auth.http().with_bearer(&signed_m.access_token);

    // sign_in (password), sign_in.failed, session.reuse.
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    let wrong = "MARK-wrong-password-4f3e2d1c";
    secrets.text(wrong);
    let failed = auth.http().post("/api/auth/sign-in", &json!({"name": x.email, "password": wrong})).await;
    assert_eq!(failed.status, 401, "{failed:?}");
    let rotated = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    ok(&rotated, "the refresh");
    let held = secrets.reply(&rotated)["refreshToken"].clone();
    // session.reissue (the anchor after its window), session.late_refresh (the anchor after the use of B).
    auth.clock().advance(Duration::from_secs(61));
    let again = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    ok(&again, "the reissue");
    secrets.reply(&again);
    let confirmed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": held})).await;
    ok(&confirmed, "the use of B");
    secrets.reply(&confirmed);
    let late = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(late.status, 409, "{late:?}");
    auth.clock().advance(Duration::from_secs(61));
    let reused = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(reused.status, 401, "{reused:?}");

    // session.package_start: the route of a package starts a session of x (the package-sessions design).
    let package = auth.package_session(&x, "demo", "a visit", ferrobase_auth::package_sessions::Proof::Email).await;
    secrets.of(&serde_json::to_value(&package).expect("the answer as JSON"));
    // user.created: `ctx.auth.users.ensure` of a package makes a guest for a proved email.
    let service = auth.auth().clone();
    let ensured = ferrobase_spawn::spawn_blocking(move || {
        let package = ferrobase_data::PackageName::parse("demo").expect("a package name");
        let proof = Some(ferrobase_auth::package_sessions::ProvedEmail { package: &package, email: "made@example.test" });
        let ip = std::net::IpAddr::from([127, 0, 0, 1]);
        service.package_ensure(ferrobase_auth::package_sessions::EnsureArgs {
            package: &package,
            proof,
            email: "made@example.test",
            role: "guest",
            name: None,
            ip,
            user_agent: "a browser",
        })
    })
    .await
    .expect("the call ends");
    assert!(ensured.is_ok_and(|ensured| ensured.created), "a user made by a package");

    // mfa.enabled: an enrolment in a session.
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    let bearer = auth.http().with_bearer(&signed.access_token);
    let started = bearer.post("/api/auth/mfa/enrol/start", &json!({})).await;
    ok(&started, "R25");
    let body = secrets.reply(&started);
    let secret = data_encoding::BASE32_NOPAD.decode(body["secret"].as_str().expect("a secret").as_bytes()).expect("base32");
    let totp_code = code_at(&auth, &secret);
    secrets.codes.insert(totp_code.clone());
    let done = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": totp_code})).await;
    ok(&done, "R26");
    let codes: Vec<String> =
        secrets.reply(&done)["recoveryCodes"].as_array().expect("codes").iter().filter_map(Value::as_str).map(str::to_string).collect();

    // sign_in with TOTP, mfa.recovery_used, mfa.recovery_regenerated.
    let pending = secrets.reply(&auth.http().post("/api/auth/sign-in", &json!({"name": x.email, "password": x.password})).await);
    auth.clock().advance(Duration::from_secs(30));
    let totp_code = code_at(&auth, &secret);
    secrets.codes.insert(totp_code.clone());
    let verified = auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending["pending"]["token"], "code": totp_code})).await;
    ok(&verified, "R24 with a code");
    let with_mfa = secrets.reply(&verified)["accessToken"].as_str().expect("a token").to_string();
    let pending = secrets.reply(&auth.http().post("/api/auth/sign-in", &json!({"name": x.email, "password": x.password})).await);
    let recovered =
        auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending["pending"]["token"], "recoveryCode": codes[0]})).await;
    ok(&recovered, "R24 with a recovery code");
    secrets.reply(&recovered);
    let again = auth.http().with_bearer(&with_mfa).post("/api/auth/mfa/recovery-codes", &json!({})).await;
    ok(&again, "R28");
    secrets.reply(&again);

    // mfa.reset by the manager (R46); then mfa.disabled after a new enrolment.
    let reset = as_m.post(&format!("/api/auth/admin/users/{}/mfa-reset", x.id), &json!({})).await;
    ok(&reset, "R46");
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    let bearer = auth.http().with_bearer(&signed.access_token);
    let started = bearer.post("/api/auth/mfa/enrol/start", &json!({})).await;
    let body = secrets.reply(&started);
    let secret = data_encoding::BASE32_NOPAD.decode(body["secret"].as_str().expect("a secret").as_bytes()).expect("base32");
    let totp_code = code_at(&auth, &secret);
    secrets.codes.insert(totp_code.clone());
    let done = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": totp_code})).await;
    ok(&done, "R26 again");
    secrets.reply(&done);
    let off = bearer.post("/api/auth/mfa/disable", &json!({})).await;
    ok(&off, "R27");

    // sign_in with an OTP.
    let requested = auth.http().post("/api/auth/otp/request", &json!({"email": x.email})).await;
    ok(&requested, "R22");
    let otp_id = secrets.reply(&requested)["otpId"].as_str().expect("an otpId").to_string();
    let mail = auth.mails().await.into_iter().rev().find(|mail| mail.to == x.email).expect("the OTP mail");
    let otp_code: String = mail.text.split(|c: char| !c.is_ascii_digit()).find(|run| run.len() == 6).expect("a code").to_string();
    secrets.codes.insert(otp_code.clone());
    let otp = auth.http().post("/api/auth/otp/verify", &json!({"otpId": otp_id, "code": otp_code})).await;
    ok(&otp, "R23");
    secrets.reply(&otp);

    // password.reset (R13, R14), password.reset_link (R45), password.changed (R12), password.set (the CLI).
    ok(&auth.http().post("/api/auth/password/reset/request", &json!({"email": x.email})).await, "R13");
    for mail in auth.mails().await {
        secrets.tokens_in(&mail.text);
        if let Some(link) = &mail.link {
            secrets.text(link);
        }
    }
    let token_text = mailed_token(&auth, &x.email, "fb_reset_").await;
    x.password = "MARK-reset-password-of-x-0a1b2c".to_string();
    secrets.text(&x.password);
    let confirmed = auth.http().post("/api/auth/password/reset/confirm", &json!({"token": token_text, "password": x.password})).await;
    ok(&confirmed, "R14");
    let link = as_m.post(&format!("/api/auth/admin/users/{}/password-reset", x.id), &json!({"sendMail": true})).await;
    ok(&link, "R45");
    secrets.reply(&link);
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    let bearer = auth.http().with_bearer(&signed.access_token);
    x.password = "MARK-changed-password-of-x-3d4e5f".to_string();
    secrets.text(&x.password);
    ok(&bearer.post("/api/auth/password/change", &json!({"password": x.password})).await, "R12");
    x.password = "MARK-set-password-of-x-6a7b8c9d".to_string();
    secrets.text(&x.password);
    let (id, password) = (x.id.clone(), x.password.clone());
    let service = auth.auth().clone();
    ferrobase_auth::ops::user_set_password(&service, &CLI, &id, &password).await.expect("the CLI sets a password");

    // email.change_requested, email.changed (R17, R18), email.verified (R15, R16).
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    let bearer = auth.http().with_bearer(&signed.access_token);
    ok(&bearer.post("/api/auth/email/change/request", &json!({"email": "x.moved@example.test"})).await, "R17");
    let change_token = mailed_token(&auth, "x.moved@example.test", "fb_email_").await;
    secrets.text(&change_token);
    ok(&auth.http().post("/api/auth/email/change/confirm", &json!({"token": change_token})).await, "R18");
    x.email = "x.moved@example.test".to_string();
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    let bearer = auth.http().with_bearer(&signed.access_token);
    let verify = bearer.post("/api/auth/email/verify/request", &json!({})).await;
    ok(&verify, "R15");
    let verify_token = mailed_token(&auth, &x.email, "fb_verify_").await;
    secrets.text(&verify_token);
    ok(&auth.http().post("/api/auth/email/verify/confirm", &json!({"token": verify_token})).await, "R16");

    // invite.created, invite.accepted (R40, R20), invite.revoked (R42).
    let invitee = test_id("invitee one");
    let made = as_m.post("/api/auth/admin/users", &json!({"id": invitee, "email": "invitee.one@example.test", "role": "guest"})).await;
    ok(&made, "R40");
    let invite_token = secrets.reply(&made)["invite"]["token"].as_str().expect("an invite token").to_string();
    let invite_password = "MARK-invitee-password-1e2f3a4b";
    secrets.text(invite_password);
    let accepted =
        auth.http().post("/api/auth/invite/accept", &json!({"token": invite_token, "name": "Invitee", "password": invite_password})).await;
    ok(&accepted, "R20");
    secrets.reply(&accepted);
    let second = test_id("invitee two");
    let made = as_m.post("/api/auth/admin/users", &json!({"id": second, "email": "invitee.two@example.test", "role": "guest"})).await;
    ok(&made, "R40 again");
    secrets.reply(&made);
    let revoked = as_m.send("DELETE", &format!("/api/auth/admin/users/{second}/invite"), Some("application/json"), Vec::new()).await;
    ok(&revoked, "R42");

    // api_token.created, api_token.revoked (R30, R31).
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    let bearer = auth.http().with_bearer(&signed.access_token);
    let token = bearer.post("/api/auth/tokens", &json!({"name": "a script", "scopes": ["read"], "expiresInDays": 30})).await;
    ok(&token, "R30");
    let token_id = secrets.reply(&token)["id"].as_str().expect("an id").to_string();
    ok(&bearer.send("DELETE", &format!("/api/auth/tokens/{token_id}"), Some("application/json"), Vec::new()).await, "R31");

    // app_password.created (R54), basic_signin, app_password.revoked (the CLI).
    let made = bearer.post("/api/auth/app-passwords", &json!({"name": "a phone"})).await;
    ok(&made, "R54");
    let body = secrets.reply(&made);
    let (app_id, app_password) =
        (body["id"].as_str().expect("an id").to_string(), body["password"].as_str().expect("a password").to_string());
    let peer = IpAddr::from([198, 51, 100, 7]);
    auth.auth().verify_basic(&x.email, &app_password, BasicProtocol::Dav, peer).await.expect("a Basic sign-in");
    let (id, revoke) = (x.id.clone(), app_id.clone());
    cli(&auth, move |service| ferrobase_auth::ops::app_password_revoke(service, &CLI, &id, Some(&revoke))).await;

    // user.role_changed, user.disabled (with a reason), user.enabled, user.renamed.
    let patch = |value: Value| {
        let (as_m, path) = (as_m.clone(), format!("/api/auth/admin/users/{}", x.id));
        async move { as_m.send("PATCH", &path, Some("application/json"), serde_json::to_vec(&value).expect("json")).await }
    };
    ok(&patch(json!({"role": "guest"})).await, "R43 role");
    let disabled = auth.auth().disable_with_reason(&Actor::Package { name: "mail".to_string() }, &x.id, "a bounce of each mail").await;
    assert_eq!(disabled.ok(), Some(true));
    ok(&patch(json!({"disabled": false})).await, "R43 enable");
    ok(&patch(json!({"name": "X Renamed"})).await, "R43 name");

    // impersonation.start (R33), impersonation.stop and sign_out.all of another (R47), token.cli.
    let signed_root = auth.sign_in(&root).await;
    secrets.of(&signed_root.body);
    let impersonated = auth.http().with_bearer(&signed_root.access_token).post("/api/auth/impersonate", &json!({"user": x.id})).await;
    ok(&impersonated, "R33");
    secrets.reply(&impersonated);
    ok(&as_m.post(&format!("/api/auth/admin/users/{}/sign-out", x.id), &json!({})).await, "R47");
    let id = x.id.clone();
    let answer = cli(&auth, move |service| ferrobase_auth::ops::session_token(service, &CLI, &id, true)).await;
    secrets.text(&answer.access_token);
    if let Some(refresh) = &answer.refresh_token {
        secrets.text(refresh);
    }

    // sign_out, sign_out.all, session.expired.
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    ok(&auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out", &json!({})).await, "R4");
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    ok(&auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out-all", &json!({})).await, "R5");
    let signed = auth.sign_in(&x).await;
    secrets.of(&signed.body);
    auth.clock().advance(Duration::from_secs(30 * 24 * 60 * 60));
    auth.auth().trim().expect("the trim");

    // user.deleted (R44, with a new proof of the manager).
    let signed_m = auth.sign_in(&manager).await;
    secrets.of(&signed_m.body);
    let deleted = auth
        .http()
        .with_bearer(&signed_m.access_token)
        .send("DELETE", &format!("/api/auth/admin/users/{}", x.id), Some("application/json"), Vec::new())
        .await;
    ok(&deleted, "R44");
    for mail in auth.mails().await {
        secrets.tokens_in(&mail.text);
        if let Some(link) = &mail.link {
            secrets.text(link);
        }
    }

    let as_manager = reader_of(&auth, &manager).await.expect("a manager");
    let page = read_all(&auth, &as_manager, &EventQuery::default());
    let kinds: BTreeSet<&str> = page.iter().map(|event| event.event.as_str()).collect();
    let driven: BTreeSet<&str> = MANAGER_EVENTS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !["sign_in.failed_suppressed", "identity.linked", "identity.unlinked"].contains(name))
        .collect();
    let missing: Vec<&&str> = driven.difference(&kinds).collect();
    assert!(missing.is_empty(), "the flows wrote each listed kind but these: {missing:?}");
    for event in &page {
        let keys: BTreeSet<String> = listed(&event.event).unwrap_or(&[]).iter().map(|key| (*key).to_string()).collect();
        assert!(key_set(&event.detail).is_subset(&keys), "{}: only the listed keys: {}", event.event, event.detail);
    }
    let text = serde_json::to_string(&page).expect("json");
    assert!(secrets.texts.len() > 30, "the test saw its secrets: {}", secrets.texts.len());
    for secret in &secrets.texts {
        assert!(!text.contains(secret.as_str()), "a secret in the manager's page: {secret}");
    }
    for code in &secrets.codes {
        for form in [format!("\"{code}\""), format!(":{code},"), format!(":{code}}}")] {
            assert!(!text.contains(&form), "a code in the manager's page: {code}");
        }
    }
    // The positive control of the search: a text that is not a secret is found.
    assert!(text.contains("x.moved@example.test"), "the page holds the new email");
}

/// The settings of the tests of the operator view (owner answer S8): a member holds `backups`, an admin is the only
/// manager role and holds `settings:*`, an owner holds no group and is not a manager.
fn operator_roles() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member")
        .set("auth.managerRoles", "admin")
        .set("auth.firstRole", "owner")
        .set("operator.permissions", r#"{"member": ["backups"], "admin": ["settings:*"]}"#)
}

/// The actor of a session of `user`, as the operator routes read it.
fn user_actor(user: &TestUser, superuser: bool, role: &str, api_token: bool) -> Actor {
    Actor::User {
        id: UserId::from(user.id.clone()),
        session: format!("session-of-{}", user.id),
        superuser,
        role: role.to_string(),
        api_token,
    }
}

/// Operator rows `(kind, actor, group)`, written with the writer of the operator events in one system write. Returns
/// the row ids, in order.
async fn write_operator(auth: &TestAuth, rows: Vec<(&'static str, Actor, &'static str)>) -> Vec<i64> {
    let db = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || {
        db.system_write(Vec::new(), move |tx| {
            let source = source();
            let mut ids = Vec::new();
            for (kind, actor, group) in &rows {
                let event = OperatorEvent { at: 1_000, actor, source: &source, group, function: None, outcome: "ok", extra: Value::Null };
                record_operator_in(tx, kind, event)?;
                ids.push(tx.last_insert_rowid());
            }
            Ok(ids)
        })
    })
    .await
    .expect("the write ends")
    .expect("the write")
    .1
}

fn ids_in(auth: &TestAuth, reader: &EventReader, query: &EventQuery) -> BTreeSet<i64> {
    read_all(auth, reader, query).iter().map(|event| event.id).collect()
}

/// A role reads the operator events of the groups that it holds, also the rows of a superuser and of the CLI, and no
/// other row: no filter or page shows more. R48 and the server call give the same rows. A manager with a group reads
/// its manager view and the operator rows of its groups. A superuser reads each row.
#[tokio::test]
async fn a_role_reads_the_operator_events_of_its_groups() {
    let auth = TestAuth::start(operator_roles()).await;
    let root = auth.make_superuser().await;
    let member = auth.make_user("member").await;
    let admin = auth.make_user("admin").await;
    let other = auth.make_user("member").await;
    let by_root = user_actor(&root, true, "owner", false);
    let ids = write_operator(
        &auth,
        vec![
            ("operator.grant.created", by_root.clone(), "backups"),
            ("operator.grant.created", by_root.clone(), "restore"),
            ("operator.grant.created", by_root.clone(), "settings:mail"),
            ("operator.grant.used", CLI, "backups"),
            ("operator.grant.created", by_root.clone(), "secrets:mail"),
        ],
    )
    .await;
    let [backups, restore, settings_mail, cli_backups, secrets_mail] = ids[..] else { panic!("five rows: {ids:?}") };
    let sign_in = write_rows(&auth, vec![Row::new("sign_in", Some(&other.id), 1_000)]).await[0];
    let all = EventQuery::default();

    let as_member = reader_of(&auth, &member).await;
    assert!(as_member.is_ok(), "a role with a group reads: {as_member:?}");
    let as_member = as_member.expect("checked above");
    let by_user = auth.auth().event_reader_of_user(&member.id);
    assert!(by_user.is_ok(), "the server call: a role with a group reads: {by_user:?}");
    let by_user = by_user.expect("checked above");
    let expected = BTreeSet::from([backups, cli_backups]);
    assert_eq!(ids_in(&auth, &as_member, &all), expected, "R48: the rows of backups");
    assert_eq!(ids_in(&auth, &by_user, &all), expected, "the server call: the rows of backups");
    assert_eq!(ids_in(&auth, &as_member, &EventQuery { limit: 1, ..all.clone() }), expected, "pages of one row");
    let by_kind = |kind: &str| EventQuery { event: Some(kind.to_string()), ..all.clone() };
    let by_subject = |user: &str| EventQuery { user: Some(user.to_string()), ..all.clone() };
    assert!(ids_in(&auth, &as_member, &by_kind("sign_in")).is_empty(), "no other kind through a filter");
    assert_eq!(ids_in(&auth, &as_member, &by_kind("operator.grant.created")), BTreeSet::from([backups]));
    assert_eq!(ids_in(&auth, &as_member, &by_subject(&root.id)), BTreeSet::from([backups]), "the rows of a superuser");
    assert!(ids_in(&auth, &as_member, &by_subject(&other.id)).is_empty(), "no row of another member");
    assert!(ids_in(&auth, &as_member, &by_subject(&member.id)).is_empty(), "not a manager: no row of the own sign-in");

    // The sign-in of the admin's reader writes a row: make the reader before the full read.
    let as_admin = reader_of(&auth, &admin).await.expect("a manager");
    let full = read_all(&auth, &EventReader::Superuser, &all);
    let full_ids: BTreeSet<i64> = full.iter().map(|event| event.id).collect();
    let written = BTreeSet::from([backups, restore, settings_mail, cli_backups, secrets_mail, sign_in]);
    assert!(written.is_subset(&full_ids), "a superuser reads each row");

    let manager_view: BTreeSet<i64> = full
        .iter()
        .filter(|event| listed(&event.event).is_some() && event.user.as_deref().is_some_and(|user| user != root.id))
        .map(|event| event.id)
        .collect();
    assert!(manager_view.contains(&sign_in), "the manager view holds the sign-in of the member");
    let mut expected = manager_view;
    expected.insert(settings_mail);
    assert_eq!(ids_in(&auth, &as_admin, &all), expected, "R48: the manager view and settings:mail, not secrets:mail");
    let admin_by_user = auth.auth().event_reader_of_user(&admin.id).expect("a manager");
    assert_eq!(ids_in(&auth, &admin_by_user, &all), expected, "the server call: the same rows");
}

/// The operator view shows only the detail keys of the kind in `OPERATOR_EVENTS`, and blanks the address, the user
/// agent, the session and the token of a row of another actor. The reader's own row keeps them.
#[tokio::test]
async fn the_operator_view_projects_the_detail_and_blanks_another_actors_request() {
    let auth = TestAuth::start(operator_roles()).await;
    let root = auth.make_superuser().await;
    let member = auth.make_user("member").await;
    let kind = "operator.grant.created";
    let detail = json!({
        "group": "backups", "fn": "now", "outcome": "ok", "reason": "r", "grantId": "g1", "singleUse": true,
        "expiresAt": 5, "runId": "run-1", "count": 2, "secretish": "s3cret-planted",
    });
    let row = |user: Option<&str>, actor: Actor, session: &str| Row {
        actor: Some(actor),
        session: Some(session.to_string()),
        api_token: Some("token-id-1".to_string()),
        detail: detail.clone(),
        ..Row::new(kind, user, 1_000)
    };
    let cases = [
        ("a superuser", true, row(Some(&root.id), user_actor(&root, true, "owner", false), "root-session")),
        ("the CLI", true, row(None, CLI, "cli-session")),
        ("the reader", false, row(Some(&member.id), user_actor(&member, false, "member", false), "own-session")),
    ];
    let ids = write_rows(&auth, cases.iter().map(|(_, _, row)| row.clone()).collect()).await;
    let as_member = reader_of(&auth, &member).await;
    assert!(as_member.is_ok(), "a role with a group reads: {as_member:?}");
    let as_member = as_member.expect("checked above");
    let seen: BTreeMap<i64, EventView> =
        read_all(&auth, &as_member, &EventQuery::default()).into_iter().map(|event| (event.id, event)).collect();
    let full: BTreeMap<i64, EventView> =
        read_all(&auth, &EventReader::Superuser, &EventQuery::default()).into_iter().map(|event| (event.id, event)).collect();
    let union: BTreeSet<String> = ["group", "fn", "outcome", "reason", "grantId", "singleUse", "expiresAt", "runId", "count"]
        .iter()
        .map(|key| (*key).to_string())
        .collect();
    let of_kind: BTreeSet<String> = OPERATOR_EVENTS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, keys)| keys.iter().map(|key| (*key).to_string()).collect())
        .expect("a listed kind");
    let stored = source();
    for ((name, blank, row), id) in cases.iter().zip(&ids) {
        let event = seen.get(id).unwrap_or_else(|| panic!("{name}: the member reads the row"));
        let keys = key_set(&event.detail);
        assert!(keys.is_subset(&union), "{name}: only the operator keys: {}", event.detail);
        assert_eq!(keys, of_kind, "{name}: the keys of the kind");
        assert!(!event.detail.to_string().contains("s3cret-planted"), "{name}: the planted key is gone");
        let as_stored = (stored.ip.clone(), stored.user_agent.clone(), row.session.clone(), row.api_token.clone());
        let expected = if *blank { (String::new(), String::new(), None, None) } else { as_stored.clone() };
        assert_eq!((event.ip.clone(), event.user_agent.clone(), event.session.clone(), event.api_token.clone()), expected, "{name}");
        let root_row = full.get(id).unwrap_or_else(|| panic!("{name}: the superuser reads the row"));
        assert_eq!(root_row.detail.get("secretish"), Some(&json!("s3cret-planted")), "{name}: the superuser reads each key");
        assert_eq!((root_row.ip.clone(), root_row.user_agent.clone(), root_row.session.clone(), root_row.api_token.clone()), as_stored);
    }
}

/// A role with no group and no manager role reads nothing: both readers are `forbidden`, and a reader of such a role
/// is `forbidden` at the read. A token of a role with a group is `forbidden`: a token reads only while its user is a
/// superuser. The positive control: the member, with a group, reads.
#[tokio::test]
async fn a_role_with_no_group_and_no_manager_role_is_forbidden() {
    let auth = TestAuth::start(operator_roles()).await;
    let owner = auth.make_user("owner").await;
    let member = auth.make_user("member").await;
    let error = reader_of(&auth, &owner).await.expect_err("an owner");
    assert_eq!(code(&error), "forbidden");
    let error = auth.auth().event_reader_of_user(&owner.id).expect_err("an owner");
    assert_eq!(code(&error), "forbidden");
    let error = EventReader::of(auth.auth().settings(), &user_actor(&member, false, "member", true)).expect_err("a token");
    assert_eq!(code(&error), "forbidden", "a token of a role with a group");
    let not_a_reader = EventReader::manager_for_tests(&owner.id, "owner");
    let error = auth.auth().read_events(&not_a_reader, EventQuery::default()).expect_err("an owner reader");
    assert_eq!(code(&error), "forbidden");
    let as_member = reader_of(&auth, &member).await;
    assert!(as_member.is_ok(), "the positive control: {as_member:?}");
}

/// The read checks the reader's own users row again, also for the operator rows: a reader of a member that then got
/// another role (also a manager role with other groups), was disabled or was deleted reads an empty page. The twin:
/// before the change the same reader reads the row.
#[tokio::test]
async fn a_reader_whose_role_changed_reads_nothing() {
    let auth = TestAuth::start(operator_roles()).await;
    let root = auth.make_superuser().await;
    let ids = write_operator(&auth, vec![("operator.grant.created", user_actor(&root, true, "owner", false), "backups")]).await;
    type Change = fn(&ferrobase_auth::Auth, &str) -> ferrobase_auth::AuthResult<()>;
    let changes: [(&str, Change); 4] = [
        ("a role with no group", |service, id| ferrobase_auth::ops::user_set_role(service, &CLI, id, "owner").map(|_| ())),
        ("a manager role", |service, id| ferrobase_auth::ops::user_set_role(service, &CLI, id, "admin").map(|_| ())),
        ("disabled", |service, id| ferrobase_auth::ops::user_set_disabled(service, &CLI, id, true).map(|_| ())),
        ("deleted", |service, id| ferrobase_auth::ops::user_delete(service, &CLI, id)),
    ];
    for (name, change) in changes {
        let member = auth.make_user("member").await;
        let reader = reader_of(&auth, &member).await;
        assert!(reader.is_ok(), "{name}: a role with a group reads: {reader:?}");
        let reader = reader.expect("checked above");
        assert!(ids_in(&auth, &reader, &EventQuery::default()).contains(&ids[0]), "{name}: the row before the change");
        let id = member.id.clone();
        cli(&auth, move |service| change(service, &id)).await;
        let page = auth.auth().read_events(&reader, EventQuery::default()).expect("a page");
        assert!(page.events.is_empty() && page.next.is_none(), "{name}: the old reader reads nothing: {page:?}");
    }
}

/// A group of a family with no section (`settings:`) is not a group. A `settings:*` reader does not read a row with it,
/// and the writer of the operator events refuses it. The twins: `settings:mail` is read and written.
#[tokio::test]
async fn a_group_with_no_section_is_neither_read_nor_written() {
    let auth = TestAuth::start(operator_roles()).await;
    let root = auth.make_superuser().await;
    let admin = auth.make_user("admin").await;
    let row = |group: &str| Row {
        actor: Some(user_actor(&root, true, "owner", false)),
        detail: json!({"group": group, "fn": null, "outcome": "ok"}),
        ..Row::new("operator.grant.created", Some(&root.id), 1_000)
    };
    let ids = write_rows(&auth, vec![row("settings:"), row("secrets:"), row("settings:mail")]).await;
    let as_admin = reader_of(&auth, &admin).await.expect("a manager");
    let seen = ids_in(&auth, &as_admin, &EventQuery::default());
    assert!(!seen.contains(&ids[0]), "a settings:* reader reads no row of the group settings:");
    assert!(!seen.contains(&ids[1]), "a settings:* reader reads no row of the group secrets:");
    assert!(seen.contains(&ids[2]), "the twin: the row of settings:mail");

    let write = |group: &'static str| {
        let actor = user_actor(&root, true, "owner", false);
        auth.database().system_write(Vec::new(), move |tx| {
            let source = source();
            let event =
                OperatorEvent { at: 1_000, actor: &actor, source: &source, group, function: None, outcome: "ok", extra: Value::Null };
            record_operator_in(tx, "operator.grant.created", event)
        })
    };
    for group in ["settings:", "secrets:", "settings", "nope"] {
        assert!(write(group).is_err(), "the writer refuses the group {group:?}");
    }
    assert!(write("settings:mail").is_ok(), "the twin: the writer writes settings:mail");
}

/// R48 over HTTP: a role that holds only a group (not a manager, not a superuser) reads the operator events of its
/// group and no event of another group. A role with no group gets `forbidden`.
#[tokio::test]
async fn a_group_role_reads_its_operator_events_over_r48() {
    let auth = TestAuth::start(operator_roles()).await;
    let root = auth.make_superuser().await;
    let member = auth.make_user("member").await;
    let owner = auth.make_user("owner").await;
    let by_root = user_actor(&root, true, "owner", false);
    let ids =
        write_operator(&auth, vec![("operator.grant.created", by_root.clone(), "backups"), ("operator.grant.created", by_root, "restore")])
            .await;
    let token = auth.sign_in(&member).await.access_token;
    let reply = auth.http().with_bearer(&token).get("/api/auth/admin/events").await;
    assert_eq!(reply.status, 200, "a role with a group reads R48: {reply:?}");
    let page = reply.json();
    let seen: BTreeSet<i64> = page["events"].as_array().expect("events").iter().filter_map(|event| event["id"].as_i64()).collect();
    assert_eq!(seen, BTreeSet::from([ids[0]]), "only the row of backups: {page}");
    let kinds = auth.http().with_bearer(&token).get("/api/auth/admin/events?event=operator.grant.created").await;
    assert_eq!(kinds.status, 200, "{kinds:?}");
    assert_eq!(kinds.json()["events"].as_array().map(Vec::len), Some(1), "a filter shows no row of restore");
    let owner_token = auth.sign_in(&owner).await.access_token;
    let refused = auth.http().with_bearer(&owner_token).get("/api/auth/admin/events").await;
    let body = refused.json();
    assert_eq!((refused.status, body["error"]["code"].as_str()), (403, Some("forbidden")), "{refused:?}");
    let keys = key_set(&body);
    assert_eq!(keys, BTreeSet::from(["error".to_string()]), "the body holds no events and no next: {body}");
}

/// A manager role with no operator group reads the manager view as before the operator view: no operator row, also of
/// its own family or of a user in its view. The settings are TinyCld's, which give no role a group.
#[tokio::test]
async fn a_manager_with_no_group_reads_no_operator_event() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let manager = auth.make_user("admin").await;
    let member = auth.make_user("member").await;
    let as_member = user_actor(&member, false, "member", false);
    let operator_ids = write_operator(
        &auth,
        vec![
            ("operator.grant.created", user_actor(&root, true, "owner", false), "backups"),
            ("operator.grant.created", as_member.clone(), "settings:mail"),
            ("operator.grant.revoked", as_member, "settings:mail"),
            ("operator.grant.used", CLI, "mfa"),
        ],
    )
    .await;
    let sign_in = write_rows(&auth, vec![Row::new("sign_in", Some(&member.id), 1_000)]).await[0];
    let reader = reader_of(&auth, &manager).await.expect("a manager");
    let EventReader::Manager(of_manager) = &reader else { panic!("a manager reader: {reader:?}") };
    assert!(of_manager.manager() && !of_manager.groups().holds_any(), "a manager with no group: {of_manager:?}");
    let full = read_all(&auth, &EventReader::Superuser, &EventQuery::default());
    let manager_view: BTreeSet<i64> = full
        .iter()
        .filter(|event| listed(&event.event).is_some() && event.user.as_deref().is_some_and(|user| user != root.id))
        .map(|event| event.id)
        .collect();
    assert!(manager_view.contains(&sign_in), "the positive control: the sign-in of the member");
    let seen = ids_in(&auth, &reader, &EventQuery::default());
    assert_eq!(seen, manager_view, "the manager view, as before");
    for id in &operator_ids {
        assert!(!seen.contains(id), "no operator row: {id}");
    }
    let by_kind = EventQuery { event: Some("operator.grant.created".to_string()), ..EventQuery::default() };
    assert!(ids_in(&auth, &reader, &by_kind).is_empty(), "no operator row through a filter");
}
