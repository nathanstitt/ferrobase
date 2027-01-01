//! The user delete with its offboard (plan offboard, Task 3; D1, D4, D5, F7, F12, F14 and rulings C1-C6): R44 with
//! `transferTo`, `dryRun` and `options`, the socket op, the server-code delete, and the self-delete R57. The app schema has
//! two declared reassign fields (`demo/notes.owner`, and `demo/members.user` with a unique index); a test source gives
//! one scripted Rust step of the package `demo`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A refused delete changes nothing: no row, no step, no
//! event.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_auth::{
    Actor, Caller,
    ops::{self, DeleteRequest},
    test_support::{NewTestUser, Reply, SettingsPatch, Signed, TestAuth, TestUser},
};
use ferrobase_data::{
    Busy, CollectionName, OffboardCounts, OffboardError, OffboardInput, OffboardPhase, OffboardPlan, OffboardSource, Op, PackageAccess,
    PackageName, Peers, Row, RustStep, UserId, Value as DataValue, package_scope::PackageScope,
};
use ferrobase_sync::auth::{Scopes, SessionKind};
use serde_json::{Value, json};

const MINUTE: Duration = Duration::from_secs(60);

/// The app schema: `notes.owner` and `members.user` are reassign fields; `members.user` is unique.
const APP: &str = r#"{"formatVersion":7,"collections":{
"members":{"fields":{"user":{"type":"relation","target":"users","onDelete":"restrict","required":false,"offboard":"reassign"}},"indexes":[{"fields":["user"],"unique":true}],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
"notes":{"fields":{"title":{"type":"text","required":false},"owner":{"type":"relation","target":"users","onDelete":"restrict","required":false,"offboard":"reassign"}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

const CLI: Actor = Actor::Cli { uid: 0 };

/// TinyCld's roles and managers, the owner role `owner`, and the app schema.
fn settings() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
        .app_schema(APP)
}

fn demo() -> PackageName {
    PackageName::parse("demo").expect("a package name")
}

/// What the step of a test does.
#[derive(Clone)]
enum Outcome {
    Counts(OffboardCounts),
    Refuse(&'static str, &'static str),
    Fail(&'static str),
    /// The step inserts a note whose title has 70,000 bytes: over a `writes.maxChangeBytes` of 64 KiB.
    WriteBig,
}

/// A source with one Rust step of `demo` (the main phase): it keeps each input and gives `outcome`.
struct Scripted {
    seen: Arc<Mutex<Vec<OffboardInput>>>,
    outcome: Outcome,
}

impl OffboardSource for Scripted {
    fn plan(&self) -> Result<OffboardPlan, Busy> {
        let (seen, outcome) = (self.seen.clone(), self.outcome.clone());
        let access = Arc::new(PackageAccess::new(BTreeMap::from([(demo(), Peers::default())])));
        let scope = Arc::new(PackageScope { package: demo(), private_tables: BTreeSet::new(), access });
        let run = Box::new(move |tx: &mut ferrobase_data::OffboardTx<'_>, input: &OffboardInput| {
            seen.lock().expect("the steps").push(input.clone());
            match outcome {
                Outcome::WriteBig => {
                    let title = "x".repeat(70_000);
                    let big = row(&[("id", &ferrobase_data::test_id("big note")), ("title", &title)]);
                    tx.write(vec![Op::Insert { collection: collection("notes"), row: big }])?;
                    Ok(OffboardCounts::new())
                }
                Outcome::Counts(counts) => Ok(counts),
                Outcome::Refuse(code, message) => Err(OffboardError::Refused { code: code.into(), message: message.into() }),
                Outcome::Fail(cause) => Err(OffboardError::Failed(cause.into())),
            }
        });
        Ok(OffboardPlan { session: None, rust: vec![RustStep { package: demo(), phase: OffboardPhase::Main, scope, run }] })
    }
}

/// Sets a scripted source with `outcome` on the server; gives the inputs that the step saw.
fn script(auth: &TestAuth, outcome: Outcome) -> Arc<Mutex<Vec<OffboardInput>>> {
    let seen: Arc<Mutex<Vec<OffboardInput>>> = Arc::default();
    auth.auth().set_offboard(Arc::new(Scripted { seen: seen.clone(), outcome }));
    seen
}

fn closed_counts() -> OffboardCounts {
    BTreeMap::from([("closed".to_string(), 1)])
}

fn steps(seen: &Arc<Mutex<Vec<OffboardInput>>>) -> Vec<OffboardInput> {
    seen.lock().expect("the steps").clone()
}

fn collection(short: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{short}")).expect("a collection")
}

fn row(fields: &[(&str, &str)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), DataValue::Text((*value).to_string()))).collect()
}

/// The note `id` of `owner`.
fn note(auth: &TestAuth, id: &str, owner: &str) {
    let op = Op::Insert { collection: collection("notes"), row: row(&[("id", id), ("title", "a note"), ("owner", owner)]) };
    auth.database().system_write(vec![op], |_| Ok(())).expect("a note");
}

/// The member row `id` of `user`.
fn member(auth: &TestAuth, id: &str, user: &str) {
    let op = Op::Insert { collection: collection("members"), row: row(&[("id", id), ("user", user)]) };
    auth.database().system_write(vec![op], |_| Ok(())).expect("a member row");
}

fn owner_of(auth: &TestAuth, note: &str) -> String {
    let note = note.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT owner FROM demo_notes WHERE id = ?1", [note], |row| row.get(0)))
        .expect("a note")
}

