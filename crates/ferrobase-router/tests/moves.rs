//! The moves of an org between shards, part 1 (plan 9-3, Task 9a: rulings 24-27; V1-V4, V9-V11).
//!
//! The tests run `Placement` and `Lifecycle` in the test's process over `Privileged::Direct`, on a `TestClock`. Each
//! shard is a fake `ferrobase` (a shell script that writes the ready line and lives); after its ready line the hook of
//! `Shards::on_ready` binds a `FakeShard` on its sockets. Each fake writes its steps into one journal that all the
//! fakes share, so a test reads the order of the steps across the shards. Each open that a fake gets checks that no
//! other fake of a shard that still runs holds the org (checklist 2): a breach is recorded in `violations`.
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes. Sets are compared as sets.
use std::{
    collections::{BTreeSet, VecDeque},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use ferrobase_data::Clock as _;
use ferrobase_router::{
    admin::{Admin, AdminOp},
    builds::{Builds, build_stamp},
    lifecycle::{DRAIN, DrainOutcome, END_WAIT, GetError, LifeEvent, Lifecycle, MoveError, MoveOutcome, OrgRequest, RouteState, Target},
    org_files::OrgFiles,
    place::Placement,
    privileged::{Direct, Privileged, sha256_file},
    root::Root,
    settings::{PrivMode, RouterSettings},
    store::{NewOrg, OrgStatus, Store},
    supervise::{ShardHandle, Shards, client::CALL_LIMIT},
    test_support::{FakeShard, OpenCheck},
};
use ferrobase_shard_protocol::{CLOSE_PATH, OPEN_PATH, OpenBody, SNAPSHOT_PATH};
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use ferrobase_testlog::Capturing;
use tokio::sync::{Semaphore, broadcast, watch};

use crate::common::{fake_bin, private_dir, unlock_tree};

/// The hash of the binary in the shard key of the tests.
const BINARY: [u8; 32] = [7; 32];

/// The build id that the fake `ferrobase build` writes.
const FAKE_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The fake `ferrobase`: `shard` writes the ready line that names the three socket paths of its arguments and lives;
/// `build` writes a small build into `--out`.
const FAKE: &str = r#"if [ "$1" = shard ]; then
    printf '{"event":"ready","configSocket":"%s","httpSocket":"%s","listenSocket":"%s"}\n' "$3" "$5" "$7"
    exec sleep 300
fi
out=
while [ $# -gt 0 ]; do
    case "$1" in --out) out=$2; shift ;; esac
    shift
done
mkdir "$out"
printf '{"buildId":"FAKE_ID","formatVersion":1,"inputs":{"app":"one"}}' > "$out/build.json"
echo client > "$out/app.js"
echo '{"ok":true}'"#;

/// The value of the operator env file: no log line of a move may hold it.
const SECRET: &str = "operator-secret-7f3a";

/// The `error` lines of `capture`, with the text of the message and of each field.
fn error_lines(capture: &Capturing) -> Vec<String> {
    capture
        .all()
        .into_iter()
        .filter(|event| event.level == tracing::Level::ERROR)
        .map(|event| {
            let fields: Vec<String> = event.fields.iter().map(|(name, value)| format!("{name}={value}")).collect();
            format!("{} {}", event.message, fields.join(" "))
        })
        .collect()
}

/// Checks the `error` lines of `capture`: the move wrote one line, which holds `part`; each other line is the line of
/// one of `failed_opens` failed opens (the open path writes one each); no line names a secret.
fn move_error_line(capture: &Capturing, part: &str, failed_opens: usize) {
    let lines = error_lines(capture);
    let (moves, others): (Vec<&String>, Vec<&String>) = lines.iter().partition(|line| line.contains(part));
    assert_eq!(moves.len(), 1, "the move wrote one error line that says {part:?}: {lines:?}");
    assert_eq!(others.len(), failed_opens, "the other error lines: {lines:?}");
    assert!(others.iter().all(|line| line.contains("did not open the org")), "each other line is of a failed open: {lines:?}");
    assert!(lines.iter().all(|line| !line.contains(SECRET) && !line.contains("FERROBASE_TEST_VALUE")), "no line names a secret: {lines:?}");
}

/// A build key of the tests: `<64 hex of n>-<16 hex of n>`.
fn key_for(n: u8) -> String {
    format!("{n:064x}-{n:016x}")
}

/// What each new `FakeShard` gets.
#[derive(Default)]
struct Template {
    /// The open gate of each new fake.
    open_gate: Option<Arc<Semaphore>>,
    /// The refusals of each open of the next new fakes, one fake for each, in order.
    refuse_next_open: VecDeque<(u16, String)>,
}

/// A started shard and the fake that serves its sockets.
struct Attached {
    handle: ShardHandle,
    fake: FakeShard,
}

/// The placement and the lifecycle of a test, with their root, clock and fakes.
struct World {
    _parent: tempfile::TempDir,
    root: PathBuf,
    clock: TestClock,
    timer: Arc<dyn Timer>,
    settings: Arc<RouterSettings>,
    store: Store,
    lifecycle: Lifecycle,
    template: Arc<Mutex<Template>>,
    attached: Arc<Mutex<Vec<Arc<Attached>>>>,
    count: watch::Receiver<usize>,
    /// The steps of all the fakes, in order: `<label> <step> <org>`; the label of the `i`th shard is `s<i>`.
    journal: Arc<Mutex<Vec<String>>>,
    /// Each open that came while a shard that still runs held the org (checklist 2).
    violations: Arc<Mutex<Vec<String>>>,
}

impl Drop for World {
    fn drop(&mut self) {
        unlock_tree(&self.root.join("builds"));
    }
}

/// Writes `text` into `path` with mode 0600.
fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// The check of each open of the fake of the shard `me`: no other fake of a shard that runs holds the org.
fn open_check(attached: &Arc<Mutex<Vec<Arc<Attached>>>>, violations: &Arc<Mutex<Vec<String>>>, me: u64) -> OpenCheck {
    let (attached, violations) = (Arc::clone(attached), Arc::clone(violations));
    OpenCheck(Arc::new(move |open: &OpenBody| {
        let others: Vec<Arc<Attached>> =
            attached.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|one| one.handle.generation != me).cloned().collect();
        for other in others {
            if other.fake.state().orgs.contains_key(&open.org) && !other.handle.has_ended() {
                violations
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(format!("{} open while {} holds it", open.org, other.handle.name));
            }
        }
    }))
}

