//! The seat check of the auth paths (gap G62, task T2): each auth write that can put a `users` row into a seat gives the
//! data layer its kind and its actor, and maps a refusal to `seat_refused` (402, the app's message) and a failed check to
//! `seat_check_failed` (503). A refused write writes nothing: no `users`, `_credentials`, `_auth_tokens` or
//! `_auth_events` row, and no mail. The writes that never grant a seat call no hook. The hook is the scripted server code
//! of the data crate (`SeatScript`). No test waits on real time.
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use ferrobase_auth::{
    ops::{SeedDemoUser, SeedUserValues, UserCreate, seed_demo_user_create, seed_user_reset, user_create_as},
    package_sessions::{EnsureArgs, ProvedEmail},
    service::Actor,
    test_support::{NewTestUser, Reply, SettingsPatch, TestAuth, TestUser},
};
use ferrobase_data::grants::SessionsGrant;
use ferrobase_data::{HookError, SeatActor, SeatInput, SeatKind, SeatScript, UserId, test_id};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::log_lines::test_log;

fn tinycld() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
}

/// The message of the refusal of the switch hook ([`switch`]).
const PLAN_FULL: &str = "the plan has no free seat";

/// A seat hook that refuses each seat while the switch is on, with [`PLAN_FULL`].
fn switch() -> (Arc<SeatScript>, Arc<AtomicBool>) {
    let refuse = Arc::new(AtomicBool::new(true));
    let held = refuse.clone();
    let script = SeatScript::new(move |_| {
        if held.load(Ordering::SeqCst) {
            Err(HookError::Rejected { reason: "plan_full".into(), message: PLAN_FULL.into(), field: None })
        } else {
            Ok(())
        }
    });
    (script, refuse)
}

/// A seat hook that throws at each call.
fn thrower() -> Arc<SeatScript> {
    SeatScript::new(|_| Err(HookError::Threw { message: "a bug of the app".into(), stack: String::new() }))
}

/// The tables that a refused write must leave as they were, row by row (each row as the text of its values). Each
/// statement is static.
const TABLES: [(&str, &str); 4] = [
    ("users", "SELECT * FROM users"),
    ("_credentials", "SELECT * FROM _credentials"),
    ("_auth_tokens", "SELECT * FROM _auth_tokens"),
    ("_auth_events", "SELECT * FROM _auth_events"),
];

fn snapshot(auth: &TestAuth) -> BTreeSet<String> {
    auth.database()
        .auth_read(|conn| {
            let mut rows = BTreeSet::new();
            for (table, sql) in TABLES {
                let mut statement = conn.prepare(sql)?;
                let columns = statement.column_count();
                let mut found = statement.query([])?;
                while let Some(row) = found.next()? {
                    let values =
                        (0..columns).map(|index| row.get_ref(index).map(|value| format!("{value:?}"))).collect::<Result<Vec<_>, _>>()?;
                    rows.insert(format!("{table}: {}", values.join(", ")));
                }
            }
            Ok(rows)
        })
        .expect("a read of the tables")
}

fn code(reply: &Reply) -> (u16, String, String) {
    let body = reply.json();
    let text = |key: &str| body["error"][key].as_str().unwrap_or_default().to_string();
    (reply.status, text("code"), text("message"))
}

fn control_error(answer: &Value) -> (String, String) {
    assert_eq!(answer["ok"], false, "{answer}");
    let text = |key: &str| answer["error"][key].as_str().unwrap_or_default().to_string();
    (text("code"), text("message"))
}

fn kinds_and_actors(script: &SeatScript) -> Vec<(SeatKind, SeatActor)> {
    script.inputs().into_iter().map(|SeatInput { kind, actor, .. }| (kind, actor)).collect()
}

fn user_actor(user: &TestUser) -> SeatActor {
    SeatActor::User(UserId::from(user.id.clone()))
}

/// R40 of `name` with the role `role`, with a mail.
async fn invite(auth: &TestAuth, token: &str, name: &str, role: &str) -> Reply {
    let body = json!({"id": test_id(name), "email": format!("{name}@example.test"), "role": role, "sendMail": true});
    auth.http().with_bearer(token).post("/api/auth/admin/users", &body).await
}

/// R43 of the user `id`.
async fn patch(auth: &TestAuth, token: &str, id: &str, value: &Value) -> Reply {
    let body = serde_json::to_vec(value).expect("json");
    auth.http().with_bearer(token).send("PATCH", &format!("/api/auth/admin/users/{id}"), Some("application/json"), body).await
}