fn is_deleted(auth: &TestAuth, id: &str) -> bool {
    let id = id.to_string();
    auth.database().auth_read(move |conn| conn.query_row("SELECT deleted FROM users WHERE id = ?1", [id], |row| row.get(0))).expect("a row")
}

/// The `user.deleted` events of `user`.
fn deleted_events(auth: &TestAuth, user: &str) -> Vec<ferrobase_auth::test_support::TestEvent> {
    auth.events().into_iter().filter(|event| event.event == "user.deleted" && event.user.as_deref() == Some(user)).collect()
}

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

fn keys(value: &Value) -> BTreeSet<String> {
    value.as_object().map_or_else(BTreeSet::new, |object| object.keys().cloned().collect())
}

/// R44 on `id` with the query `query` (with no `?` when empty) and the body `body` (none when `None`).
async fn r44(auth: &TestAuth, token: &str, id: &str, query: &str, body: Option<Value>) -> Reply {
    let path = if query.is_empty() { format!("/api/auth/admin/users/{id}") } else { format!("/api/auth/admin/users/{id}?{query}") };
    let bytes = body.map_or_else(Vec::new, |body| serde_json::to_vec(&body).expect("JSON"));
    auth.http().with_bearer(token).send("DELETE", &path, Some("application/json"), bytes).await
}

/// R57 with the query `query` and the body `body`.
async fn r57(auth: &TestAuth, token: &str, query: &str, body: Option<Value>) -> Reply {
    let path = if query.is_empty() { "/api/auth/me".to_string() } else { format!("/api/auth/me?{query}") };
    let bytes = body.map_or_else(Vec::new, |body| serde_json::to_vec(&body).expect("JSON"));
    auth.http().with_bearer(token).send("DELETE", &path, Some("application/json"), bytes).await
}

/// A superuser signed in just now (its proof is fresh), the leaver and the heir, and two notes of the leaver.
async fn fixture(auth: &TestAuth) -> (Signed, TestUser, TestUser) {
    let root = auth.make_superuser().await;
    let signed = auth.sign_in(&root).await;
    let (leaver, heir) = (auth.make_user("member").await, auth.make_user("member").await);
    note(auth, &ferrobase_data::test_id("note one"), &leaver.id);
    note(auth, &ferrobase_data::test_id("note two"), &leaver.id);
    (signed, leaver, heir)
}

/// D4, D5, C2: R44 with `transferTo` deletes the leaver, rewrites each declared field of its rows to the heir, runs the
/// step with the heir, and answers the counts. The event `user.deleted` has the detail `{email, transfer_to, options,
/// reassigned, packages}`, written in the delete.
#[tokio::test]
async fn transfer_reassigns_and_writes_the_event() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(closed_counts()));
    let (signed, leaver, heir) = fixture(&auth).await;
    let reply = r44(&auth, &signed.access_token, &leaver.id, &format!("transferTo={}", heir.id), None).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let answer = json!({"reassigned": {"demo/notes.owner": 2}, "packages": {"demo": {"closed": 1}}, "dryRun": false});
    assert_eq!(reply.json(), answer);
    assert!(is_deleted(&auth, &leaver.id));
    for name in ["note one", "note two"] {
        assert_eq!(owner_of(&auth, &ferrobase_data::test_id(name)), heir.id, "{name}");
    }
    let inputs = steps(&seen);
    assert_eq!(inputs.len(), 1, "one step");
    assert_eq!(inputs[0].user.id.as_str(), leaver.id);
    assert_eq!(inputs[0].user.email.as_deref(), Some(leaver.email.as_str()), "the leaver as it was");
    assert_eq!(inputs[0].to.as_ref().map(|to| to.id.as_str().to_string()), Some(heir.id.clone()));
    assert!(!inputs[0].self_delete && !inputs[0].dry_run);
    assert_eq!(
        inputs[0].actor.as_ref().map(|actor| actor.id.as_str().to_string()),
        Some(signed.body["user"]["id"].as_str().expect("id").to_string())
    );
    let events = deleted_events(&auth, &leaver.id);
    assert_eq!(events.len(), 1, "{events:?}");
    let detail = &events[0].detail;
    assert_eq!(keys(detail), ["email", "options", "packages", "reassigned", "transfer_to"].map(String::from).into_iter().collect());
    assert_eq!(detail["email"], leaver.email.as_str());
    assert_eq!(detail["transfer_to"], heir.id.as_str());
    assert_eq!(detail["reassigned"], json!({"demo/notes.owner": 2}));
    assert_eq!(detail["packages"], json!({"demo": {"closed": 1}}));
    assert_eq!(detail["options"], json!({}));
}

/// D1 Keep: with no `transferTo` the rows stay with the leaver; the step runs with no new owner.
#[tokio::test]
async fn keep_leaves_rows_and_runs_the_steps_with_no_target() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(OffboardCounts::new()));
    let (_, leaver, _) = fixture(&auth).await;
    let (service, id) = (auth.auth().clone(), leaver.id.clone());
    let answer = ferrobase_spawn::spawn_blocking(move || ops::user_delete_to(&service, &CLI, &id, &DeleteRequest::default()))
        .await
        .expect("the delete ends")
        .expect("the delete");
    assert_eq!(answer, ops::DeleteAnswer::default(), "no rewritten row and no count");
    assert!(is_deleted(&auth, &leaver.id));
    assert_eq!(owner_of(&auth, &ferrobase_data::test_id("note one")), leaver.id, "the rows stay");
    let inputs = steps(&seen);
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].to.is_none() && inputs[0].actor.is_none(), "no new owner, and the CLI has no user");
    let detail = &deleted_events(&auth, &leaver.id)[0].detail;
    assert_eq!((&detail["transfer_to"], &detail["reassigned"]), (&Value::Null, &json!({})));
}