impl World {
    /// A world with the keys `shards` of `[shards]` and the lines `moves` of `[router.moves]`.
    async fn start(shards: &str, moves: &str) -> World {
        let parent = private_dir();
        let root = parent.path().join("root");
        let app = parent.path().join("app");
        std::fs::create_dir(&app).unwrap();
        let other_app = parent.path().join("other-app");
        std::fs::create_dir(&other_app).unwrap();
        let body = FAKE.replace("FAKE_ID", FAKE_ID);
        let bin = fake_bin(parent.path(), "ferrobase", &body);
        let clock = TestClock::at(1_000_000);
        let timer: Arc<dyn Timer> = Arc::new(clock.clone());
        let text = format!(
            "[router]\nbaseDomain = \"example.test\"\npublicScheme = \"http\"\npublicPort = 8080\nferrobaseBin = \"{}\"\n\n\
             [router.http]\nbind = \"127.0.0.1:0\"\n\n[router.moves]\n{moves}\n\n[apps]\none = \"{}\"\ntwo = \"{}\"\n\n\
             [plans.shared]\nshared = true\nset = {{ \"files.maxUploadMb\" = \"5\" }}\n\n\
             [plans.bigger]\nshared = true\nset = {{ \"files.maxUploadMb\" = \"50\" }}\n\n\
             [plans.solo]\nshared = false\nset = {{ \"files.maxUploadMb\" = \"5\" }}\n\n\
             [shards]\n{shards}\n",
            bin.display(),
            app.display(),
            other_app.display(),
        );
        let settings = Arc::new(RouterSettings::parse(root.clone(), &text).unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        private_file(&root.join("router.toml"), &text);
        private_file(&root.join("operator.env"), &format!("FERROBASE_TEST_VALUE={SECRET}\n"));
        Root::check(&root, PrivMode::Direct).unwrap();
        let privileged = Arc::new(Privileged::Direct(Direct::with(&root, &bin, None, Arc::clone(&timer)).unwrap()));
        let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer)).unwrap();
        let store = Store::open_file(&parent.path().join("router.sqlite")).unwrap();
        let builds =
            Builds::start(Arc::clone(&settings), Arc::clone(&privileged), shards.clone(), store.clone(), Arc::clone(&timer)).await.unwrap();
        let placement = Placement::new(&settings, shards.clone(), BINARY, Arc::clone(&timer));
        let lifecycle = Lifecycle::new(
            Arc::clone(&settings),
            store.clone(),
            placement,
            builds,
            Arc::clone(&privileged),
            shards.clone(),
            Arc::clone(&timer),
        );
        let template = Arc::new(Mutex::new(Template::default()));
        let attached: Arc<Mutex<Vec<Arc<Attached>>>> = Arc::new(Mutex::new(Vec::new()));
        let journal = Arc::new(Mutex::new(Vec::new()));
        let violations = Arc::new(Mutex::new(Vec::new()));
        let (counter, count) = watch::channel(0usize);
        {
            let (template, attached, timer) = (Arc::clone(&template), Arc::clone(&attached), Arc::clone(&timer));
            let (journal, violations) = (Arc::clone(&journal), Arc::clone(&violations));
            shards.on_ready(Arc::new(move |handle: &ShardHandle| {
                let fake = FakeShard::bind(&handle.config, &handle.http, &handle.listen, Arc::clone(&timer)).unwrap();
                let check = open_check(&attached, &violations, handle.generation);
                let mut attached = attached.lock().unwrap_or_else(PoisonError::into_inner);
                {
                    let mut template = template.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut state = fake.state();
                    state.label = format!("s{}", attached.len());
                    state.journal = Some(Arc::clone(&journal));
                    state.open_check = Some(check);
                    state.open_gate = template.open_gate.clone();
                    if let Some((status, code)) = template.refuse_next_open.pop_front() {
                        state.refuse.insert(OPEN_PATH.to_string(), (status, code));
                    }
                }
                attached.push(Arc::new(Attached { handle: handle.clone(), fake }));
                counter.send_replace(attached.len());
            }));
        }
        World { _parent: parent, root, clock, timer, settings, store, lifecycle, template, attached, count, journal, violations }
    }

    /// Makes the org `slug` of `plan`, `active`, with a valid build: the key `key_for(n)` and the hash of its org files.
    async fn ready(&self, slug: &str, plan: &str, n: u8) {
        self.ready_in(slug, plan, "one", n).await;
    }

    /// [`World::ready`] of the app `app`.
    async fn ready_in(&self, slug: &str, plan: &str, app: &str, n: u8) {
        let new = NewOrg { slug: slug.into(), plan: plan.into(), app: app.into(), hidden: false };
        self.store.create_org(new, self.clock.now_ms()).await.unwrap();
        self.store.set_status(slug, OrgStatus::Active).await.unwrap();
        let row = self.store.org_by_slug(slug).await.unwrap().unwrap();
        let hash = OrgFiles::hash(&row, &self.settings.plans[plan], &self.settings).unwrap();
        self.store.set_build(slug, &key_for(n), &self.stamp(&hash)).await.unwrap();
    }

    /// The build stamp of the org files of the hash `hash` with the binary of this world.
    fn stamp(&self, hash: &ferrobase_router::org_files::OrgFilesHash) -> String {
        build_stamp(hash, &sha256_file(&self.settings.ferrobase_bin).unwrap())
    }

    /// The template of the next fakes.
    fn template(&self) -> std::sync::MutexGuard<'_, Template> {
        self.template.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The `i`th shard that started (from 0), after it started.
    async fn shard(&self, i: usize) -> Arc<Attached> {
        let mut count = self.count.clone();
        tokio::time::timeout(HANG_GUARD, count.wait_for(|count| *count > i)).await.expect("the shard started").unwrap();
        Arc::clone(&self.attached.lock().unwrap_or_else(PoisonError::into_inner)[i])
    }

    /// The count of shards that started.
    fn started(&self) -> usize {
        self.attached.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// `get` of `slug`, with the hang guard.
    async fn get(&self, slug: &str) -> Result<OrgRequest, GetError> {
        tokio::time::timeout(HANG_GUARD, self.lifecycle.get(slug)).await.expect("the get ended")
    }

    /// Opens `slug` with one request, and gives the generation of its shard.
    async fn open(&self, slug: &str) -> u64 {
        self.get(slug).await.unwrap().shard().generation
    }

    /// The `get` of `slug` on its own task.
    fn spawn_get(&self, slug: &str) -> tokio::task::JoinHandle<Result<OrgRequest, GetError>> {
        let (lifecycle, slug) = (self.lifecycle.clone(), slug.to_string());
        ferrobase_spawn::spawn(async move { lifecycle.get(&slug).await })
    }

    /// The move of `slug` to `target` on its own task.
    fn spawn_move(&self, slug: &str, target: Target) -> tokio::task::JoinHandle<Result<MoveOutcome, MoveError>> {
        let (lifecycle, slug) = (self.lifecycle.clone(), slug.to_string());
        ferrobase_spawn::spawn(async move { lifecycle.move_org(&slug, target).await })
    }

    /// The steps of the journal for the org `org`, in order.
    fn journal_of(&self, org: &str) -> Vec<String> {
        let suffix = format!(" {org}");
        self.journal.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|line| line.ends_with(&suffix)).cloned().collect()
    }

    /// The breaches of checklist 2.
    fn violations(&self) -> Vec<String> {
        self.violations.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The operations of the org `slug`: the kind, the state and whether it ended.
    async fn operations(&self, slug: &str) -> Vec<(String, String, bool)> {
        let row = self.store.org_by_slug(slug).await.unwrap().unwrap();
        self.store.operations(&row.id).await.unwrap().into_iter().map(|op| (op.kind, op.state, op.ended_at.is_some())).collect()
    }

    /// The generation of the shard of the open org `slug`, or `None` when it is not open.
    fn open_in(&self, slug: &str) -> Option<u64> {
        match self.lifecycle.route_state(slug) {
            RouteState::Open(handle) => Some(handle.generation),
            _ => None,
        }
    }
}