fn disabled(auth: &TestAuth, id: &str) -> bool {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT disabled FROM users WHERE id = ?1", [id], |row| row.get(0)))
        .expect("a row")
}

/// R40: an invite over the cap is `seat_refused` (402) with the app's message, writes no row and sends no mail; an
/// invite under the cap and an invite of a guest pass. The hook gets the kind `invite` and the admin as the actor.
#[tokio::test]
async fn an_invite_over_the_cap_is_refused_and_one_under_it_passes() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    let script = SeatScript::cap(2);
    auth.database().attach_seat_code(script.source());

    let first = invite(&auth, &token, "first", "member").await;
    assert_eq!(first.status, 200, "{first:?}");
    let before = snapshot(&auth);
    let refused = invite(&auth, &token, "second", "member").await;
    assert_eq!(code(&refused), (402, "seat_refused".to_string(), "no free seat".to_string()), "{refused:?}");
    assert_eq!(snapshot(&auth), before, "a refused invite writes nothing");
    let guest = invite(&auth, &token, "guest", "guest").await;
    assert_eq!(guest.status, 200, "{guest:?}");

    let sent: BTreeSet<String> = auth.mails().await.into_iter().map(|mail| mail.to).collect();
    let want: BTreeSet<String> = ["first@example.test", "guest@example.test"].into_iter().map(String::from).collect();
    assert_eq!(sent, want, "no mail for the refused invite");
    let invite_by_owner = (SeatKind::Invite, user_actor(&owner));
    assert_eq!(kinds_and_actors(&script), vec![invite_by_owner.clone(), invite_by_owner.clone(), invite_by_owner]);
}

/// A hook that throws, and no free runtime: the invite is `seat_check_failed` (503), writes nothing and sends no mail.
/// Each failure has one error line in the log (the data layer's), not a second one of the HTTP layer.
#[tokio::test]
async fn a_failed_seat_check_is_503_and_writes_nothing() {
    let log = test_log("seat::a_failed_seat_check_is_503_and_writes_nothing");
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    auth.database().attach_seat_code(thrower().source());
    let before = snapshot(&auth);
    let thrown = invite(&auth, &token, "thrown", "member").await;
    assert_eq!((thrown.status, code(&thrown).1), (503, "seat_check_failed".to_string()), "{thrown:?}");

    let busy = SeatScript::cap(10);
    busy.set_busy(true);
    auth.database().attach_seat_code(busy.source());
    let unserved = invite(&auth, &token, "busy", "member").await;
    assert_eq!((unserved.status, code(&unserved).1), (503, "seat_check_failed".to_string()), "{unserved:?}");
    assert_eq!(snapshot(&auth), before, "a failed check writes nothing");
    assert!(auth.mails().await.is_empty(), "no mail");
    let errors: Vec<String> = log.text().lines().filter(|line| line.contains("ERROR")).map(String::from).collect();
    assert_eq!(errors.len(), 2, "one error line for each failure: {errors:?}");
    assert!(errors.iter().all(|line| line.contains("seat_check_failed") && line.contains("kind=\"invite\"")), "{errors:?}");
}

/// The control op `user.create` (a password, and `invite: true`) and `user.set_role`: the CLI is the actor; a refusal
/// is `seat_refused` with the app's message and writes nothing; a throw is `seat_check_failed`.
#[tokio::test]
async fn the_control_ops_are_checked_with_the_cli_actor() {
    let auth = TestAuth::start(tinycld()).await;
    let member = auth.make_user("member").await;
    let (script, refuse) = switch();
    auth.database().attach_seat_code(script.source());
    let create = |name: &str, extra: Value| {
        let mut args = json!({"email": format!("{name}@example.test"), "role": "member"});
        if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
            args.extend(extra.clone());
        }
        json!({"v": 1, "op": "user.create", "args": args})
    };
    let password = json!({"password": "a long password of the cli user"});
    let role = json!({"v": 1, "op": "user.set_role", "args": {"user": member.id, "role": "admin"}});

    let before = snapshot(&auth);
    for request in [create("cli", password.clone()), create("cli.invite", json!({"invite": true})), role.clone()] {
        let answer = auth.control(&request).await;
        assert_eq!(control_error(&answer), ("seat_refused".to_string(), PLAN_FULL.to_string()), "{request}");
    }
    assert_eq!(snapshot(&auth), before, "a refused op writes nothing");

    refuse.store(false, Ordering::SeqCst);
    for request in [create("cli", password.clone()), create("cli.invite", json!({"invite": true})), role] {
        let answer = auth.control(&request).await;
        assert_eq!(answer["ok"], true, "{request}: {answer}");
    }
    let kinds: Vec<_> = kinds_and_actors(&script).into_iter().map(|(kind, actor)| (kind, actor == SeatActor::Cli)).collect();
    let once = [(SeatKind::Create, true), (SeatKind::Invite, true), (SeatKind::Role, true)];
    assert_eq!(kinds, [once, once].concat());

    auth.database().attach_seat_code(thrower().source());
    let before = snapshot(&auth);
    let answer = auth.control(&create("thrown", password)).await;
    assert_eq!(control_error(&answer).0, "seat_check_failed");
    assert_eq!(snapshot(&auth), before, "a failed check writes nothing");
}