/// D4: an unknown, a deleted or a disabled target, and the leaver itself, are each `transfer_target_invalid` (400):
/// no row changes, no step runs and no event is written.
#[tokio::test]
async fn a_bad_target_is_refused_before_any_write() {
    let auth = TestAuth::start(settings()).await;
    let (signed, leaver, _) = fixture(&auth).await;
    let gone = auth.make_user("member").await;
    let deleted = r44(&auth, &signed.access_token, &gone.id, "", None).await;
    assert_eq!(deleted.status, 200, "{deleted:?}");
    let disabled = auth.make_user_with(NewTestUser { disabled: true, ..NewTestUser::default() }).await;
    let seen = script(&auth, Outcome::Counts(closed_counts()));
    let mut answers = BTreeSet::new();
    let targets =
        [("unknown", ferrobase_data::test_id("nobody")), ("deleted", gone.id), ("disabled", disabled.id), ("self", leaver.id.clone())];
    for (what, target) in targets {
        let reply = r44(&auth, &signed.access_token, &leaver.id, &format!("transferTo={target}"), None).await;
        answers.insert((what, reply.status, code(&reply)));
    }
    let expected: BTreeSet<_> = answers.iter().map(|(what, _, _)| (*what, 400, "transfer_target_invalid".to_string())).collect();
    assert_eq!(answers, expected);
    // The socket op resolves an address first: an unknown one is refused the same way.
    let refused =
        auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": leaver.id, "transfer_to": "nobody@example.test"}})).await;
    assert_eq!(refused["error"]["code"], "transfer_target_invalid", "{refused}");
    assert!(!is_deleted(&auth, &leaver.id), "the leaver stays");
    assert_eq!(owner_of(&auth, &ferrobase_data::test_id("note one")), leaver.id);
    assert!(steps(&seen).is_empty(), "no step ran");
    assert!(deleted_events(&auth, &leaver.id).is_empty(), "no event");
}

/// D3: a step that refuses gives `offboard_refused` (409) with the detail `{package, reason, message}`; the reassign rolls
/// back, the user stays and no event is written.
#[tokio::test]
async fn a_refusal_is_409_with_its_detail() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Refuse("mail_target_guest", "the heir is a guest"));
    let (signed, leaver, heir) = fixture(&auth).await;
    let reply = r44(&auth, &signed.access_token, &leaver.id, &format!("transferTo={}", heir.id), None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (409, "offboard_refused"), "{reply:?}");
    assert_eq!(
        reply.json()["error"]["detail"],
        json!({"package": "demo", "reason": "mail_target_guest", "message": "the heir is a guest"})
    );
    assert_eq!(steps(&seen).len(), 1, "the step ran");
    assert!(!is_deleted(&auth, &leaver.id));
    assert_eq!(owner_of(&auth, &ferrobase_data::test_id("note one")), leaver.id, "the reassign rolled back");
    assert!(deleted_events(&auth, &leaver.id).is_empty());
}

/// D3: a step that fails gives `offboard_failed` (500) with the detail `{package}` and no text of the cause; the user
/// stays and no event is written.
#[tokio::test]
async fn a_failure_is_500_with_no_cause() {
    let auth = TestAuth::start(settings()).await;
    script(&auth, Outcome::Fail("the secret cause text"));
    let (signed, leaver, heir) = fixture(&auth).await;
    let reply = r44(&auth, &signed.access_token, &leaver.id, &format!("transferTo={}", heir.id), None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (500, "offboard_failed"), "{reply:?}");
    assert_eq!(reply.json()["error"]["detail"], json!({"package": "demo"}));
    assert!(!String::from_utf8_lossy(&reply.body).contains("secret cause"), "no cause: {reply:?}");
    let socket = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": leaver.id}})).await;
    assert_eq!(
        (&socket["error"]["code"], &socket["error"]["detail"]),
        (&json!("offboard_failed"), &json!({"package": "demo"})),
        "{socket}"
    );
    assert!(!socket.to_string().contains("secret cause"), "{socket}");
    assert!(!is_deleted(&auth, &leaver.id));
    assert_eq!(owner_of(&auth, &ferrobase_data::test_id("note one")), leaver.id);
    assert!(deleted_events(&auth, &leaver.id).is_empty());
}

/// Ruling 26 (G226): a step whose write goes over `writes.maxChangeBytes` gives `write_too_large` (413), as a too-large
/// delete itself, on R44 and on the socket op; the user stays and no event is written.
#[tokio::test]
async fn a_step_over_the_change_cap_is_413_write_too_large() {
    let auth = TestAuth::start(settings().max_change_bytes(65_536)).await;
    script(&auth, Outcome::WriteBig);
    let (signed, leaver, heir) = fixture(&auth).await;
    let reply = r44(&auth, &signed.access_token, &leaver.id, &format!("transferTo={}", heir.id), None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (413, "write_too_large"), "{reply:?}");
    let socket = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": leaver.id}})).await;
    assert_eq!(socket["error"]["code"], "write_too_large", "{socket}");
    assert!(!is_deleted(&auth, &leaver.id));
    assert_eq!(owner_of(&auth, &ferrobase_data::test_id("note one")), leaver.id);
    assert!(deleted_events(&auth, &leaver.id).is_empty());
}