/// One operation row of the tests.
fn op(kind: &str, state: &str, ended: bool) -> (String, String, bool) {
    (kind.to_string(), state.to_string(), ended)
}

/// Ends `work` and gives its value, or `None` when `task` ended first (the step that the test waits for did not come):
/// the caller asserts on it, so a missing step is a failed assertion, not the hang guard.
async fn until<T, W>(task: &mut tokio::task::JoinHandle<T>, work: impl std::future::Future<Output = W>) -> Option<W> {
    tokio::time::timeout(HANG_GUARD, async {
        tokio::select! {
            biased;
            value = work => Some(value),
            _ = task => None,
        }
    })
    .await
    .expect("the step or the end of the task came")
}

/// Ends the join of a task with the hang guard.
async fn joined<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(HANG_GUARD, task).await.expect("the task ended").unwrap()
}

/// `work` with the hang guard.
async fn guarded<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, work).await.expect("the step came")
}

/// Waits for the first lifecycle event that `pick` takes.
async fn life_event(events: &mut broadcast::Receiver<LifeEvent>, pick: impl Fn(&LifeEvent) -> bool) -> LifeEvent {
    loop {
        let event = events.recv().await.unwrap();
        if pick(&event) {
            return event;
        }
    }
}

/// Kills the shard `shard` with SIGKILL by the pid that its handle recorded, and waits for its end.
async fn kill(shard: &Attached) {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(shard.handle.pid).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL).unwrap();
    guarded(shard.handle.ended()).await;
}

/// The position of `line` in `lines`.
fn at(lines: &[String], line: &str) -> usize {
    lines.iter().position(|one| one == line).unwrap_or_else(|| panic!("no step {line:?} in {lines:?}"))
}

// ---------------------------------------------------------------------------------------------------------------------
// V1 the order of a move.