/// R21: the first-run setup runs the check with the kind `setup` and the actor `system`. A refusal is `seat_refused`,
/// writes nothing and keeps the setup open; with a free seat the setup passes.
#[tokio::test]
async fn the_setup_is_checked_with_the_kind_setup() {
    let auth = TestAuth::start(tinycld()).await;
    let token = auth.setup_token().expect("a setup token");
    let script = SeatScript::cap(0);
    auth.database().attach_seat_code(script.source());
    let body = json!({
        "token": token,
        "id": test_id("first"),
        "email": "first@example.test",
        "name": "First",
        "password": "a long password of the first owner",
    });
    let before = snapshot(&auth);
    let refused = auth.http().post("/api/auth/setup", &body).await;
    assert_eq!(code(&refused), (402, "seat_refused".to_string(), "no free seat".to_string()), "{refused:?}");
    assert_eq!(snapshot(&auth), before, "a refused setup writes nothing");
    assert_eq!(kinds_and_actors(&script), vec![(SeatKind::Setup, SeatActor::System)]);

    auth.database().attach_seat_code(thrower().source());
    let thrown = auth.http().post("/api/auth/setup", &body).await;
    assert_eq!((thrown.status, code(&thrown).1), (503, "seat_check_failed".to_string()), "{thrown:?}");
    assert_eq!(snapshot(&auth), before, "a failed check writes nothing");

    let open = SeatScript::cap(1);
    auth.database().attach_seat_code(open.source());
    let done = auth.http().post("/api/auth/setup", &body).await;
    assert_eq!(done.status, 200, "{done:?}");
    assert_eq!(kinds_and_actors(&open), vec![(SeatKind::Setup, SeatActor::System)]);
}

/// R21 whose first check passed while a superuser is made before its write: the write answers `not_found` as before,
/// because its check "no superuser exists" runs before the op and its seat check. The hook is never called.
#[tokio::test]
async fn a_late_setup_is_not_found_before_the_seat_check() {
    let auth = TestAuth::start(tinycld()).await;
    let token = auth.setup_token().expect("a setup token");
    let body = json!({
        "token": token,
        "id": test_id("late"),
        "email": "late@example.test",
        "name": "Late",
        "password": "a long password of the late owner",
    });
    let mut hold = auth.hold_hashes();
    let client = auth.http();
    let pending = ferrobase_spawn::spawn(async move { client.post("/api/auth/setup", &body).await });
    hold.reached().await;
    // No password: the hash gate holds no write of this user.
    auth.make_user_with(NewTestUser { role: "owner".to_string(), superuser: true, password: None, ..NewTestUser::default() }).await;
    let (script, _refuse) = switch();
    auth.database().attach_seat_code(script.source());
    hold.open();
    let late = pending.await.expect("the request ends");
    assert_eq!((late.status, code(&late).1), (404, "not_found".to_string()), "{late:?}");
    assert_eq!(script.calls(), 0, "{:?}", script.inputs());
}