/// The security checklist, races: A to B and B to A at once, with the first held after its reads. Exactly one passes;
/// the other finds its target deleted (`transfer_target_invalid`) or itself deleted (`not_found`).
#[tokio::test]
async fn two_deletes_that_name_each_other_pass_at_most_one() {
    let auth = TestAuth::start(settings()).await;
    let (a, b) = (auth.make_user("member").await, auth.make_user("member").await);
    let (reached, release) = auth.auth().hold_admin_write();
    let first = {
        let (service, a, b) = (auth.auth().clone(), a.id.clone(), b.id.clone());
        ferrobase_spawn::spawn_thread(move || {
            ops::user_delete_to(&service, &CLI, &a, &DeleteRequest { transfer_to: Some(b), ..DeleteRequest::default() })
        })
    };
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the first reached its write");
    let (service, a_id, b_id) = (auth.auth().clone(), a.id.clone(), b.id.clone());
    let second = ferrobase_spawn::spawn_blocking(move || {
        ops::user_delete_to(&service, &CLI, &b_id, &DeleteRequest { transfer_to: Some(a_id), ..DeleteRequest::default() })
    })
    .await
    .expect("the second ends");
    release.send(()).expect("the first waits");
    let first = ferrobase_spawn::spawn_blocking(move || first.join().expect("the first ends")).await.expect("the wait ends");
    let passed = [first.is_ok(), second.is_ok()].into_iter().filter(|ok| *ok).count();
    assert_eq!(passed, 1, "first {first:?}, second {second:?}");
    let refused = first.err().or(second.err()).expect("one refused");
    assert!(["transfer_target_invalid", "not_found"].contains(&refused.code), "{refused:?}");
    assert_eq!([is_deleted(&auth, &a.id), is_deleted(&auth, &b.id)].into_iter().filter(|gone| *gone).count(), 1, "one user deleted");
}

/// F7: an auth service with no offboard source refuses each delete with `offboard_unavailable` (503); nothing changes.
#[tokio::test]
async fn no_source_is_offboard_unavailable() {
    let auth = TestAuth::start(settings()).await;
    let (signed, leaver, _) = fixture(&auth).await;
    auth.auth().clear_offboard();
    let reply = r44(&auth, &signed.access_token, &leaver.id, "", None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (503, "offboard_unavailable"), "{reply:?}");
    let socket = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": leaver.id}})).await;
    assert_eq!(socket["error"]["code"], "offboard_unavailable", "{socket}");
    assert!(!is_deleted(&auth, &leaver.id));
    assert!(deleted_events(&auth, &leaver.id).is_empty());
    // The positive control: a source again, and the delete runs.
    script(&auth, Outcome::Counts(OffboardCounts::new()));
    assert_eq!(r44(&auth, &signed.access_token, &leaver.id, "", None).await.status, 200);
}

/// D4, C1, C5: the socket op takes `{user, transfer_to, options, dry_run}`, with each user as an id or an email, and
/// answers the counts.
#[tokio::test]
async fn the_socket_op_takes_transfer_to_options_and_dry_run() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(closed_counts()));
    let (_, leaver, heir) = fixture(&auth).await;
    let args = json!({"user": leaver.email, "transfer_to": heir.email, "options": {"keep": true}, "dry_run": true});
    let dry = auth.control(&json!({"v": 1, "op": "user.delete", "args": args})).await;
    assert_eq!(dry["result"], json!({"reassigned": {"demo/notes.owner": 2}, "packages": {"demo": {"closed": 1}}, "dryRun": true}), "{dry}");
    assert!(!is_deleted(&auth, &leaver.id), "the dry run changed nothing");
    let args = json!({"user": leaver.email, "transfer_to": heir.email, "options": {"keep": true}});
    let done = auth.control(&json!({"v": 1, "op": "user.delete", "args": args})).await;
    assert_eq!(done["result"]["dryRun"], false, "{done}");
    assert!(is_deleted(&auth, &leaver.id));
    assert_eq!(owner_of(&auth, &ferrobase_data::test_id("note one")), heir.id);
    let inputs = steps(&seen);
    assert_eq!(inputs.iter().map(|input| input.dry_run).collect::<Vec<_>>(), [true, false]);
    assert!(inputs.iter().all(|input| input.options.get("keep") == Some(&json!(true))), "{inputs:?}");
    let unknown = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": heir.id, "transferTo": leaver.id}})).await;
    assert_eq!(unknown["error"]["code"], "invalid_request", "an unknown argument: {unknown}");
}

/// D4: the query of R44 takes `transferTo` and `dryRun`, each at most one time, and no other key; the body takes
/// `options` only. Each other form is `invalid_request`, and nothing changes.
#[tokio::test]
async fn r44_query_takes_only_transfer_to() {
    let auth = TestAuth::start(settings()).await;
    let (signed, leaver, heir) = fixture(&auth).await;
    let cases = [
        ("another key", "user=x".to_string(), None),
        ("transferTo two times", format!("transferTo={0}&transferTo={0}", heir.id), None),
        ("dryRun that is no boolean", "dryRun=yes".to_string(), None),
        ("another key of the body", String::new(), Some(json!({"transferTo": heir.id}))),
        ("a body that is no object", String::new(), Some(json!(["a"]))),
    ];
    for (what, query, body) in cases {
        let reply = r44(&auth, &signed.access_token, &leaver.id, &query, body).await;
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_request"), "{what}: {reply:?}");
    }
    assert!(!is_deleted(&auth, &leaver.id));
    // An empty object is no option.
    assert_eq!(r44(&auth, &signed.access_token, &leaver.id, "", Some(json!({}))).await.status, 200);
}