/// V1 (ruling 24, checklist 23): the source S gets read-only, the snapshot into a directory below `orgs/<slug>/tmp/`
/// and the close, and then the target T gets the open; the `move` row is written before read-only goes on, and ends
/// `done`. While the move runs the route is `Moving`.
#[tokio::test]
async fn v1_order() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    let source = world.open("a").await;
    let s0 = world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    s0.fake.state().read_only_gate = Some(Arc::clone(&gate));
    let mut task = world.spawn_move("a", Target::Placement);
    assert!(until(&mut task, s0.fake.read_only_came(1)).await.is_some(), "the move turns read-only on in the source");
    assert_eq!(world.operations("a").await, [op("move", "started", false)], "the row is written before read-only");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Moving));
    gate.add_permits(1);
    assert_eq!(joined(task).await, Ok(MoveOutcome::Done));
    let s1 = world.shard(1).await;
    let journal = world.journal_of("a");
    assert_eq!(journal, ["s0 open a", "s0 read_only_on a", "s0 snapshot a", "s0 close a", "s0 closed a", "s1 open a"]);
    let snapshots = s0.fake.state().snapshots.clone();
    assert_eq!(snapshots.len(), 1);
    assert!(snapshots[0].1.starts_with(world.root.join("orgs").join("a").join("tmp")), "{snapshots:?}");
    assert_ne!(s1.handle.generation, source);
    assert_eq!(world.open_in("a"), Some(s1.handle.generation));
    assert_eq!(world.operations("a").await, [op("move", "done", true)]);
    assert_eq!(world.get("a").await.unwrap().shard().generation, s1.handle.generation, "a request reaches the target");
    assert_eq!(world.violations(), Vec::<String>::new());
}

/// V1 (ruling 26): a closed org is never moved: no shard starts, no row is written. The twin is `v1_order`.
#[tokio::test]
async fn v1_a_closed_org_is_not_moved() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Err(MoveError::NotOpen));
    assert_eq!(world.started(), 0);
    assert_eq!(world.operations("a").await, Vec::<(String, String, bool)>::new());
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
}

/// V1 (ruling 24 (d)): `Target::Shard` moves the org to the named shard of its key; the shard of the org and a name of
/// no shard are refused before read-only goes on, and the org stays open in its shard.
#[tokio::test]
async fn v1_a_named_shard() {
    let world = World::start("cap = 2\n", "").await;
    for (n, slug) in ["a", "b", "c"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
        world.open(slug).await;
    }
    let (s0, s1) = (world.shard(0).await, world.shard(1).await);
    assert_eq!(world.lifecycle.move_org("a", Target::Shard(s0.handle.name.clone())).await, Err(MoveError::SameShard));
    assert_eq!(world.lifecycle.move_org("a", Target::Shard("shard-nope-1".into())).await, Err(MoveError::UnknownShard));
    assert_eq!(s0.fake.state().read_only, Vec::<(String, bool)>::new(), "no read-only for a refused target");
    assert_eq!(world.open_in("a"), Some(s0.handle.generation));
    assert_eq!(world.operations("a").await, Vec::<(String, String, bool)>::new());
    assert_eq!(world.lifecycle.move_org("a", Target::Shard(s1.handle.name.clone())).await, Ok(MoveOutcome::Done));
    assert_eq!(world.open_in("a"), Some(s1.handle.generation));
    assert_eq!(world.started(), 2, "no new shard");
}

/// V1 (ruling 24 (d)): a named shard that runs but cannot take the org is refused before the row and before
/// read-only: the shard of one other org (a plan that does not share) and a shard of another app (another key). The
/// twin: a shared shard of the key of the org takes it.
#[tokio::test]
async fn v1_a_named_shard_of_another_key_or_org() {
    let world = World::start("cap = 2\n", "").await;
    for (n, slug) in ["a", "b", "c"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
        world.open(slug).await;
    }
    world.ready("solo", "solo", 4).await;
    world.open("solo").await;
    world.ready_in("other", "shared", "two", 5).await;
    world.open("other").await;
    let (s0, s1, solo, other) = (world.shard(0).await, world.shard(1).await, world.shard(2).await, world.shard(3).await);
    assert_eq!(solo.fake.state().opens.iter().map(|open| open.org.clone()).collect::<Vec<_>>(), ["solo"]);
    assert_eq!(other.fake.state().opens.iter().map(|open| open.org.clone()).collect::<Vec<_>>(), ["other"]);
    for refused in [&solo, &other] {
        let moved = world.lifecycle.move_org("a", Target::Shard(refused.handle.name.clone())).await;
        assert_eq!(moved, Err(MoveError::WrongShard), "{} cannot take the org", refused.handle.name);
    }
    assert_eq!(s0.fake.state().read_only, Vec::<(String, bool)>::new(), "no read-only for a refused target");
    assert_eq!(world.operations("a").await, Vec::<(String, String, bool)>::new(), "no row for a refused target");
    assert_eq!(world.open_in("a"), Some(s0.handle.generation));
    assert_eq!(world.violations(), Vec::<String>::new());
    assert_eq!(world.lifecycle.move_org("a", Target::Shard(s1.handle.name.clone())).await, Ok(MoveOutcome::Done), "the twin");
    assert_eq!(world.open_in("a"), Some(s1.handle.generation));
}

// ---------------------------------------------------------------------------------------------------------------------
// V2 a failed snapshot keeps the org in its shard.

