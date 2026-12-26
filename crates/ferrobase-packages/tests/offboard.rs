//! The offboard steps of the Rust packages (plan offboard, Task 4; D3, F5, F11 and rulings C2, C3, C5, C6): the default
//! steps, the context of a step, the scope of its writes, and the steps of the started packages only. The deletes run
//! on a test auth server whose offboard source gives `rust_offboard_steps` of the test packages.
//!
//! Test rules: no sleep, no poll, no time bound but `HANG_GUARD` on each delete (a step that called back to the writer
//! would wait for itself), no random input. A refused delete changes nothing.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_auth::{
    AuthError, Caller,
    ops::{self, DeleteAnswer, DeleteRequest},
    test_support::{SettingsPatch, TestAuth, TestUser},
};
use ferrobase_data::{
    Busy, CollectionName, OffboardCounts, OffboardError, OffboardPhase, OffboardPlan, OffboardSource, Op, PackageAccess, PackageName,
    Peers, Row, UserId, Value as DataValue, package_scope::PackageScope, test_id,
};
use ferrobase_packages::offboard::{OffboardContext, rust_offboard_steps};
use ferrobase_packages::rust::{CapabilitiesDecl, PackageDecl};
use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture, PackageHandle, RustPackage, RustPackages};
use ferrobase_sync::auth::SessionKind;
use serde_json::json;

/// The longest wait for one delete: a step that calls back to the writer would wait forever.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The schema of the package `demo`: one collection `notes`.
const APP: &str = r#"{"formatVersion":7,"collections":{
"notes":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

/// TinyCld's roles and managers, and the schema of `demo`.
fn settings() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
        .app_schema(APP)
}

const QUIET_DECL: PackageDecl = PackageDecl {
    name: "quiet",
    version: "1.0.0",
    crate_name: "quiet-crate",
    description: "A package with no offboard step",
    peer_versions: &[],
    schema: None,
    migrations: &[],
    private_tables: &[],
    registries: &[],
    config: &[],
    secrets: &[],
    required: &[],
    listeners: &[],
    top_level_paths: &[],
    exact_paths: &[],
    capabilities: CapabilitiesDecl { fetch: &[], sql: false },
    has_seed: false,
    client: None,
    wrapped_tables: &[],
    audit: &[],
};

const DEMO_DECL: PackageDecl = PackageDecl { name: "demo", crate_name: "demo-crate", description: "A recorder", ..QUIET_DECL };

const ALPHA_DECL: PackageDecl = PackageDecl { name: "alpha", crate_name: "alpha-crate", description: "An intruder", ..QUIET_DECL };

fn empty_router() -> axum::Router {
    axum::Router::new()
}

fn no_service() -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
    Box::pin(async { Ok(PackageHandle::none()) })
}

/// A package with the default offboard steps.
struct Quiet;

impl RustPackage for Quiet {
    fn decl(&self) -> &'static PackageDecl {
        &QUIET_DECL
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
        empty_router()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        no_service()
    }
}

/// What a step of the recorder saw.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    phase: OffboardPhase,
    package: String,
    user: String,
    to: Option<String>,
    actor: Option<String>,
    options: serde_json::Map<String, serde_json::Value>,
    dry_run: bool,
    self_delete: bool,
}

/// The package `demo`: each step keeps what it saw; the main step writes the note `offboarded` of its own collection.
/// Each step gives one count.
#[derive(Default)]
struct Recorder {
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Recorder {
    fn keep(&self, phase: OffboardPhase, cx: &OffboardContext<'_, '_>) {
        self.seen.lock().expect("the steps").push(Seen {
            phase,
            package: cx.package().to_string(),
            user: cx.user().id.as_str().to_string(),
            to: cx.to().map(|to| to.id.as_str().to_string()),
            actor: cx.actor().map(|actor| actor.id.as_str().to_string()),
            options: cx.options().clone(),
            dry_run: cx.dry_run(),
            self_delete: cx.self_delete(),
        });
    }
}

impl RustPackage for Recorder {
    fn decl(&self) -> &'static PackageDecl {
        &DEMO_DECL
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
        empty_router()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        no_service()
    }

    fn offboard_before(&self, cx: &mut OffboardContext<'_, '_>) -> Result<OffboardCounts, OffboardError> {
        self.keep(OffboardPhase::Before, cx);
        Ok(BTreeMap::from([("before".to_string(), 1)]))
    }