/// C5: a dry run runs all of the delete and rolls it back: the answer has the counts, no row changes, no event is
/// written and no session ends.
#[tokio::test]
async fn dry_run_changes_nothing_and_answers_the_counts() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(closed_counts()));
    let (signed, leaver, heir) = fixture(&auth).await;
    let leaver_session = auth.sign_in(&leaver).await;
    let reply = r44(&auth, &signed.access_token, &leaver.id, &format!("transferTo={}&dryRun=true", heir.id), None).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.json(), json!({"reassigned": {"demo/notes.owner": 2}, "packages": {"demo": {"closed": 1}}, "dryRun": true}));
    assert!(steps(&seen).iter().all(|input| input.dry_run), "the step saw the dry run");
    assert!(!is_deleted(&auth, &leaver.id));
    assert_eq!(owner_of(&auth, &ferrobase_data::test_id("note one")), leaver.id);
    assert!(deleted_events(&auth, &leaver.id).is_empty());
    let me = auth.http().with_bearer(&leaver_session.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "the session of the leaver stays: {me:?}");
    // `dryRun=false` is a delete.
    let reply = r44(&auth, &signed.access_token, &leaver.id, "dryRun=false", None).await;
    assert_eq!((reply.status, &reply.json()["dryRun"]), (200, &json!(false)), "{reply:?}");
    assert!(is_deleted(&auth, &leaver.id));
}

/// C1: the options of the body reach the step and the event; core does not read them.
#[tokio::test]
async fn options_reach_the_steps_and_the_event() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(OffboardCounts::new()));
    let (signed, leaver, _) = fixture(&auth).await;
    let options = json!({"mail": {"keepAddresses": false}, "note": "left the company"});
    let reply = r44(&auth, &signed.access_token, &leaver.id, "", Some(json!({"options": options}))).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(Value::Object(steps(&seen)[0].options.clone()), options);
    assert_eq!(deleted_events(&auth, &leaver.id)[0].detail["options"], options);
}

/// C1: options of more than 4096 bytes of JSON, or options that are not an object, are `invalid_request`; 4096 bytes
/// pass.
#[tokio::test]
async fn options_over_4096_bytes_is_invalid_request() {
    let auth = TestAuth::start(settings()).await;
    let (signed, leaver, _) = fixture(&auth).await;
    // `{"a":"<text>"}` is 8 bytes and the text.
    let sized = |bytes: usize| json!({"a": "x".repeat(bytes - 8)});
    assert_eq!(serde_json::to_vec(&sized(4096)).expect("JSON").len(), 4096);
    for (what, options) in [("4097 bytes", sized(4097)), ("text", json!("keep")), ("a list", json!([1]))] {
        let reply = r44(&auth, &signed.access_token, &leaver.id, "", Some(json!({"options": options}))).await;
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_request"), "{what}: {reply:?}");
    }
    let socket = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": leaver.id, "options": sized(4097)}})).await;
    assert_eq!(socket["error"]["code"], "invalid_request", "{socket}");
    assert!(!is_deleted(&auth, &leaver.id));
    let reply = r44(&auth, &signed.access_token, &leaver.id, "", Some(json!({"options": sized(4096)}))).await;
    assert_eq!(reply.status, 200, "{reply:?}");
}

/// C3: a unique clash of the reassign is `conflict` (409) with the detail `{field, index, package}`; nothing changes.
#[tokio::test]
async fn a_reassign_conflict_names_field_index_package() {
    let auth = TestAuth::start(settings()).await;
    let (signed, leaver, heir) = fixture(&auth).await;
    member(&auth, &ferrobase_data::test_id("member one"), &leaver.id);
    member(&auth, &ferrobase_data::test_id("member two"), &heir.id);
    let reply = r44(&auth, &signed.access_token, &leaver.id, &format!("transferTo={}", heir.id), None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (409, "conflict"), "{reply:?}");
    assert_eq!(reply.json()["error"]["detail"], json!({"field": "demo/members.user", "index": "ix_demo_members:user", "package": "demo"}));
    assert!(!is_deleted(&auth, &leaver.id));
    assert_eq!(owner_of(&auth, &ferrobase_data::test_id("note one")), leaver.id, "the notes rolled back too");
}

/// The security checklist: a package actor still cannot delete a user, with or without a new owner (`not_allowed`).
#[tokio::test]
async fn a_package_actor_still_cannot_delete() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(OffboardCounts::new()));
    let (_, leaver, heir) = fixture(&auth).await;
    let package = Actor::Package { name: "fbtest".to_string() };
    for transfer_to in [None, Some(heir.id.clone())] {
        let (service, package, id) = (auth.auth().clone(), package.clone(), leaver.id.clone());
        let request = DeleteRequest { transfer_to, ..DeleteRequest::default() };
        let refused = ferrobase_spawn::spawn_blocking(move || ops::user_delete_to(&service, &package, &id, &request))
            .await
            .expect("the delete ends")
            .expect_err("refused");
        assert_eq!(refused.code, "not_allowed");
    }
    assert!(!is_deleted(&auth, &leaver.id) && steps(&seen).is_empty());
}

/// Spec 19.3 with the query: R44 with `transferTo` and an old proof is `reauth_required`, and nothing changes.
#[tokio::test]
async fn step_up_is_still_needed() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(OffboardCounts::new()));
    let (signed, leaver, heir) = fixture(&auth).await;
    auth.clock().advance(11 * MINUTE);
    let refreshed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    let token = refreshed.json()["accessToken"].as_str().expect("a token").to_string();
    let reply = r44(&auth, &token, &leaver.id, &format!("transferTo={}&dryRun=true", heir.id), None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "reauth_required"), "{reply:?}");
    assert!(!is_deleted(&auth, &leaver.id) && steps(&seen).is_empty());
}