/// V2 (ruling 24): a failed snapshot turns read-only off again; the org stays open in S (no close, no shard), and the
/// outcome is `KeptOld`; the row ends `kept_old`. The twin is `v1_order`.
#[tokio::test]
async fn v2_kept_old() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    let source = world.open("a").await;
    let s0 = world.shard(0).await;
    s0.fake.state().refuse.insert(SNAPSHOT_PATH.to_string(), (500, "snapshot_failed".to_string()));
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::KeptOld));
    assert_eq!(s0.fake.state().read_only, [("a".to_string(), true), ("a".to_string(), false)], "read-only is off again");
    assert_eq!(s0.fake.state().closes.len(), 0, "no close");
    assert_eq!(world.started(), 1, "no target");
    assert_eq!(world.open_in("a"), Some(source));
    assert_eq!(world.operations("a").await, [op("move", "kept_old", true)]);
    assert_eq!(world.get("a").await.unwrap().shard().generation, source, "a request reaches the source");
}

// ---------------------------------------------------------------------------------------------------------------------
// V3 never open in two shards.

/// V3 (checklist 2): the open in T comes only after S answered the close.
#[tokio::test]
async fn v3_the_target_opens_after_the_close_answered() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Done));
    let journal = world.journal_of("a");
    assert!(at(&journal, "s0 closed a") < at(&journal, "s1 open a"), "{journal:?}");
    assert_eq!(world.violations(), Vec::<String>::new());
}

/// V3 (checklist 2): a close with no answer (its time limit passes) leaves the org with S: the move waits for the end
/// of S (up to `END_WAIT`), and the target gets no open meanwhile; after the end of S, T opens. The target is a named
/// shard that runs: the end of S is a crash, and its key backs off, so no new shard of the key could start now.
#[tokio::test]
async fn v3_a_close_with_no_answer_waits_for_the_end_of_the_source() {
    let world = World::start("cap = 2\n", "").await;
    for (n, slug) in ["a", "b", "c"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
        world.open(slug).await;
    }
    let (s0, s1) = (world.shard(0).await, world.shard(1).await);
    s0.fake.state().close_gate = Some(Arc::new(Semaphore::new(0)));
    let mut task = world.spawn_move("a", Target::Shard(s1.handle.name.clone()));
    assert!(until(&mut task, s0.fake.closes_came(1)).await.is_some(), "the close came");
    let limit = DRAIN + CALL_LIMIT;
    guarded(world.clock.sleeping_until(world.clock.now_ms() + i64::try_from(limit.as_millis()).unwrap())).await;
    world.clock.advance(limit);
    let end_wait = world.clock.now_ms() + i64::try_from(END_WAIT.as_millis()).unwrap();
    assert!(until(&mut task, world.clock.sleeping_until(end_wait)).await.is_some(), "the move waits for the end of the source");
    assert!(!s1.fake.state().opens.iter().any(|open| open.org == "a"), "no open in the target while the source runs");
    kill(&s0).await;
    assert_eq!(joined(task).await, Ok(MoveOutcome::Done));
    assert_eq!(world.open_in("a"), Some(s1.handle.generation));
    assert_eq!(world.journal_of("a").last().map(String::as_str), Some("s1 open a"));
    assert!(!world.journal_of("a").contains(&"s0 closed a".to_string()), "the source never answered the close");
    assert_eq!(world.violations(), Vec::<String>::new());
}

/// V3 (checklist 2): a source that neither answers the close nor ends in `END_WAIT` keeps the org: no target opens,
/// the route is closed, the shard holds the org, and the row ends `failed`.
#[tokio::test]
async fn v3_a_source_that_does_not_end_keeps_the_org() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let s0 = world.shard(0).await;
    s0.fake.state().close_gate = Some(Arc::new(Semaphore::new(0)));
    let mut task = world.spawn_move("a", Target::Placement);
    assert!(until(&mut task, s0.fake.closes_came(1)).await.is_some(), "the close came");
    let limit = DRAIN + CALL_LIMIT;
    guarded(world.clock.sleeping_until(world.clock.now_ms() + i64::try_from(limit.as_millis()).unwrap())).await;
    world.clock.advance(limit);
    let end_wait = world.clock.now_ms() + i64::try_from(END_WAIT.as_millis()).unwrap();
    assert!(until(&mut task, world.clock.sleeping_until(end_wait)).await.is_some(), "the move waits for the end of the source");
    world.clock.advance(END_WAIT);
    assert_eq!(joined(task).await, Err(MoveError::SourceHolds));
    assert_eq!(world.started(), 1, "no target");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
    let held: BTreeSet<String> = world.lifecycle.shard_list().into_iter().flat_map(|shard| shard.orgs).collect();
    assert_eq!(held, BTreeSet::from(["a".to_string()]), "the source holds the org");
    assert_eq!(world.operations("a").await, [op("move", "failed", true)]);
}

// ---------------------------------------------------------------------------------------------------------------------
// V4 the requests during a move.

/// V4 (ruling 25, checklist 3): a request that left before the move is answered by S before the close (no close while
/// it is in flight); a request that comes during `Moving` waits and then reaches T.
#[tokio::test]
async fn v4_requests_wait() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    let early = world.get("a").await.unwrap();
    let s0 = world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let mut task = world.spawn_move("a", Target::Placement);
    assert!(until(&mut task, s0.fake.snapshots_came(1)).await.is_some(), "the snapshot came");
    let drain_end = world.clock.now_ms() + i64::try_from(DRAIN.as_millis()).unwrap();
    let closed_early = guarded(async {
        tokio::select! {
            biased;
            () = s0.fake.closes_came(1) => true,
            () = world.clock.sleeping_until(drain_end) => false,
        }
    })
    .await;
    assert!(!closed_early, "no close while a request that left before the move is in flight");
    let mut waiting = world.spawn_get("a");
    assert!(until(&mut waiting, world.lifecycle.waiting("a", 1)).await.is_some(), "a request during the move waits");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Moving));
    assert_eq!(early.shard().generation, s0.handle.generation);
    drop(early);
    guarded(s0.fake.closes_came(1)).await;
    let s1 = world.shard(1).await;
    guarded(s1.fake.opens_came(1)).await;
    gate.add_permits(1);
    assert_eq!(joined(task).await, Ok(MoveOutcome::Done));
    assert_eq!(joined(waiting).await.unwrap().shard().generation, s1.handle.generation, "the request reaches T");
}