    fn offboard(&self, cx: &mut OffboardContext<'_, '_>) -> Result<OffboardCounts, OffboardError> {
        self.keep(OffboardPhase::Main, cx);
        cx.write(vec![note_insert()])?;
        Ok(BTreeMap::from([("main".to_string(), 1)]))
    }
}

/// The package `alpha`: its main step writes a note of `demo`, which it cannot address.
struct Intruder;

impl RustPackage for Intruder {
    fn decl(&self) -> &'static PackageDecl {
        &ALPHA_DECL
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
        empty_router()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        no_service()
    }

    fn offboard(&self, cx: &mut OffboardContext<'_, '_>) -> Result<OffboardCounts, OffboardError> {
        cx.write(vec![note_insert()])?;
        Ok(OffboardCounts::new())
    }
}

fn name(text: &str) -> PackageName {
    PackageName::parse(text).expect("a package name")
}

/// The insert of the note `offboarded` of `demo/notes`.
fn note_insert() -> Op {
    let collection = CollectionName::parse("demo/notes").expect("a collection");
    let row: Row = [("id", test_id("offboarded")), ("title", "offboarded".to_string())]
        .into_iter()
        .map(|(field, value)| (field.to_string(), DataValue::Text(value)))
        .collect();
    Op::Insert { collection, row }
}

/// The scopes of `started`: each package addresses its own collections only.
fn scopes(started: &[&str]) -> BTreeMap<PackageName, Arc<PackageScope>> {
    let installed = ["alpha", "demo", "quiet"].map(|package| (name(package), Peers::default()));
    let access = Arc::new(PackageAccess::new(BTreeMap::from(installed)));
    started
        .iter()
        .map(|package| {
            let scope = PackageScope { package: name(package), private_tables: BTreeSet::new(), access: access.clone() };
            (name(package), Arc::new(scope))
        })
        .collect()
}

/// The offboard source of the test server: the steps of the started packages.
struct Started {
    packages: RustPackages,
    started: BTreeMap<PackageName, Arc<PackageScope>>,
}

impl OffboardSource for Started {
    fn plan(&self) -> Result<OffboardPlan, Busy> {
        Ok(OffboardPlan { session: None, rust: rust_offboard_steps(&self.packages, &self.started) })
    }
}

/// Sets the steps of `packages`, of which `started` started, on the server.
fn use_steps(auth: &TestAuth, packages: Vec<Arc<dyn RustPackage>>, started: &[&str]) {
    let packages = RustPackages::new(packages).expect("the packages");
    auth.auth().set_offboard(Arc::new(Started { packages, started: scopes(started) }));
}

/// The delete of `leaver` by the server code of `demo`, as the route user `actor`.
async fn delete(auth: &TestAuth, actor: &TestUser, leaver: &TestUser, request: DeleteRequest) -> Result<DeleteAnswer, AuthError> {
    let session = auth.sign_in(actor).await.session;
    let actor = Caller { user: UserId::from(actor.id.clone()), session, kind: SessionKind::User, scopes: None };
    let (service, leaver) = (auth.auth().clone(), leaver.id.clone());
    let run = ferrobase_spawn::spawn_blocking(move || ops::user_delete_as_server(&service, Some(&actor), "demo", &leaver, &request));
    tokio::time::timeout(HANG_GUARD, run).await.expect("the delete did not hang").expect("the delete ends")
}

fn is_deleted(auth: &TestAuth, id: &str) -> bool {
    let id = id.to_string();
    auth.database().auth_read(move |conn| conn.query_row("SELECT deleted FROM users WHERE id = ?1", [id], |row| row.get(0))).expect("a row")
}

fn notes(auth: &TestAuth) -> i64 {
    auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM demo_notes", [], |row| row.get(0))).expect("a count")
}

/// D3: a package with no `offboard` gives one step for each phase; each passes and writes nothing, and the delete
/// answers no count.
#[tokio::test]
async fn the_default_offboard_does_nothing() {
    let steps = rust_offboard_steps(&RustPackages::new(vec![Arc::new(Quiet)]).expect("the packages"), &scopes(&["quiet"]));
    let phases: BTreeSet<(String, OffboardPhase)> = steps.iter().map(|step| (step.package.to_string(), step.phase)).collect();
    let quiet = |phase| ("quiet".to_string(), phase);
    assert_eq!(phases, BTreeSet::from([quiet(OffboardPhase::Before), quiet(OffboardPhase::Main)]));

    let auth = TestAuth::start(settings()).await;
    use_steps(&auth, vec![Arc::new(Quiet)], &["quiet"]);
    let (owner, leaver) = (auth.make_user("owner").await, auth.make_user("member").await);
    let answer = delete(&auth, &owner, &leaver, DeleteRequest::default()).await.expect("the delete");
    assert_eq!(answer, DeleteAnswer::default(), "no count");
    assert!(is_deleted(&auth, &leaver.id));
    assert_eq!(notes(&auth), 0, "no write");
}