/// A seed create gives the kind `seed` (not `create`), and a seed reset that enables a user gives `enable`; both with
/// the actor `system`. A refusal keeps the code and the message and writes nothing.
#[tokio::test]
async fn a_seed_create_and_a_seed_reset_are_checked() {
    let auth = TestAuth::start(tinycld()).await;
    let seeded = auth
        .make_user_with(NewTestUser {
            disabled: true,
            email: Some("seeded@example.test".to_string()),
            password: Some("seed-password".to_string()),
            ..NewTestUser::default()
        })
        .await;
    let (script, refuse) = switch();
    auth.database().attach_seat_code(script.source());
    let create = || UserCreate {
        id: Some(test_id("seed")),
        email: "seed@example.test".to_string(),
        name: None,
        username: None,
        role: "member".to_string(),
        superuser: false,
        password: Some("a long password of the seed user".to_string()),
        password_hash: None,
        invite: None,
    };
    let values = || SeedUserValues {
        email: seeded.email.clone(),
        name: None,
        username: None,
        role: "member".to_string(),
        superuser: false,
        password: Some(Zeroizing::new("seed-password".to_string())),
    };
    let before = snapshot(&auth);
    let error = user_create_as(auth.auth(), &Actor::System, create(), SeatKind::Seed).await.expect_err("refused");
    assert_eq!((error.code, error.status, error.message.as_str()), ("seat_refused", 402, PLAN_FULL));
    let error = seed_user_reset(auth.auth(), &seeded.id, values()).await.expect_err("refused");
    assert_eq!((error.code, error.status), ("seat_refused", 402));
    assert_eq!(snapshot(&auth), before, "a refused seed writes nothing");

    auth.database().attach_seat_code(thrower().source());
    let error = user_create_as(auth.auth(), &Actor::System, create(), SeatKind::Seed).await.expect_err("a failed check");
    assert_eq!((error.code, error.status), ("seat_check_failed", 503));
    let error = seed_user_reset(auth.auth(), &seeded.id, values()).await.expect_err("a failed check");
    assert_eq!((error.code, error.status), ("seat_check_failed", 503));
    assert_eq!(snapshot(&auth), before, "a failed check writes nothing");

    auth.database().attach_seat_code(script.source());
    refuse.store(false, Ordering::SeqCst);
    user_create_as(auth.auth(), &Actor::System, create(), SeatKind::Seed).await.expect("a free seat");
    seed_user_reset(auth.auth(), &seeded.id, values()).await.expect("a free seat");
    assert!(!disabled(&auth, &seeded.id));
    let once = [(SeatKind::Seed, SeatActor::System), (SeatKind::Enable, SeatActor::System)];
    assert_eq!(kinds_and_actors(&script), [once.clone(), once].concat());
}

/// `ensure` of `ann@example.com` by the package `demo`, with a proof of it and a grant of guests, on this thread.
fn ensure_ann(service: &ferrobase_auth::Auth) -> ferrobase_auth::AuthResult<ferrobase_auth::package_sessions::Ensured> {
    let package = ferrobase_data::PackageName::parse("demo").expect("a package name");
    let grant = SessionsGrant { start: vec!["guest".to_string()], create: Some("guest".to_string()), demo: None };
    let proof = Some(ProvedEmail { package: &package, email: "ann@example.com" });
    let ip = std::net::IpAddr::from([192, 0, 2, 1]);
    let args = EnsureArgs { package: &package, grant: &grant, proof, email: "ann@example.com", name: None, ip, user_agent: "" };
    service.package_ensure(args)
}

/// Review of Task 7, item 1: two parallel ensures of one email with a plan of one free seat. The loser finds the email
/// inside its write, before the seat check, so it never gets `seat_refused` for a user that exists: both answers have the
/// one user, one with `created` true. The seat hook runs once.
#[tokio::test]
async fn a_parallel_ensure_with_one_free_seat_answers_the_winner() {
    let auth = TestAuth::start(tinycld()).await;
    let free = Arc::new(AtomicBool::new(true));
    let script = SeatScript::new(move |_| {
        if free.swap(false, Ordering::SeqCst) {
            Ok(())
        } else {
            Err(HookError::Rejected { reason: "plan_full".into(), message: PLAN_FULL.into(), field: None })
        }
    });
    auth.database().attach_seat_code(script.source());
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let calls: Vec<_> = (0..2)
        .map(|_| {
            let (service, barrier) = (auth.auth().clone(), barrier.clone());
            ferrobase_spawn::spawn_blocking(move || {
                barrier.wait();
                ensure_ann(&service)
            })
        })
        .collect();
    let mut answers = Vec::new();
    for call in calls {
        answers.push(call.await.expect("the call ends").unwrap_or_else(|error| panic!("{error:?}")));
    }
    let ids: BTreeSet<String> = answers.iter().map(|answer| answer.id.clone()).collect();
    let created: BTreeSet<bool> = answers.iter().map(|answer| answer.created).collect();
    assert_eq!((ids.len(), created), (1, BTreeSet::from([true, false])), "{answers:?}");
    assert_eq!(kinds_and_actors(&script).len(), 1, "the loser reached no seat check");
}