/// V4 (ruling 24): the wait for the requests in flight has the bound `DRAIN` on the clock: then the close goes.
#[tokio::test]
async fn v4_the_wait_for_requests_has_a_bound() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    let early = world.get("a").await.unwrap();
    let s0 = world.shard(0).await;
    let mut task = world.spawn_move("a", Target::Placement);
    assert!(until(&mut task, s0.fake.snapshots_came(1)).await.is_some(), "the snapshot came");
    guarded(world.clock.sleeping_until(world.clock.now_ms() + i64::try_from(DRAIN.as_millis()).unwrap())).await;
    assert_eq!(s0.fake.state().closes.len(), 0, "no close before the bound");
    world.clock.advance(DRAIN);
    assert_eq!(joined(task).await, Ok(MoveOutcome::Done));
    assert_eq!(s0.fake.state().closes.len(), 1);
    drop(early);
}

// ---------------------------------------------------------------------------------------------------------------------
// A failed open in the target.

/// Ruling 24 (part 1; the restore of the snapshot is part 2): when the open in T fails after the close, the org opens
/// again in a shard of its key (not T), and the outcome is `Reverted`; the row ends `reverted`.
#[tokio::test]
async fn v_a_failed_target_open_opens_the_org_again() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    let source = world.open("a").await;
    world.template().refuse_next_open.push_back((500, "open_failed".to_string()));
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Reverted));
    let s1 = world.shard(1).await;
    assert_eq!(world.open_in("a"), Some(source), "the org is open in the shard of its key again");
    assert_ne!(world.open_in("a"), Some(s1.handle.generation));
    assert_eq!(world.operations("a").await, [op("move", "reverted", true)]);
    assert_eq!(world.violations(), Vec::<String>::new());
}

/// A failed open in T and a failed second open: the move gives `Unavailable`, the org is closed and the row ends
/// `failed` (9a; 9b restores the snapshot here). Each open came only after S answered the close (checklist 2). The
/// twin is `v_a_failed_target_open_opens_the_org_again`.
#[tokio::test]
async fn v_both_opens_fail() {
    let capture = Capturing::start();
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let s0 = world.shard(0).await;
    s0.fake.state().refuse_open.insert("a".to_string(), (500, "open_failed".to_string()));
    for _ in 0..2 {
        world.template().refuse_next_open.push_back((500, "open_failed".to_string()));
    }
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Err(MoveError::Unavailable));
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed), "the org is closed");
    assert_eq!(world.operations("a").await, [op("move", "failed", true)]);
    let journal = world.journal_of("a");
    let closed = at(&journal, "s0 closed a");
    // The first line is the open before the move.
    let later: Vec<usize> = journal.iter().enumerate().skip(1).filter(|(_, line)| line.ends_with(" open a")).map(|(i, _)| i).collect();
    assert!(!later.is_empty(), "the move tried to open the org: {journal:?}");
    assert!(later.iter().all(|i| *i > closed), "each open came after the close answered: {journal:?}");
    assert!(world.lifecycle.shard_list().into_iter().all(|shard| !shard.orgs.contains("a")), "no shard holds the org");
    assert_eq!(world.violations(), Vec::<String>::new());
    move_error_line(&capture, "did not open in its target or again", 2);
}

/// A close that S refuses with a code (checklist 2): S holds the org, so no target opens; the route is closed and the
/// row ends `failed`. The twin is `v3_the_target_opens_after_the_close_answered`.
#[tokio::test]
async fn v_a_refused_close_keeps_the_org_in_the_source() {
    let capture = Capturing::start();
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let s0 = world.shard(0).await;
    s0.fake.state().refuse.insert(CLOSE_PATH.to_string(), (500, "stop_failed".to_string()));
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Err(MoveError::CloseRefused("stop_failed".to_string())));
    assert_eq!(world.started(), 1, "no target");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
    let held: BTreeSet<String> = world.lifecycle.shard_list().into_iter().flat_map(|shard| shard.orgs).collect();
    assert_eq!(held, BTreeSet::from(["a".to_string()]), "the source holds the org");
    assert_eq!(world.operations("a").await, [op("move", "failed", true)]);
    assert_eq!(world.violations(), Vec::<String>::new());
    move_error_line(&capture, "refused the close", 0);
}

/// A failed snapshot, and read-only that does not go off: the org is closed in S, so that its next open is writable;
/// the move gives `ReadOnlyStuck` and the row ends `failed`. The twin is `v2_kept_old`.
#[tokio::test]
async fn v_read_only_that_does_not_go_off_closes_the_org() {
    let capture = Capturing::start();
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let s0 = world.shard(0).await;
    {
        let mut state = s0.fake.state();
        state.refuse_snapshot.insert("a".to_string(), (500, "snapshot_failed".to_string()));
        state.refuse_read_only_off = Some((500, "read_only_failed".to_string()));
    }
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Err(MoveError::ReadOnlyStuck));
    assert_eq!(s0.fake.state().read_only, [("a".to_string(), true), ("a".to_string(), false)]);
    assert_eq!(s0.fake.state().closes.iter().map(|close| close.org.clone()).collect::<Vec<_>>(), ["a"], "the org is closed in S");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
    assert!(world.lifecycle.shard_list().into_iter().all(|shard| !shard.orgs.contains("a")), "no shard holds the org after its close");
    assert_eq!(world.started(), 1, "no target");
    assert_eq!(world.operations("a").await, [op("move", "failed", true)]);
    move_error_line(&capture, "read-only did not go off", 0);
}