/// D3, C1, C2, C3, C5: each step of a package gets the leaver, the new owner, the actor, the options and the marks; the
/// `before` step runs before the main step; the counts of both reach the answer; the main step writes its own
/// collection. A dry run runs the same steps with the dry-run mark and keeps nothing.
#[tokio::test]
async fn a_package_offboard_gets_the_leaver_and_the_target() {
    let auth = TestAuth::start(settings()).await;
    let recorder = Arc::new(Recorder::default());
    let seen = recorder.seen.clone();
    use_steps(&auth, vec![recorder], &["demo"]);
    let owner = auth.make_user("owner").await;
    let (leaver, heir) = (auth.make_user("member").await, auth.make_user("member").await);
    let options = json!({"keep": "drafts"}).as_object().cloned().expect("an object");
    let request = |dry_run| DeleteRequest { transfer_to: Some(heir.id.clone()), options: options.clone(), dry_run };
    let counts = BTreeMap::from([("demo".to_string(), BTreeMap::from([("before".to_string(), 1), ("main".to_string(), 1)]))]);
    let expected = |phase, dry_run| Seen {
        phase,
        package: "demo".to_string(),
        user: leaver.id.clone(),
        to: Some(heir.id.clone()),
        actor: Some(owner.id.clone()),
        options: options.clone(),
        dry_run,
        self_delete: false,
    };

    let dry = delete(&auth, &owner, &leaver, request(true)).await.expect("the dry run");
    assert_eq!(dry, DeleteAnswer { reassigned: BTreeMap::new(), packages: counts.clone(), dry_run: true });
    let steps = std::mem::take(&mut *seen.lock().expect("the steps"));
    assert_eq!(steps, [expected(OffboardPhase::Before, true), expected(OffboardPhase::Main, true)]);
    assert!(!is_deleted(&auth, &leaver.id) && notes(&auth) == 0, "the dry run keeps nothing");

    let answer = delete(&auth, &owner, &leaver, request(false)).await.expect("the delete");
    assert_eq!(answer, DeleteAnswer { reassigned: BTreeMap::new(), packages: counts, dry_run: false });
    let steps = seen.lock().expect("the steps").clone();
    assert_eq!(steps, [expected(OffboardPhase::Before, false), expected(OffboardPhase::Main, false)]);
    assert!(is_deleted(&auth, &leaver.id));
    assert_eq!(notes(&auth), 1, "the main step wrote its own collection");
}

/// The security checklist: a step writes only the collections that its package can address. `alpha` writes a note of
/// `demo`: the delete fails with `offboard_failed` and changes nothing. The twin is the write of `demo` itself in
/// `a_package_offboard_gets_the_leaver_and_the_target`.
#[tokio::test]
async fn a_package_writes_only_in_its_scope() {
    let auth = TestAuth::start(settings()).await;
    use_steps(&auth, vec![Arc::new(Intruder)], &["alpha"]);
    let (owner, leaver) = (auth.make_user("owner").await, auth.make_user("member").await);
    let refused = delete(&auth, &owner, &leaver, DeleteRequest::default()).await.expect_err("a write out of scope");
    assert_eq!(refused.code, "offboard_failed", "{refused:?}");
    assert!(!is_deleted(&auth, &leaver.id));
    assert_eq!(notes(&auth), 0, "no write");
}

/// F11: `rust_offboard_steps` gives steps only for the packages that started; `quiet` is in the binary but did not
/// start (inactive, failed or stopped).
#[test]
fn steps_are_only_for_started_packages() {
    let packages = RustPackages::new(vec![Arc::new(Quiet), Arc::new(Recorder::default())]).expect("the packages");
    let steps = rust_offboard_steps(&packages, &scopes(&["demo"]));
    let phases: BTreeSet<(String, OffboardPhase)> = steps.iter().map(|step| (step.package.to_string(), step.phase)).collect();
    let demo = |phase| ("demo".to_string(), phase);
    assert_eq!(phases, BTreeSet::from([demo(OffboardPhase::Before), demo(OffboardPhase::Main)]));
    assert!(rust_offboard_steps(&packages, &BTreeMap::new()).is_empty(), "no package started");
}