/// C4: server code deletes as the user of its route. No user, a user at the target's role, and the own row (also of a
/// superuser) are `not_allowed`; a manager above the target passes, and the event names the manager and the package (`via`).
#[tokio::test]
async fn server_delete_needs_a_caller_with_rights() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(OffboardCounts::new()));
    let (owner, admin, target) = (auth.make_user("owner").await, auth.make_user("admin").await, auth.make_user("admin").await);
    let member = auth.make_user("member").await;
    // Two superusers: `manage::allow` passes a superuser on any row, so only the own-row guard refuses a superuser's
    // delete of the own account (C6 needs the step-up of R57 for it). The second keeps `last_superuser` out of the way.
    let (root, _second_root) = (auth.make_superuser().await, auth.make_superuser().await);
    let mut callers = BTreeMap::new();
    for test_user in [&owner, &admin, &member, &root] {
        let signed = auth.sign_in(test_user).await;
        let caller = Caller { user: UserId::from(test_user.id.clone()), session: signed.session, kind: SessionKind::User, scopes: None };
        callers.insert(test_user.id.clone(), caller);
    }
    let user = |test_user: &TestUser| callers[&test_user.id].clone();
    let delete = |caller: Option<Caller>, id: String| {
        let service = auth.auth().clone();
        ferrobase_spawn::spawn_blocking(move || {
            ops::user_delete_as_server(&service, caller.as_ref(), "fbtest", &id, &DeleteRequest::default())
        })
    };
    // The owner as an API token, as an impersonation session, and with the session of an impersonation of the owner
    // that claims the kind `user`: the write reads the kind from the session row, not from the caller value.
    let token = Caller { scopes: Some(Scopes { read: true, write: true, admin: false }), ..user(&owner) };
    let impersonation = auth.impersonation_session(&owner, &root).await;
    let impersonating = Caller { kind: SessionKind::Impersonation, session: impersonation.session.clone(), ..user(&owner) };
    let claimed = Caller { session: impersonation.session, ..user(&owner) };
    let cases = [
        ("no user", None, target.id.clone()),
        ("a user at the target's role", Some(user(&admin)), target.id.clone()),
        ("a member", Some(user(&member)), target.id.clone()),
        ("the own row", Some(user(&owner)), owner.id.clone()),
        ("the own row of a superuser", Some(user(&root)), root.id.clone()),
        ("an API token of a manager", Some(token), target.id.clone()),
        ("an impersonation session of a manager", Some(impersonating), target.id.clone()),
        ("an impersonation session that claims the kind user", Some(claimed), target.id.clone()),
        ("a caller with no session row", Some(Caller { session: String::new(), ..user(&owner) }), target.id.clone()),
    ];
    for (what, caller, id) in cases {
        let refused = delete(caller, id).await.expect("the delete ends").expect_err(what);
        assert_eq!(refused.code, "not_allowed", "{what}: {refused:?}");
    }
    assert!(!is_deleted(&auth, &target.id) && !is_deleted(&auth, &root.id) && steps(&seen).is_empty(), "nothing ran");
    delete(Some(user(&owner)), target.id.clone()).await.expect("the delete ends").expect("a manager above the target");
    assert!(is_deleted(&auth, &target.id));
    let inputs = steps(&seen);
    assert_eq!(
        inputs[0].actor.as_ref().map(|actor| (actor.id.as_str().to_string(), actor.session.kind.as_str())),
        Some((owner.id.clone(), "server"))
    );
    let event = &deleted_events(&auth, &target.id)[0];
    assert_eq!((event.actor.as_deref(), &event.detail["via"]), (Some(owner.id.as_str()), &json!("fbtest")), "{event:?}");
    assert_eq!(event.session, None);
}

/// The server-code delete checks the rights of the route user before it asks for a plan: with no offboard source, a
/// member and a user at the target's role are still `not_allowed`, and only a manager above the target gets as far as
/// the plan (`offboard_unavailable`).
#[tokio::test]
async fn server_delete_checks_the_rights_before_the_plan() {
    let auth = TestAuth::start(settings()).await;
    let (owner, admin, target) = (auth.make_user("owner").await, auth.make_user("admin").await, auth.make_user("admin").await);
    let member = auth.make_user("member").await;
    auth.auth().clear_offboard();
    let (auth, target_id) = (&auth, target.id.clone());
    let delete = move |test_user: TestUser| {
        let (service, id) = (auth.auth().clone(), target_id.clone());
        async move {
            let signed = auth.sign_in(&test_user).await;
            let caller =
                Caller { user: UserId::from(test_user.id.clone()), session: signed.session, kind: SessionKind::User, scopes: None };
            ferrobase_spawn::spawn_blocking(move || {
                ops::user_delete_as_server(&service, Some(&caller), "fbtest", &id, &DeleteRequest::default())
            })
            .await
            .expect("the delete ends")
            .expect_err("no plan")
            .code
        }
    };
    assert_eq!(delete(member).await, "not_allowed", "a member");
    assert_eq!(delete(admin).await, "not_allowed", "a user at the target's role");
    assert_eq!(delete(owner).await, "offboard_unavailable", "the positive control: a manager above the target");
    assert!(!is_deleted(auth, &target.id));
}

/// A member signed in just now, with a note.
async fn self_fixture(auth: &TestAuth) -> (TestUser, Signed) {
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    note(auth, &ferrobase_data::test_id("own note"), &user.id);
    (user, signed)
}