/// `ctx.auth.users.ensure` (the package-sessions plan, Task 7; ruling 7 of the seat refusal): the insert of a new user
/// gives the kind `create` and the package as the actor. A refusal is `seat_refused` (402) with the app's message and
/// writes nothing; with a free seat the user is made.
#[tokio::test]
async fn an_ensure_is_checked_with_the_package_actor() {
    let auth = TestAuth::start(tinycld()).await;
    let (script, refuse) = switch();
    auth.database().attach_seat_code(script.source());
    let ensure = || {
        let service = auth.auth().clone();
        ferrobase_spawn::spawn_blocking(move || ensure_ann(&service))
    };
    let before = snapshot(&auth);
    let error = ensure().await.expect("the call ends").expect_err("refused");
    assert_eq!((error.code, error.status, error.message.as_str()), ("seat_refused", 402, PLAN_FULL));
    assert_eq!(snapshot(&auth), before, "a refused ensure writes nothing");
    refuse.store(false, Ordering::SeqCst);
    let made = ensure().await.expect("the call ends").expect("a free seat");
    assert!(made.created);
    let package = ferrobase_data::PackageName::parse("demo").expect("a package name");
    let once = (SeatKind::Create, SeatActor::Package(package));
    assert_eq!(kinds_and_actors(&script), [once.clone(), once]);
}