/// An org with an operation with no end is not moved: no read-only and no row. The twin: after the end of that
/// operation, the move runs.
#[tokio::test]
async fn v_an_org_with_an_open_operation_is_busy() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let s0 = world.shard(0).await;
    let row = world.store.org_by_slug("a").await.unwrap().unwrap();
    let id = world.store.start_operation(&row.id, "package", world.clock.now_ms()).await.unwrap();
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Err(MoveError::Busy));
    assert_eq!(s0.fake.state().read_only, Vec::<(String, bool)>::new(), "no read-only");
    assert_eq!(world.operations("a").await, [op("package", "started", false)], "no move row");
    world.store.end_operation(id, "done", world.clock.now_ms(), None).await.unwrap();
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Done), "the twin");
}

// ---------------------------------------------------------------------------------------------------------------------
// V9 the drain of a shard.

/// V9 (ruling 26): `shard drain` moves each org of the shard to another shard of its key, one at a time, then stops
/// the shard; while it drains, no new org goes to it.
#[tokio::test]
async fn v9_drain() {
    let world = World::start("cap = 3\n", "").await;
    for (n, slug) in ["a", "b", "c"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    world.open("a").await;
    world.open("b").await;
    let s0 = world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let mut drain = {
        let (lifecycle, name) = (world.lifecycle.clone(), s0.handle.name.clone());
        ferrobase_spawn::spawn(async move { lifecycle.drain_shard(&name).await })
    };
    let s1 = until(&mut drain, world.shard(1)).await;
    assert!(s1.is_some(), "the first move starts a target");
    let s1 = s1.unwrap();
    assert!(until(&mut drain, s1.fake.opens_came(1)).await.is_some(), "the first move opens in the target");
    let mut late = world.spawn_get("c");
    assert!(until(&mut late, s1.fake.opens_came(2)).await.is_some(), "an org that opens during the drain goes to another shard");
    gate.add_permits(16);
    let outcome = joined(drain).await.unwrap();
    assert_eq!(outcome, DrainOutcome { moved: vec!["a".into(), "b".into()], stayed: Vec::new(), stopped: true });
    assert_eq!(joined(late).await.unwrap().shard().generation, s1.handle.generation);
    let opened: Vec<String> = s0.fake.state().opens.iter().map(|open| open.org.clone()).collect();
    assert_eq!(opened, ["a", "b"], "no new org in the shard that drains");
    let journal = world.journal.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(at(&journal, "s1 open a") < at(&journal, "s0 read_only_on b"), "one move at a time: {journal:?}");
    guarded(s0.handle.ended()).await;
    for slug in ["a", "b"] {
        assert_eq!(world.open_in(slug), Some(s1.handle.generation), "{slug}");
    }
    assert_eq!(world.violations(), Vec::<String>::new());
}

/// V9 (ruling 26): a drain whose move of one org fails: that org stays, the shard is not stopped and still gets no new
/// org. The twin is `v9_drain`.
#[tokio::test]
async fn v9_a_drain_where_one_move_fails() {
    let world = World::start("cap = 3\n", "").await;
    for (n, slug) in ["a", "b", "c"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    world.open("a").await;
    world.open("b").await;
    let s0 = world.shard(0).await;
    s0.fake.state().refuse_snapshot.insert("b".to_string(), (500, "snapshot_failed".to_string()));
    let outcome = guarded(world.lifecycle.drain_shard(&s0.handle.name)).await.unwrap();
    assert_eq!(outcome, DrainOutcome { moved: vec!["a".into()], stayed: vec!["b".into()], stopped: false });
    assert!(!s0.handle.has_ended(), "the shard that holds an org runs");
    assert_eq!(world.open_in("b"), Some(s0.handle.generation), "the org that stayed is open in its shard");
    let s1 = world.shard(1).await;
    assert_eq!(world.open("c").await, s1.handle.generation, "the shard that drains gets no new org");
    let opened: Vec<String> = s0.fake.state().opens.iter().map(|open| open.org.clone()).collect();
    assert_eq!(opened, ["a", "b"]);
}

/// M1 (ruling 26): the drain runs on its own task: an admin client that goes away (its op is dropped) while the first
/// move runs does not stop the drain; each org moves, and the shard stops.
#[tokio::test]
async fn v9_a_drain_goes_on_when_its_client_goes_away() {
    let world = World::start("cap = 3\n", "").await;
    for (n, slug) in ["a", "b"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
        world.open(slug).await;
    }
    let s0 = world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let admin = Arc::new(
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap(),
    );
    let mut client = {
        let (admin, name) = (Arc::clone(&admin), s0.handle.name.clone());
        ferrobase_spawn::spawn(async move { admin.run(AdminOp::ShardDrain { name }).await })
    };
    let s1 = until(&mut client, world.shard(1)).await.expect("the first move starts a target");
    assert!(until(&mut client, s1.fake.opens_came(1)).await.is_some(), "the first move opens in the target");
    client.abort();
    gate.add_permits(16);
    tokio::time::timeout(HANG_GUARD, s0.handle.ended())
        .await
        .expect("the drain did not end (the shard s0 did not stop) after the admin client went away");
    for slug in ["a", "b"] {
        assert_eq!(world.open_in(slug), Some(s1.handle.generation), "{slug}");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// V10 `org plan --now` of an open org is a move.

/// V10 (ruling 26): `org plan --now` of an open org runs the order of a move: read-only, snapshot, close, the build
/// of the new plan, the open; the row `move` ends `done`.
#[tokio::test]
async fn v10_plan_now_is_a_move() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    admin.run(AdminOp::OrgPlan { slug: "a".into(), plan: "bigger".into(), now: true }).await.unwrap();
    let journal = world.journal_of("a");
    assert_eq!(journal[..5], ["s0 open a", "s0 read_only_on a", "s0 snapshot a", "s0 close a", "s0 closed a"], "{journal:?}");
    assert_eq!(journal.len(), 6, "{journal:?}");
    assert!(journal[5].ends_with(" open a"), "{journal:?}");
    let row = world.store.org_by_slug("a").await.unwrap().unwrap();
    let hash = OrgFiles::hash(&row, &world.settings.plans["bigger"], &world.settings).unwrap();
    assert_eq!(row.inputs_hash, Some(world.stamp(&hash)), "the build has the new org files");
    let shards = world.attached.lock().unwrap_or_else(PoisonError::into_inner).clone();
    // The opens of the shards in order: the first open is in `s0`, so the open of the move is the last one.
    let opens: Vec<OpenBody> = shards.iter().flat_map(|one| one.fake.state().opens.clone()).filter(|open| open.org == "a").collect();
    assert_eq!(opens.len(), 2);
    let last = &opens[1];
    assert_eq!(last.set.get("files.maxUploadMb").map(String::as_str), Some("50"), "with the new plan");
    assert_eq!(world.operations("a").await, [op("move", "done", true)]);
    assert!(world.open_in("a").is_some());
}

// ---------------------------------------------------------------------------------------------------------------------
// V11 the count of moves at one time.

/// V11 (ruling 27, checklist 20): with `router.moves.concurrency` = 2 (the default) the third move waits while two run;
/// it runs after one of them ended.
#[tokio::test]
async fn v11_concurrency() {
    let world = World::start("cap = 3\n", "").await;
    for (n, slug) in ["a", "b", "c"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
        world.open(slug).await;
    }
    let s0 = world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let mut events = world.lifecycle.events();
    let mut first = world.spawn_move("a", Target::Placement);
    let s1 = until(&mut first, world.shard(1)).await;
    assert!(s1.is_some(), "the first move starts a target");
    let s1 = s1.unwrap();
    assert!(until(&mut first, s1.fake.opens_came(1)).await.is_some(), "the first move opens in the target");
    let mut second = world.spawn_move("b", Target::Placement);
    assert!(until(&mut second, s1.fake.opens_came(2)).await.is_some(), "the second move opens in the target");
    let mut third = world.spawn_move("c", Target::Placement);
    let picked = |event: &LifeEvent| matches!(event, LifeEvent::MoveWaits { slug } | LifeEvent::MoveRuns { slug } if slug == "c");
    let event = until(&mut third, life_event(&mut events, picked)).await;
    assert_eq!(event, Some(LifeEvent::MoveWaits { slug: "c".into() }), "the third move waits");
    assert!(!s0.fake.state().read_only.iter().any(|(org, _)| org == "c"), "no step of the third move while two run");
    gate.add_permits(16);
    for task in [first, second, third] {
        assert_eq!(joined(task).await, Ok(MoveOutcome::Done));
    }
    for slug in ["a", "b", "c"] {
        assert_eq!(world.open_in(slug), Some(s1.handle.generation), "{slug}");
    }
}

/// M2 (ruling 27): only a move takes a place of the moves: `org plan --now` of a closed org builds and opens it while
/// two moves run, and does not wait. The twin of the wait is `v11_concurrency`.
#[tokio::test]
async fn v11_a_plan_change_of_a_closed_org_takes_no_place() {
    let world = World::start("cap = 3\n", "").await;
    for (n, slug) in ["a", "b", "d"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    world.open("a").await;
    world.open("b").await;
    let s0 = world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let mut events = world.lifecycle.events();
    let mut first = world.spawn_move("a", Target::Placement);
    let s1 = until(&mut first, world.shard(1)).await.expect("the first move starts a target");
    assert!(until(&mut first, s1.fake.opens_came(1)).await.is_some(), "the first move opens in the target");
    let mut second = world.spawn_move("b", Target::Placement);
    assert!(until(&mut second, s1.fake.opens_came(2)).await.is_some(), "the second move opens in the target");
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    let mut plan =
        ferrobase_spawn::spawn(async move { admin.run(AdminOp::OrgPlan { slug: "d".into(), plan: "bigger".into(), now: true }).await });
    let picked = |event: &LifeEvent| matches!(event, LifeEvent::MoveWaits { slug } | LifeEvent::MoveRuns { slug } if slug == "d");
    let ended = guarded(async {
        tokio::select! {
            biased;
            value = &mut plan => Ok(value.unwrap()),
            event = life_event(&mut events, picked) => Err(event),
        }
    })
    .await;
    assert_eq!(ended.as_ref().err(), None, "the plan change of a closed org takes no place of the moves");
    assert!(matches!(ended, Ok(Ok(_))), "the plan change ended while two moves run: {ended:?}");
    assert_eq!(world.open_in("d"), Some(s0.handle.generation));
    gate.add_permits(16);
    for task in [first, second] {
        assert_eq!(joined(task).await, Ok(MoveOutcome::Done));
    }
}