/// C6: R57 needs a proof of the last minutes: an old one is `reauth_required` and changes nothing; after R8 it passes.
#[tokio::test]
async fn self_delete_needs_step_up() {
    let auth = TestAuth::start(settings()).await;
    let (user, signed) = self_fixture(&auth).await;
    auth.clock().advance(11 * MINUTE);
    let refreshed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    let token = refreshed.json()["accessToken"].as_str().expect("a token").to_string();
    let reply = r57(&auth, &token, "", None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "reauth_required"), "{reply:?}");
    assert!(!is_deleted(&auth, &user.id));
    let proof = auth.http().with_bearer(&token).post("/api/auth/reauth", &json!({"password": user.password})).await;
    assert_eq!(proof.status, 200, "{proof:?}");
    let reply = r57(&auth, &token, "", None).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert!(is_deleted(&auth, &user.id));
    let me = auth.http().with_bearer(&token).get("/api/auth/me").await;
    assert_eq!((me.status, code(&me).as_str()), (401, "session_ended"), "the session ended: {me:?}");
}

/// C6: a self-delete keeps the rows: `transferTo` is `invalid_request` on R57 and in the op.
#[tokio::test]
async fn self_delete_refuses_transfer_to() {
    let auth = TestAuth::start(settings()).await;
    let (user, signed) = self_fixture(&auth).await;
    let heir = auth.make_user("member").await;
    let reply = r57(&auth, &signed.access_token, &format!("transferTo={}", heir.id), None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_request"), "{reply:?}");
    let caller = Caller { user: UserId::from(user.id.clone()), session: signed.session.clone(), kind: SessionKind::User, scopes: None };
    let (service, request) = (auth.auth().clone(), DeleteRequest { transfer_to: Some(heir.id.clone()), ..DeleteRequest::default() });
    let refused = ferrobase_spawn::spawn_blocking(move || ops::account_delete(&service, &caller, &request, &Default::default()))
        .await
        .expect("the delete ends")
        .expect_err("refused");
    assert_eq!(refused.code, "invalid_request");
    assert!(!is_deleted(&auth, &user.id));
}

/// C6: an impersonation session and an API token cannot delete the account (`not_allowed`).
#[tokio::test]
async fn impersonation_and_api_token_cannot_self_delete() {
    let auth = TestAuth::start(settings()).await;
    let (user, signed) = self_fixture(&auth).await;
    let root = auth.make_superuser().await;
    let root_token = auth.sign_in(&root).await.access_token;
    let started = auth.http().with_bearer(&root_token).post("/api/auth/impersonate", &json!({"user": user.id})).await;
    assert_eq!(started.status, 200, "{started:?}");
    let impersonation = started.json()["accessToken"].as_str().expect("a token").to_string();
    let made = auth
        .http()
        .with_bearer(&signed.access_token)
        .post("/api/auth/tokens", &json!({"name": "a script", "scopes": ["read", "write"], "expiresInDays": 30}))
        .await;
    assert_eq!(made.status, 200, "{made:?}");
    let api_token = made.json()["token"].as_str().expect("a token").to_string();
    for (what, token) in [("impersonation", impersonation), ("an API token", api_token)] {
        let reply = r57(&auth, &token, "", None).await;
        assert_eq!((reply.status, code(&reply).as_str()), (403, "not_allowed"), "{what}: {reply:?}");
    }
    assert!(!is_deleted(&auth, &user.id));
    // The op refuses the kinds too.
    for kind in [SessionKind::Impersonation, SessionKind::ApiToken] {
        let caller = Caller { user: UserId::from(user.id.clone()), session: signed.session.clone(), kind, scopes: None };
        let service = auth.auth().clone();
        let refused =
            ferrobase_spawn::spawn_blocking(move || ops::account_delete(&service, &caller, &DeleteRequest::default(), &Default::default()))
                .await
                .expect("the delete ends")
                .expect_err("refused");
        assert_eq!(refused.code, "not_allowed", "{kind:?}");
    }
    assert_eq!(r57(&auth, &signed.access_token, "", None).await.status, 200, "the positive control: the own session");
}

/// C6: the one owner cannot delete the own account (`last_owner`, 409); with a second owner it can.
#[tokio::test]
async fn the_last_owner_cannot_self_delete() {
    let auth = TestAuth::start(settings()).await;
    let owner = auth.make_user("owner").await;
    let signed = auth.sign_in(&owner).await;
    let reply = r57(&auth, &signed.access_token, "", None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (409, "last_owner"), "{reply:?}");
    assert!(!is_deleted(&auth, &owner.id));
    auth.make_user("owner").await;
    assert_eq!(r57(&auth, &signed.access_token, "", None).await.status, 200);
}

/// C6: the one superuser cannot delete the own account (`last_superuser`, 409); with a second superuser it can.
#[tokio::test]
async fn the_last_superuser_cannot_self_delete() {
    let auth = TestAuth::start(settings()).await;
    let root = auth.make_superuser().await;
    let signed = auth.sign_in(&root).await;
    let reply = r57(&auth, &signed.access_token, "", None).await;
    assert_eq!((reply.status, code(&reply).as_str()), (409, "last_superuser"), "{reply:?}");
    assert!(!is_deleted(&auth, &root.id));
    auth.make_superuser().await;
    assert_eq!(r57(&auth, &signed.access_token, "", None).await.status, 200);
}

/// C6: a self-delete runs the steps with `self_delete` true, no new owner and the user as the actor; the rows stay, and
/// the event has `self: true`.
#[tokio::test]
async fn self_delete_runs_the_steps_with_self_true() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(closed_counts()));
    let (user, signed) = self_fixture(&auth).await;
    let reply = r57(&auth, &signed.access_token, "", Some(json!({"options": {"why": "moving on"}}))).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.json(), json!({"reassigned": {}, "packages": {"demo": {"closed": 1}}, "dryRun": false}));
    let inputs = steps(&seen);
    assert!(inputs[0].self_delete && inputs[0].to.is_none());
    assert_eq!(
        inputs[0].actor.as_ref().map(|actor| (actor.id.as_str().to_string(), actor.session.kind.as_str())),
        Some((user.id.clone(), "user"))
    );
    assert_eq!(inputs[0].options.get("why"), Some(&json!("moving on")));
    assert_eq!(owner_of(&auth, &ferrobase_data::test_id("own note")), user.id, "the rows stay");
    let event = &deleted_events(&auth, &user.id)[0];
    assert_eq!((event.actor.as_deref(), &event.detail["self"]), (Some(user.id.as_str()), &json!(true)), "{event:?}");
    assert_eq!(event.session.as_deref(), Some(signed.session.as_str()));
}