/// A seed demo user with no password (the package-sessions plan, Task 5; ruling 7 of the seat refusal): the insert gives
/// the kind `seed` and the seeding package as the actor. A refusal keeps the code and the message and writes nothing.
/// With a free seat the user has the marker of the package, no password, the mark `package_made_at`, and one event
/// `user.demo_set` with the actor `system`.
#[tokio::test]
async fn a_seed_demo_user_is_checked_with_the_package_actor() {
    let auth = TestAuth::start(tinycld()).await;
    let (script, refuse) = switch();
    auth.database().attach_seat_code(script.source());
    let package = ferrobase_data::PackageName::parse("demo").expect("a package name");
    let demo = || SeedDemoUser {
        id: test_id("demo seed"),
        email: "demo@example.test".to_string(),
        name: Some("Demo".to_string()),
        username: None,
        role: "guest".to_string(),
    };
    let before = snapshot(&auth);
    let error = seed_demo_user_create(auth.auth(), &package, demo()).await.expect_err("refused");
    assert_eq!((error.code, error.status, error.message.as_str()), ("seat_refused", 402, PLAN_FULL));
    assert_eq!(snapshot(&auth), before, "a refused seed writes nothing");
    refuse.store(false, Ordering::SeqCst);
    let user = seed_demo_user_create(auth.auth(), &package, demo()).await.expect("a free seat");
    assert_eq!(user.id, test_id("demo seed"));
    let once = (SeatKind::Seed, SeatActor::Package(package.clone()));
    assert_eq!(kinds_and_actors(&script), [once.clone(), once]);
    let id = user.id.clone();
    let (marker, password, made): (Option<String>, Option<String>, Option<i64>) = auth
        .database()
        .auth_read(move |conn| {
            conn.query_row(
                "SELECT u.demo_package, c.password, c.package_made_at FROM users u JOIN _credentials c ON c.user = u.id WHERE u.id = ?1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
        })
        .expect("the rows");
    assert_eq!((marker.as_deref(), password), (Some("demo"), None));
    assert!(made.is_some(), "the mark package_made_at");
    let events: Vec<(String, Option<String>, Value)> =
        auth.events().into_iter().map(|event| (event.event, event.actor, event.detail)).collect();
    assert_eq!(events, [("user.demo_set".to_string(), Some("system".to_string()), json!({"package": "demo"}))]);
    // The mark makes the user active, not a pending invite: R41 is `conflict`. No password signs in.
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    let again = auth.http().with_bearer(&token).post(&format!("/api/auth/admin/users/{}/invite", user.id), &json!({})).await;
    assert_eq!((code(&again).0, code(&again).1.as_str()), (409, "conflict"), "{again:?}");
    let sign_in = auth.http().post("/api/auth/sign-in", &json!({"name": "demo@example.test", "password": "any password at all"})).await;
    assert_eq!((code(&sign_in).0, code(&sign_in).1.as_str()), (401, "invalid_credentials"), "{sign_in:?}");
}

/// R43: an enable, a role change and a superuser grant are each checked with their kind and the admin as the actor. A
/// refusal is `seat_refused` (402) with the app's message and changes nothing; a throw is `seat_check_failed` (503).
#[tokio::test]
async fn each_update_that_grants_a_seat_is_checked() {
    let auth = TestAuth::start(tinycld()).await;
    let admin = auth.make_user_with(NewTestUser { role: "owner".to_string(), superuser: true, ..NewTestUser::default() }).await;
    let token = auth.sign_in(&admin).await.access_token;
    let off = auth.make_user_with(NewTestUser { disabled: true, ..NewTestUser::default() }).await;
    let member = auth.make_user("member").await;
    let (script, refuse) = switch();
    auth.database().attach_seat_code(script.source());
    let changes = [
        (off.id.clone(), json!({"disabled": false}), SeatKind::Enable),
        (member.id.clone(), json!({"role": "admin"}), SeatKind::Role),
        (member.id.clone(), json!({"superuser": true}), SeatKind::Superuser),
    ];
    let before = snapshot(&auth);
    for (id, value, _) in &changes {
        let refused = patch(&auth, &token, id, value).await;
        assert_eq!(code(&refused), (402, "seat_refused".to_string(), PLAN_FULL.to_string()), "{value}: {refused:?}");
    }
    assert_eq!(snapshot(&auth), before, "a refused update changes nothing");

    auth.database().attach_seat_code(thrower().source());
    let thrown = patch(&auth, &token, &off.id, &json!({"disabled": false})).await;
    assert_eq!((thrown.status, code(&thrown).1), (503, "seat_check_failed".to_string()), "{thrown:?}");
    assert!(disabled(&auth, &off.id));

    auth.database().attach_seat_code(script.source());
    refuse.store(false, Ordering::SeqCst);
    for (id, value, _) in &changes {
        let passed = patch(&auth, &token, id, value).await;
        assert_eq!(passed.status, 200, "{value}: {passed:?}");
    }
    let once: Vec<_> = changes.iter().map(|(_, _, kind)| (*kind, user_actor(&admin))).collect();
    assert_eq!(kinds_and_actors(&script), [once.clone(), once].concat());
}

/// An invite accept, a rename, a disable, a superuser removal and a delete grant no seat: they pass with a hook that
/// refuses each seat, and the hook is never called.
#[tokio::test]
async fn the_writes_that_grant_no_seat_call_no_hook() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user_with(NewTestUser { role: "owner".to_string(), superuser: true, ..NewTestUser::default() }).await;
    let token = auth.sign_in(&owner).await.access_token;
    let other = auth.make_user_with(NewTestUser { role: "admin".to_string(), superuser: true, ..NewTestUser::default() }).await;
    let member = auth.make_user("member").await;
    let invited = invite(&auth, &token, "invited", "member").await;
    assert_eq!(invited.status, 200, "{invited:?}");
    let invite_token = invited.json()["invite"]["token"].as_str().expect("a token").to_string();
    let (script, _refuse) = switch();
    auth.database().attach_seat_code(script.source());

    let accepted = auth
        .http()
        .post("/api/auth/invite/accept", &json!({"token": invite_token, "name": "Invited", "password": "a long password of the invited"}))
        .await;
    assert_eq!(accepted.status, 200, "{accepted:?}");
    let body = serde_json::to_vec(&json!({"name": "Owner Renamed"})).expect("json");
    let renamed = auth.http().with_bearer(&token).send("PATCH", "/api/auth/me", Some("application/json"), body).await;
    assert_eq!(renamed.status, 200, "{renamed:?}");
    let off = patch(&auth, &token, &member.id, &json!({"disabled": true})).await;
    assert_eq!(off.status, 200, "{off:?}");
    let lost = patch(&auth, &token, &other.id, &json!({"superuser": false})).await;
    assert_eq!(lost.status, 200, "{lost:?}");
    let deleted = auth
        .http()
        .with_bearer(&token)
        .send("DELETE", &format!("/api/auth/admin/users/{}", member.id), Some("application/json"), Vec::new())
        .await;
    assert!(deleted.status < 300, "{deleted:?}");
    assert_eq!(script.calls(), 0, "{:?}", script.inputs());
}