/// C6: a self-delete dry run answers the counts and changes nothing: the user, the session and the rows stay.
#[tokio::test]
async fn self_delete_dry_run_changes_nothing() {
    let auth = TestAuth::start(settings()).await;
    let seen = script(&auth, Outcome::Counts(closed_counts()));
    let (user, signed) = self_fixture(&auth).await;
    let reply = r57(&auth, &signed.access_token, "dryRun=true", None).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.json(), json!({"reassigned": {}, "packages": {"demo": {"closed": 1}}, "dryRun": true}));
    assert!(steps(&seen)[0].dry_run);
    assert!(!is_deleted(&auth, &user.id));
    assert!(deleted_events(&auth, &user.id).is_empty());
    assert_eq!(auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await.status, 200, "the session stays");
}

/// C6: the self-delete of server code needs the user of its route and the fresh proof of that session.
#[tokio::test]
async fn server_self_delete_needs_a_caller_with_a_fresh_proof() {
    let auth = TestAuth::start(settings()).await;
    let (user, signed) = self_fixture(&auth).await;
    let caller = Caller { user: UserId::from(user.id.clone()), session: signed.session.clone(), kind: SessionKind::User, scopes: None };
    let remove = |caller: Option<Caller>| {
        let service = auth.auth().clone();
        ferrobase_spawn::spawn_blocking(move || {
            ops::account_delete_as_server(&service, caller.as_ref(), "fbtest", &DeleteRequest::default())
        })
    };
    let refused = remove(None).await.expect("the delete ends").expect_err("no user");
    assert_eq!(refused.code, "not_allowed");
    let token = Caller { scopes: Some(Scopes { read: true, write: true, admin: false }), ..caller.clone() };
    let root = auth.make_superuser().await;
    let impersonation = auth.impersonation_session(&user, &root).await;
    let impersonating = Caller { kind: SessionKind::Impersonation, session: impersonation.session.clone(), ..caller.clone() };
    // The kind of the caller value says user, but the session row is an impersonation row with a fresh proof: the write
    // reads the kind from the row and refuses it.
    let claims_user = Caller { session: impersonation.session, ..caller.clone() };
    for (what, refused_caller) in [
        ("an API token", token),
        ("an impersonation session", impersonating),
        ("an impersonation session that claims the kind user", claims_user),
    ] {
        let refused = remove(Some(refused_caller)).await.expect("the delete ends").expect_err(what);
        assert_eq!(refused.code, "not_allowed", "{what}: {refused:?}");
    }
    assert!(!is_deleted(&auth, &user.id));
    auth.clock().advance(11 * MINUTE);
    let refused = remove(Some(caller.clone())).await.expect("the delete ends").expect_err("an old proof");
    assert_eq!(refused.code, "reauth_required");
    assert!(!is_deleted(&auth, &user.id));
    let fresh = auth.sign_in(&user).await;
    let caller = Caller { session: fresh.session, ..caller };
    remove(Some(caller)).await.expect("the delete ends").expect("a fresh proof");
    let event = &deleted_events(&auth, &user.id)[0];
    assert_eq!((&event.detail["self"], &event.detail["via"]), (&json!(true), &json!("fbtest")), "{event:?}");
}

/// The purge of the seeds: a relation of `onDelete` restrict that holds the deleted user (its notes, kept by D1 Keep)
/// makes the purge `user_referenced` (409) with the detail `{id}`, and the user stays deleted. The twin: after the notes
/// go, the purge passes.
#[tokio::test]
async fn purge_of_a_user_that_a_restrict_relation_holds_is_user_referenced() {
    let auth = TestAuth::start(settings()).await;
    script(&auth, Outcome::Counts(OffboardCounts::new()));
    let (_, leaver, _) = fixture(&auth).await;
    let (service, id) = (auth.auth().clone(), leaver.id.clone());
    ferrobase_spawn::spawn_blocking(move || ops::user_delete_to(&service, &CLI, &id, &DeleteRequest::default()))
        .await
        .expect("the delete ends")
        .expect("the delete");
    let error = ops::user_purge(auth.auth(), &leaver.id).expect_err("the notes hold the user");
    assert_eq!((error.code, error.status), ("user_referenced", 409), "{error:?}");
    assert!(error.message.contains("onDelete restrict") && !error.message.contains("sessions"), "{}", error.message);
    assert_eq!(error.detail.as_deref(), Some(&json!({"id": leaver.id})));
    assert!(is_deleted(&auth, &leaver.id), "the user stays deleted");
    let notes =
        ["note one", "note two"].map(|name| Op::Delete { collection: collection("notes"), id: ferrobase_data::test_id(name).into() });
    auth.database().system_write(notes.to_vec(), |_| Ok(())).expect("the notes go");
    assert_eq!(ops::user_purge(auth.auth(), &leaver.id).map_err(|error| error.code), Ok(()));
}
