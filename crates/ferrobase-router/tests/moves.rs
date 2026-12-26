//! The moves of an org between shards (plan 9-3, Task 9: rulings 24-28; V1-V11 and V-E1).
//!
//! V-E1 runs the real router parts and the real shards of `tests/end_to_end.rs`. V8 stops a router as `tests/org_ops.rs`
//! does: the end of the runtime that ran it (its children end with it), then a new start on the same root. The other
//! tests run `Placement` and `Lifecycle` in the test's process over `Privileged::Direct`, on a `TestClock`. Each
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
    time::Duration,
};

use ferrobase_data::Clock as _;
use ferrobase_router::{
    admin::{Admin, AdminOp},
    builds::{BuildEvent, Builds, build_stamp},
    lifecycle::{
        DRAIN, DrainOutcome, END_WAIT, GetError, LifeEvent, Lifecycle, MoveError, MoveOutcome, OrgRequest, RestoreStep, RouteState,
        SNAPSHOT_KEEP, Target, copy_snapshot_files, restore_snapshot, restore_snapshot_traced, snapshot_dir,
    },
    org_files::OrgFiles,
    packages::OrgOps,
    place::Placement,
    privileged::{Direct, Privileged, sha256_file},
    root::Root,
    settings::{PrivMode, RouterSettings},
    store::{NewOrg, OrgChange, OrgStatus, Store},
    supervise::{ShardHandle, Shards, client::CALL_LIMIT},
    test_support::{FAKE_SNAPSHOT, FakeShard, OpenCheck},
};
use ferrobase_shard_protocol::{CLOSE_PATH, OPEN_PATH, OpenBody, SNAPSHOT_PATH};
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use ferrobase_testlog::Capturing;
use tokio::sync::{Semaphore, broadcast, watch};

use crate::{
    common::{fake_bin, mode_of, private_dir, unlock_tree},
    org_ops::{Mode, runtime, wait_stopped_children},
};

/// The hash of the binary in the shard key of the tests.
pub(crate) const BINARY: [u8; 32] = [7; 32];

/// The build id that the fake `ferrobase build` writes.
pub(crate) const FAKE_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The fake `ferrobase`: `shard` writes the ready line that names the three socket paths of its arguments and lives;
/// `build` writes a small build into `--out`. The inputs of the build hold the upload limit of the plan (`--set
/// files.maxUploadMb=…`), so the build key of each plan is different (R2).
pub(crate) const FAKE: &str = r#"if [ "$1" = shard ]; then
    printf '{"event":"ready","configSocket":"%s","httpSocket":"%s","listenSocket":"%s"}\n' "$3" "$5" "$7"
    exec sleep 300
fi
out=; mb=
while [ $# -gt 0 ]; do
    case "$1" in
        --out) out=$2; shift ;;
        --set) case "$2" in files.maxUploadMb=*) mb=${2#*=} ;; esac; shift ;;
    esac
    shift
done
mkdir "$out"
printf '{"buildId":"FAKE_ID","formatVersion":1,"inputs":{"app":"one","mb":"%s"}}' "$mb" > "$out/build.json"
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
    /// The refusals of the open of one org of the next new fakes, one fake for each, in order. Unlike
    /// `refuse_next_open`, the open comes to the fake first: its open check runs (the open hook of the world).
    refuse_org_next: VecDeque<(String, (u16, String))>,
    /// `refuse_set` of each new fake: each open of one plan is refused.
    refuse_set: Option<(String, String, (u16, String))>,
    /// `drop_open` of the next new fake: its opens get no answer until a test turns it off.
    drop_open_next: bool,
    /// The close gate of each new fake.
    close_gate: Option<Arc<Semaphore>>,
}

/// A hook of each open that a fake gets: the body and the generation of the shard.
type OpenHook = Arc<dyn Fn(&OpenBody, u64) + Send + Sync>;

/// One open that [`World::half_first_open`] saw: the generation of its shard, and the bytes of `db/data.sqlite` then.
type OpenSeen = (u64, Option<Vec<u8>>);

/// A started shard and the fake that serves its sockets.
pub(crate) struct Attached {
    pub(crate) handle: ShardHandle,
    pub(crate) fake: FakeShard,
}

/// The placement and the lifecycle of a test, with their root, clock and fakes.
pub(crate) struct World {
    pub(crate) parent: Arc<tempfile::TempDir>,
    pub(crate) root: PathBuf,
    pub(crate) clock: TestClock,
    pub(crate) timer: Arc<dyn Timer>,
    pub(crate) settings: Arc<RouterSettings>,
    pub(crate) store: Store,
    pub(crate) lifecycle: Lifecycle,
    pub(crate) ops: OrgOps,
    builds: Builds,
    /// The privileged steps (Task 10: the list of the binaries of `bin/`).
    pub(crate) privileged: Arc<Privileged>,
    template: Arc<Mutex<Template>>,
    /// The hook of each open of each fake, when a test set one.
    open_hook: Arc<Mutex<Option<OpenHook>>>,
    attached: Arc<Mutex<Vec<Arc<Attached>>>>,
    count: watch::Receiver<usize>,
    /// The steps of all the fakes, in order: `<label> <step> <org>`; the label of the `i`th shard is `s<i>`.
    pub(crate) journal: Arc<Mutex<Vec<String>>>,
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

/// The check of each open of the fake of the shard `me`: no other fake of a shard that runs holds the org. Then the
/// open hook of the world runs, when a test set one.
fn open_check(
    attached: &Arc<Mutex<Vec<Arc<Attached>>>>,
    violations: &Arc<Mutex<Vec<String>>>,
    hook: &Arc<Mutex<Option<OpenHook>>>,
    me: u64,
) -> OpenCheck {
    let (attached, violations, hook) = (Arc::clone(attached), Arc::clone(violations), Arc::clone(hook));
    OpenCheck(Arc::new(move |open: &OpenBody| {
        let hook = hook.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(hook) = hook {
            hook(open, me);
        }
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
    pub(crate) async fn start(shards: &str, moves: &str) -> World {
        World::start_in(Arc::new(private_dir()), true, shards, moves).await
    }

    /// The router in `parent`; with `fresh` it makes the root, the apps and the fake binary first, else it is the next
    /// start of the router of that directory (on a new clock). As `serve`, the start reaps the shards of an earlier
    /// router, gives each org directory back and resumes each operation with no end.
    pub(crate) async fn start_in(parent: Arc<tempfile::TempDir>, fresh: bool, shards: &str, moves: &str) -> World {
        let root = parent.path().join("root");
        let app = parent.path().join("app");
        let other_app = parent.path().join("other-app");
        let bin = parent.path().join("ferrobase");
        if fresh {
            std::fs::create_dir(&app).unwrap();
            std::fs::create_dir(&other_app).unwrap();
            fake_bin(parent.path(), "ferrobase", &FAKE.replace("FAKE_ID", FAKE_ID));
        }
        let clock = TestClock::at(1_000_000);
        let timer: Arc<dyn Timer> = Arc::new(clock.clone());
        let text = format!(
            "[router]\nbaseDomain = \"example.test\"\npublicScheme = \"http\"\npublicPort = 8080\nferrobaseBin = \"{}\"\n\n\
             [router.http]\nbind = \"127.0.0.1:0\"\n\n[router.moves]\n{moves}\n\n[apps]\none = \"{}\"\ntwo = \"{}\"\n\n\
             [plans.shared]\nshared = true\nset = {{ \"files.maxUploadMb\" = \"5\" }}\n\n\
             [plans.bigger]\nshared = true\nset = {{ \"files.maxUploadMb\" = \"50\" }}\n\n\
             [plans.solo]\nshared = false\nset = {{ \"files.maxUploadMb\" = \"5\" }}\n\n\
             [plans.large]\nshared = true\nset = {{ \"serverCode.sharedIdleRuntimes\" = \"4\" }}\n\n\
             [shards]\n{shards}\n",
            bin.display(),
            app.display(),
            other_app.display(),
        );
        let settings = Arc::new(RouterSettings::parse(root.clone(), &text).unwrap());
        if fresh {
            std::fs::create_dir(&root).unwrap();
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
            private_file(&root.join("router.toml"), &text);
            private_file(&root.join("operator.env"), &format!("FERROBASE_TEST_VALUE={SECRET}\n"));
        }
        Root::check(&root, PrivMode::Direct).unwrap();
        let privileged = Arc::new(Privileged::Direct(Direct::with(&root, &bin, None, Arc::clone(&timer)).unwrap()));
        privileged.reap().await.unwrap();
        let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer)).unwrap();
        let store = Store::open_file(&parent.path().join("router.sqlite")).unwrap();
        let builds =
            Builds::start(Arc::clone(&settings), Arc::clone(&privileged), shards.clone(), store.clone(), Arc::clone(&timer)).await.unwrap();
        let placement = Placement::new(&settings, shards.clone(), BINARY, Arc::clone(&timer));
        let lifecycle = Lifecycle::new(
            Arc::clone(&settings),
            store.clone(),
            placement,
            builds.clone(),
            Arc::clone(&privileged),
            shards.clone(),
            Arc::clone(&timer),
        );
        lifecycle.give_back_all().await.unwrap();
        let template = Arc::new(Mutex::new(Template::default()));
        let open_hook: Arc<Mutex<Option<OpenHook>>> = Arc::new(Mutex::new(None));
        let attached: Arc<Mutex<Vec<Arc<Attached>>>> = Arc::new(Mutex::new(Vec::new()));
        let journal = Arc::new(Mutex::new(Vec::new()));
        let violations = Arc::new(Mutex::new(Vec::new()));
        let (counter, count) = watch::channel(0usize);
        {
            let (template, attached, timer) = (Arc::clone(&template), Arc::clone(&attached), Arc::clone(&timer));
            let (journal, violations, hook) = (Arc::clone(&journal), Arc::clone(&violations), Arc::clone(&open_hook));
            shards.on_ready(Arc::new(move |handle: &ShardHandle| {
                let fake = FakeShard::bind(&handle.config, &handle.http, &handle.listen, Arc::clone(&timer)).unwrap();
                let check = open_check(&attached, &violations, &hook, handle.generation);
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
                    if let Some((org, refusal)) = template.refuse_org_next.pop_front() {
                        state.refuse_open.insert(org, refusal);
                    }
                    state.refuse_set = template.refuse_set.clone();
                    state.drop_open = std::mem::take(&mut template.drop_open_next);
                    state.close_gate = template.close_gate.clone();
                }
                attached.push(Arc::new(Attached { handle: handle.clone(), fake }));
                counter.send_replace(attached.len());
            }));
        }
        let ops = OrgOps::new(
            lifecycle.clone(),
            store.clone(),
            builds.clone(),
            Arc::clone(&privileged),
            Arc::clone(&settings),
            Arc::clone(&timer),
        );
        guarded(ops.resume(&[])).await;
        World {
            parent,
            root,
            clock,
            timer,
            settings,
            store,
            lifecycle,
            ops,
            builds,
            privileged,
            template,
            open_hook,
            attached,
            count,
            journal,
            violations,
        }
    }

    /// Sets the open hook of the fakes: `hook` runs at each open that a fake gets, before the open is recorded.
    fn on_open(&self, hook: impl Fn(&OpenBody, u64) + Send + Sync + 'static) {
        *self.open_hook.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(hook));
    }

    /// Sets an open hook that makes the first open from now on a failed open of the target: it writes half a main
    /// database and its `-wal`, `-shm` and `-journal` files ([`half_open`]). The hook records, for each open, the
    /// generation of its shard and the bytes of `db/data.sqlite` when the open came (before the half write).
    fn half_first_open(&self) -> Arc<Mutex<Vec<OpenSeen>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        self.on_open(move |open, generation| {
            let db = open.data.join("db");
            let mut seen = recorded.lock().unwrap_or_else(PoisonError::into_inner);
            seen.push((generation, std::fs::read(db.join("data.sqlite")).ok()));
            if seen.len() == 1 {
                half_open(&db);
            }
        });
        seen
    }

    /// The directory `orgs/<slug>/data/db/`.
    pub(crate) fn db(&self, slug: &str) -> PathBuf {
        self.root.join("orgs").join(slug).join("data").join("db")
    }

    /// The id of the last `move` operation of `slug`.
    pub(crate) async fn move_id(&self, slug: &str) -> i64 {
        let row = self.store.org_by_slug(slug).await.unwrap().unwrap();
        self.store.operations(&row.id).await.unwrap().into_iter().rev().find(|op| op.kind == "move").expect("a move row").id
    }

    /// Makes the org `slug` of `plan`, `active`, with a valid build: the key `key_for(n)` and the hash of its org files.
    pub(crate) async fn ready(&self, slug: &str, plan: &str, n: u8) {
        self.ready_in(slug, plan, "one", n).await;
    }

    /// [`World::ready`] of the app `app`.
    pub(crate) async fn ready_in(&self, slug: &str, plan: &str, app: &str, n: u8) {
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

    /// The next new fake refuses each of its opens with `status` and `code`.
    pub(crate) fn refuse_next_open(&self, status: u16, code: &str) {
        self.template().refuse_next_open.push_back((status, code.to_string()));
    }

    /// The `i`th shard that started (from 0), after it started.
    pub(crate) async fn shard(&self, i: usize) -> Arc<Attached> {
        let mut count = self.count.clone();
        tokio::time::timeout(HANG_GUARD, count.wait_for(|count| *count > i)).await.expect("the shard started").unwrap();
        Arc::clone(&self.attached.lock().unwrap_or_else(PoisonError::into_inner)[i])
    }

    /// The count of shards that started.
    pub(crate) fn started(&self) -> usize {
        self.attached.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// `get` of `slug`, with the hang guard.
    pub(crate) async fn get(&self, slug: &str) -> Result<OrgRequest, GetError> {
        tokio::time::timeout(HANG_GUARD, self.lifecycle.get(slug)).await.expect("the get ended")
    }

    /// Opens `slug` with one request, and gives the generation of its shard.
    pub(crate) async fn open(&self, slug: &str) -> u64 {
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
    pub(crate) fn journal_of(&self, org: &str) -> Vec<String> {
        let suffix = format!(" {org}");
        self.journal.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|line| line.ends_with(&suffix)).cloned().collect()
    }

    /// The breaches of checklist 2.
    pub(crate) fn violations(&self) -> Vec<String> {
        self.violations.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The operations of the org `slug`: the kind, the state and whether it ended.
    pub(crate) async fn operations(&self, slug: &str) -> Vec<(String, String, bool)> {
        let row = self.store.org_by_slug(slug).await.unwrap().unwrap();
        self.store.operations(&row.id).await.unwrap().into_iter().map(|op| (op.kind, op.state, op.ended_at.is_some())).collect()
    }

    /// The generation of the shard of the open org `slug`, or `None` when it is not open.
    pub(crate) fn open_in(&self, slug: &str) -> Option<u64> {
        match self.lifecycle.route_state(slug) {
            RouteState::Open(handle) => Some(handle.generation),
            _ => None,
        }
    }
}

/// One operation row of the tests.
pub(crate) fn op(kind: &str, state: &str, ended: bool) -> (String, String, bool) {
    (kind.to_string(), state.to_string(), ended)
}

/// Ends `work` and gives its value, or `None` when `task` ended first (the step that the test waits for did not come):
/// the caller asserts on it, so a missing step is a failed assertion, not the hang guard.
pub(crate) async fn until<T, W>(task: &mut tokio::task::JoinHandle<T>, work: impl std::future::Future<Output = W>) -> Option<W> {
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
pub(crate) async fn joined<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(HANG_GUARD, task).await.expect("the task ended").unwrap()
}

/// `work` with the hang guard.
pub(crate) async fn guarded<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, work).await.expect("the step came")
}

/// Waits for the first lifecycle event that `pick` takes.
pub(crate) async fn life_event(events: &mut broadcast::Receiver<LifeEvent>, pick: impl Fn(&LifeEvent) -> bool) -> LifeEvent {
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

/// V1 with the memory count of a shard: a named shard below its cap whose `shard.memoryMb` does not hold the org is
/// refused before the row and before read-only. The shard holds two orgs of the default sizes (the plan `shared`), as
/// `cap = 2` needs. An org of the plan `large` keeps more idle runtimes, so it counts more, and the shard does not hold
/// one of each. A shared thread of 320 MiB holds 4 places. Mutation: `fits` counts no memory → another error, after the
/// check.
#[tokio::test]
async fn v1_a_named_shard_with_no_memory_room() {
    let thread = "\"shard.org.sharedThreadMemoryMb\" = \"320\"\n";
    let minimal = format!(
        "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"/bin/f\"\n[router.http]\nbind = \"127.0.0.1:0\"\n[shards.set]\n{thread}"
    );
    let room = 2 * RouterSettings::parse(PathBuf::from("/r"), &minimal).unwrap().shards.org_memory_mb();
    let world = World::start(&format!("cap = 2\n[shards.set]\n\"shard.memoryMb\" = \"{room}\"\n{thread}"), "").await;
    for (n, (slug, plan)) in [("a", "large"), ("b", "shared")].into_iter().enumerate() {
        world.ready(slug, plan, u8::try_from(n).unwrap() + 1).await;
        world.open(slug).await;
    }
    let (s0, s1) = (world.shard(0).await, world.shard(1).await);
    let moved = world.lifecycle.move_org("b", Target::Shard(s0.handle.name.clone())).await;
    assert_eq!(moved, Err(MoveError::WrongShard), "the memory of the shard does not hold the org");
    assert_eq!(s1.fake.state().read_only, Vec::<(String, bool)>::new(), "no read-only for a refused target");
    assert_eq!(world.operations("b").await, Vec::<(String, String, bool)>::new(), "no row for a refused target");
    assert_eq!(world.open_in("b"), Some(s1.handle.generation));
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
    let drain_end = world.clock.now_ms() + i64::try_from(DRAIN.as_millis()).unwrap();
    // A close that does not wait comes before the move sleeps: then the assertion fails (not the hang guard).
    let closed_early = guarded(async {
        tokio::select! {
            biased;
            () = s0.fake.closes_came(1) => true,
            () = world.clock.sleeping_until(drain_end) => false,
        }
    })
    .await;
    assert!(!closed_early, "no close before the bound");
    assert_eq!(s0.fake.state().closes.len(), 0, "no close before the bound");
    world.clock.advance(DRAIN);
    assert_eq!(joined(task).await, Ok(MoveOutcome::Done));
    assert_eq!(s0.fake.state().closes.len(), 1);
    drop(early);
}

// ---------------------------------------------------------------------------------------------------------------------
// A failed open in the target.

/// Ruling 24: when the open in T fails after the close, the org opens again in a shard of its key (not T), and the
/// outcome is `Reverted`; the row ends `reverted` (the restore of the snapshot: `v5_reverted`).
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

// ---------------------------------------------------------------------------------------------------------------------
// V5 the revert restores the snapshot.

/// The bytes that a failed open in the target leaves in the main database (carry 6).
const HALF: &[u8] = b"half a database of the failed open";

/// The files that [`half_open`] writes into `db/`.
const HALF_FILES: [&str; 4] = ["data.sqlite", "data.sqlite-journal", "data.sqlite-shm", "data.sqlite-wal"];

/// What a failed open of the target can leave (carry 6): half a main database, and a `-wal`, `-shm` and `-journal` file
/// of it in `db`.
fn half_open(db: &Path) {
    std::fs::create_dir_all(db).unwrap();
    for name in HALF_FILES {
        let bytes: &[u8] = if name == "data.sqlite" { HALF } else { name.as_bytes() };
        std::fs::write(db.join(name), bytes).unwrap();
    }
}

/// The names of the entries of `dir`, as a set; an empty set when it does not exist.
fn names_in(dir: &Path) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return BTreeSet::new() };
    entries.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

/// A set of names.
fn set_of(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

/// V5 (ruling 24; carries 3 and 6): the open in T fails after it wrote half a database and a WAL. The router removes the
/// `-wal`, `-shm` and `-journal` files, writes the snapshot's main database back, and only then opens the org again in a
/// shard of its key (not T); the outcome is `Reverted`, and the snapshot stays in `control/deploy/a/move-<id>/` (0700).
#[tokio::test]
async fn v5_reverted() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    world.template().refuse_org_next.push_back(("a".to_string(), (500, "open_failed".to_string())));
    let seen = world.half_first_open();
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Reverted));
    let s1 = world.shard(1).await;
    let db = world.db("a");
    assert_eq!(std::fs::read(db.join("data.sqlite")).unwrap(), FAKE_SNAPSHOT, "the main database is the snapshot's");
    assert_eq!(names_in(&db), set_of(&["data.sqlite"]), "no -wal, -shm or -journal file of the failed open stays");
    let seen = seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(seen.len(), 2, "the open in T and the second open: {seen:?}");
    assert_eq!(seen[0].0, s1.handle.generation, "the first open is the one in T");
    assert_eq!(seen[1].1.as_deref(), Some(FAKE_SNAPSHOT), "the second open came after the restore");
    assert_ne!(seen[1].0, s1.handle.generation, "the second open is not in T");
    assert_eq!(world.open_in("a"), Some(seen[1].0));
    let kept = snapshot_dir(&world.root, "a", world.move_id("a").await);
    assert_eq!(mode_of(&kept), 0o700, "the snapshot directory is 0700");
    assert_eq!(names_in(&kept), set_of(&["data.sqlite"]));
    assert_eq!(std::fs::read(kept.join("data.sqlite")).unwrap(), FAKE_SNAPSHOT, "the snapshot is kept after a revert");
    assert_eq!(world.operations("a").await, [op("move", "reverted", true)]);
    assert_eq!(world.violations(), Vec::<String>::new());
}

/// V5 (ruling 24; carries 1 and 2): a `done` move deletes its snapshot; each open makes `orgs/<slug>/tmp/move/` again,
/// empty and 0700 (the fake refuses a snapshot into any other directory, as the shard does).
#[tokio::test]
async fn v5_a_done_move_deletes_its_snapshot() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Done));
    let snapshot = snapshot_dir(&world.root, "a", world.move_id("a").await);
    assert!(std::fs::symlink_metadata(&snapshot).is_err(), "the snapshot of a done move is deleted: {}", snapshot.display());
    let fresh = world.root.join("orgs").join("a").join("tmp").join("move");
    assert_eq!(mode_of(&fresh), 0o700);
    assert_eq!(names_in(&fresh), BTreeSet::new(), "the open in T made the directory of the next snapshot again, empty");
}

/// V5 (carry 1, ruling 24 (b)): a `tmp/move/` that is not empty (a cut move left it) is made again empty at the open, so
/// the snapshot of the next move passes the check of the shard. The twin is `v1_order`.
#[tokio::test]
async fn v5_a_move_directory_that_is_not_empty_is_made_again() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    let stale = world.root.join("orgs").join("a").join("tmp").join("move");
    std::fs::create_dir_all(stale.join("deeper")).unwrap();
    std::fs::write(stale.join("data.sqlite"), "an old snapshot").unwrap();
    // The right mode and user: only its entries make the directory wrong.
    std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o700)).unwrap();
    world.open("a").await;
    assert_eq!(names_in(&stale), BTreeSet::new());
    assert_eq!(mode_of(&stale), 0o700);
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Done));
}

/// V5 (ruling 24): the snapshot of a `reverted` move stays for `SNAPSHOT_KEEP` (7 days) after the end of the move, and
/// the sweep deletes it then, not before.
#[tokio::test]
async fn v5_the_snapshot_of_a_revert_stays_seven_days() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    world.template().refuse_org_next.push_back(("a".to_string(), (500, "open_failed".to_string())));
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Reverted));
    let kept = snapshot_dir(&world.root, "a", world.move_id("a").await);
    assert_eq!(world.lifecycle.sweep_snapshots().await, 0);
    world.clock.advance(SNAPSHOT_KEEP - Duration::from_millis(1));
    assert_eq!(world.lifecycle.sweep_snapshots().await, 0, "the snapshot stays until its time is over");
    assert!(kept.is_dir());
    world.clock.advance(Duration::from_millis(1));
    assert_eq!(world.lifecycle.sweep_snapshots().await, 1, "the sweep deletes the snapshot after 7 days");
    assert!(std::fs::symlink_metadata(&kept).is_err());
}

// ---------------------------------------------------------------------------------------------------------------------
// V6 the restore writes only the listed files.

/// V6 (checklist 15): a snapshot that holds a file `x` that its answer does not name is not restored: nothing is
/// written into `db/` (no `x`, the files of the failed open stay as they are), and the org stays unavailable with the
/// row `restoring`. The twin is `v5_reverted`.
#[tokio::test]
async fn v6_restore_writes_only_listed_files() {
    let capture = Capturing::start();
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let s0 = world.shard(0).await;
    {
        let mut state = s0.fake.state();
        let files = [("data.sqlite", FAKE_SNAPSHOT.to_vec()), ("x", b"a file of no database".to_vec())];
        state.snapshot_files = Some(files.into_iter().map(|(name, bytes)| (name.to_string(), bytes)).collect());
        // The answer names a file that a restore does not write: the restore fails closed. (A file that the answer does
        // not name is removed from the kept snapshot: `m4_the_kept_snapshot_holds_only_the_listed_databases`.)
        state.snapshot_answer = Some(vec!["data.sqlite".to_string(), "x".to_string()]);
    }
    world.template().refuse_org_next.push_back(("a".to_string(), (500, "open_failed".to_string())));
    world.half_first_open();
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Err(MoveError::Unavailable));
    let db = world.db("a");
    assert_eq!(names_in(&db), set_of(&HALF_FILES), "the restore wrote nothing and removed nothing");
    assert_eq!(std::fs::read(db.join("data.sqlite")).unwrap(), HALF);
    assert_eq!(world.operations("a").await, [op("move", "restoring", false)]);
    assert!(matches!(world.get("a").await, Err(GetError::Unavailable { .. })), "the org is unavailable");
    move_error_line(&capture, "unavailable until its restore ends", 1);
}

/// V6 (checklist 15): a snapshot whose `logs.sqlite` is a symbolic link to a file outside is not restored and the link
/// is not followed: `db/` gets no `logs.sqlite`, and the file outside is as it was. The twin is `v5_reverted`.
#[tokio::test]
async fn v6_a_link_in_the_snapshot_is_not_followed() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let outside = world.parent.path().join("outside");
    std::fs::write(&outside, "a file outside the snapshot").unwrap();
    let s0 = world.shard(0).await;
    {
        let mut state = s0.fake.state();
        state.snapshot_links.insert("logs.sqlite".to_string(), outside.clone());
        state.snapshot_answer = Some(vec!["data.sqlite".to_string(), "logs.sqlite".to_string()]);
    }
    world.template().refuse_org_next.push_back(("a".to_string(), (500, "open_failed".to_string())));
    world.half_first_open();
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Err(MoveError::Unavailable));
    let db = world.db("a");
    assert_eq!(names_in(&db), set_of(&HALF_FILES), "no logs.sqlite, and nothing removed");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "a file outside the snapshot");
    assert_eq!(world.operations("a").await, [op("move", "restoring", false)]);
}

/// The files of [`restore_scene`]: an org directory with the files of a failed open in `data/db/`, and a snapshot
/// directory (0700) with a main database and a log database.
struct RestoreScene {
    dir: tempfile::TempDir,
    org: PathBuf,
    snap: PathBuf,
}

impl RestoreScene {
    fn db(&self) -> PathBuf {
        self.org.join("data").join("db")
    }

    /// Each file below the directory of the scene with its bytes, and each link with its target.
    fn tree(&self) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        let mut stack = vec![self.dir.path().to_path_buf()];
        while let Some(at) = stack.pop() {
            for entry in std::fs::read_dir(&at).unwrap() {
                let path = entry.unwrap().path();
                let meta = std::fs::symlink_metadata(&path).unwrap();
                if meta.file_type().is_symlink() {
                    out.insert(path.clone(), std::fs::read_link(&path).unwrap().into_os_string().into_encoded_bytes());
                } else if meta.is_dir() {
                    out.insert(path.clone(), Vec::new());
                    stack.push(path);
                } else {
                    out.insert(path.clone(), std::fs::read(&path).unwrap());
                }
            }
        }
        out
    }
}

/// A new [`RestoreScene`].
fn restore_scene() -> RestoreScene {
    let dir = private_dir();
    let org = dir.path().join("org");
    half_open(&org.join("data").join("db"));
    let snap = dir.path().join("snap");
    std::fs::create_dir(&snap).unwrap();
    std::fs::set_permissions(&snap, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(snap.join("data.sqlite"), FAKE_SNAPSHOT).unwrap();
    std::fs::write(snap.join("logs.sqlite"), "the log database").unwrap();
    RestoreScene { dir, org, snap }
}

/// The names `names` as the file list of a snapshot answer.
fn listed(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

/// V6 (ruling 24, checklist 27): the restore removes the `-wal`, `-shm` and `-journal` files of each restored database
/// first, then writes each file into a temp file, syncs it, renames it, and syncs `db/`. The temp files do not stay.
#[test]
fn v6_the_order_of_a_restore() {
    let scene = restore_scene();
    let mut steps = Vec::new();
    restore_snapshot_traced(&scene.org, &scene.snap, &listed(&["data.sqlite", "logs.sqlite"]), &mut steps).unwrap();
    let removed = |name: &str| RestoreStep::Removed(name.to_string());
    let want = [
        removed("data.sqlite-wal"),
        removed("data.sqlite-shm"),
        removed("data.sqlite-journal"),
        RestoreStep::SyncedDir,
        RestoreStep::SyncedFile("data.sqlite".to_string()),
        RestoreStep::Renamed("data.sqlite".to_string()),
        RestoreStep::SyncedFile("logs.sqlite".to_string()),
        RestoreStep::Renamed("logs.sqlite".to_string()),
        RestoreStep::SyncedDir,
    ];
    assert_eq!(steps, want);
    assert_eq!(names_in(&scene.db()), set_of(&["data.sqlite", "logs.sqlite"]), "no -wal, -shm, -journal or temp file stays");
    assert_eq!(std::fs::read(scene.db().join("data.sqlite")).unwrap(), FAKE_SNAPSHOT);
    assert_eq!(std::fs::read_to_string(scene.db().join("logs.sqlite")).unwrap(), "the log database");
}

/// V6 (checklist 15, 27): each snapshot that a check refuses fails the restore closed: no file below the scene changes
/// (also not the target of a link). The twin is `v6_the_order_of_a_restore`.
#[test]
fn v6_the_restore_refuses_each_bad_snapshot() {
    type Change = fn(&RestoreScene);
    let both = ["data.sqlite", "logs.sqlite"];
    let cases: [(&str, &[&str], Change); 11] = [
        ("an extra file", &["data.sqlite"], |_| {}),
        ("a listed file that is a link", &both, |scene| {
            std::fs::remove_file(scene.snap.join("logs.sqlite")).unwrap();
            std::os::unix::fs::symlink(scene.dir.path().join("outside"), scene.snap.join("logs.sqlite")).unwrap();
            std::fs::write(scene.dir.path().join("outside"), "outside").unwrap();
        }),
        ("a name outside the list", &["data.sqlite", "logs.sqlite", "secret.key"], |scene| {
            std::fs::write(scene.snap.join("secret.key"), "a key").unwrap();
        }),
        ("a name with a path", &["data.sqlite", "../escape"], |scene| std::fs::remove_file(scene.snap.join("logs.sqlite")).unwrap()),
        ("no main database", &["logs.sqlite"], |scene| std::fs::remove_file(scene.snap.join("data.sqlite")).unwrap()),
        ("a listed file that is absent", &both, |scene| std::fs::remove_file(scene.snap.join("logs.sqlite")).unwrap()),
        ("a name twice", &["data.sqlite", "data.sqlite", "logs.sqlite"], |_| {}),
        ("a snapshot directory of mode 0755", &both, |scene| {
            std::fs::set_permissions(&scene.snap, std::fs::Permissions::from_mode(0o755)).unwrap();
        }),
        ("a link in place of db/", &both, |scene| {
            let elsewhere = scene.dir.path().join("elsewhere");
            std::fs::create_dir(&elsewhere).unwrap();
            std::fs::rename(scene.db(), scene.dir.path().join("old-db")).unwrap();
            std::os::unix::fs::symlink(&elsewhere, scene.db()).unwrap();
        }),
        ("a link in place of the snapshot directory", &both, |scene| {
            std::fs::rename(&scene.snap, scene.dir.path().join("real-snap")).unwrap();
            std::os::unix::fs::symlink(scene.dir.path().join("real-snap"), &scene.snap).unwrap();
        }),
        // M5: a second name of the same file (a hard link that a shard made to a file outside the snapshot).
        ("a listed file with a second hard link", &both, |scene| {
            std::fs::hard_link(scene.snap.join("data.sqlite"), scene.dir.path().join("second-name")).unwrap();
        }),
    ];
    for (what, files, change) in cases {
        let scene = restore_scene();
        change(&scene);
        let before = scene.tree();
        let restored = restore_snapshot(&scene.org, &scene.snap, &listed(files));
        assert!(restored.is_err(), "{what}: the restore is refused");
        assert!(scene.tree() == before, "{what}: no file changed");
    }
}

/// A failed open in T and a failed second open: the move gives `Unavailable`; the org is unavailable (a request gets
/// `Unavailable`, not an open), the row stays `restoring`, and the move writes one `error` line (V7, checklist 34). The
/// snapshot was written back before the second open. Each open came only after S answered the close (checklist 2).
/// The twin is `v_a_failed_target_open_opens_the_org_again`.
#[tokio::test]
async fn v7_restore_fails() {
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
    assert!(matches!(world.get("a").await, Err(GetError::Unavailable { .. })), "the org is unavailable");
    assert_eq!(world.operations("a").await, [op("move", "restoring", false)]);
    assert_eq!(std::fs::read(world.db("a").join("data.sqlite")).unwrap(), FAKE_SNAPSHOT, "the restore ran before the second open");
    let journal = world.journal_of("a");
    let closed = at(&journal, "s0 closed a");
    // The first line is the open before the move.
    let later: Vec<usize> = journal.iter().enumerate().skip(1).filter(|(_, line)| line.ends_with(" open a")).map(|(i, _)| i).collect();
    assert!(!later.is_empty(), "the move tried to open the org: {journal:?}");
    assert!(later.iter().all(|i| *i > closed), "each open came after the close answered: {journal:?}");
    assert!(world.lifecycle.shard_list().into_iter().all(|shard| !shard.orgs.contains("a")), "no shard holds the org");
    assert_eq!(world.violations(), Vec::<String>::new());
    move_error_line(&capture, "unavailable until its restore ends", 2);
}

/// V7 (ruling 24): the retry of the failed restores (as the start of the router does) restores the snapshot again and
/// opens the org when the shards open it again; the row ends `reverted`. The twin is `v7_restore_fails`.
#[tokio::test]
async fn v7_the_retry_opens_the_org_again() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let s0 = world.shard(0).await;
    s0.fake.state().refuse_open.insert("a".to_string(), (500, "open_failed".to_string()));
    for _ in 0..2 {
        world.template().refuse_next_open.push_back((500, "open_failed".to_string()));
    }
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Err(MoveError::Unavailable));
    // S and T answered `open_failed`, so each is excluded for the org until it ends: the retry opens it in a new shard.
    world.template().refuse_next_open.clear();
    std::fs::write(world.db("a").join("data.sqlite"), HALF).unwrap();
    let admin = Admin::start(world.store.clone(), &world.settings, Arc::new(world.ops.clone()), Arc::clone(&world.timer)).await.unwrap();
    assert_eq!(guarded(admin.retry_restores()).await, ["a"]);
    assert_eq!(world.operations("a").await, [op("move", "reverted", true)]);
    assert_eq!(std::fs::read(world.db("a").join("data.sqlite")).unwrap(), FAKE_SNAPSHOT, "the retry restored the snapshot again");
    let s2 = world.shard(2).await;
    assert_eq!(world.open_in("a"), Some(s2.handle.generation));
    assert_ne!(s2.handle.generation, s0.handle.generation);
    assert_eq!(world.violations(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------------------------------------
// V8 a move that a stop of the router cut.

/// V8 (checklist 23): a router that stops after the close in S (here: at the open in T, before the directory goes to
/// T) leaves the row `closed` and the snapshot below `control/deploy/`. The next start writes the snapshot back (over
/// what the data directory holds then, and with no `-wal` of it) and opens the org; the row ends `reverted`.
#[test]
fn v8_a_cut_after_the_close_restores_and_reopens() {
    let parent = Arc::new(private_dir());
    let first = runtime();
    let id = first.block_on(async {
        let world = World::start_in(Arc::clone(&parent), true, "cap = 3\n", "").await;
        world.ready("a", "shared", 1).await;
        world.open("a").await;
        let mut events = world.lifecycle.events();
        world.lifecycle.give_gate(Arc::new(Semaphore::new(0)));
        let mut task = world.spawn_move("a", Target::Placement);
        let before_give = |event: &LifeEvent| matches!(event, LifeEvent::BeforeGive { slug, .. } if slug == "a");
        assert!(until(&mut task, life_event(&mut events, before_give)).await.is_some(), "the move came to the open in T");
        assert_eq!(world.operations("a").await, [op("move", "closed", false)], "the row says that S closed the org");
        world.move_id("a").await
    });
    // The stop: the end of the runtime ends the move at its gate, and kills the shards.
    first.shutdown_background();
    wait_stopped_children(parent.path());
    let db = parent.path().join("root/orgs/a/data/db");
    half_open(&db);
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Arc::clone(&parent), false, "cap = 3\n", "").await;
        assert_eq!(world.operations("a").await, [op("move", "reverted", true)]);
        assert_eq!(std::fs::read(db.join("data.sqlite")).unwrap(), FAKE_SNAPSHOT, "the start wrote the snapshot back");
        assert_eq!(names_in(&db), set_of(&["data.sqlite"]));
        assert!(world.open_in("a").is_some(), "the start opened the org again");
        assert!(snapshot_dir(&world.root, "a", id).is_dir(), "the snapshot of a revert stays");
    });
}

/// V8 (checklist 23): a router that stops after read-only went on and before the close: the shard ended with the stop,
/// so the data never changed after read-only. The next start restores nothing (the data directory stays as it is),
/// sends no read-only to any shard, and ends the row; the next request opens the org.
#[test]
fn v8_a_cut_after_read_only_restores_nothing() {
    let parent = Arc::new(private_dir());
    let first = runtime();
    first.block_on(async {
        let world = World::start_in(Arc::clone(&parent), true, "cap = 3\n", "").await;
        world.ready("a", "shared", 1).await;
        world.open("a").await;
        let s0 = world.shard(0).await;
        s0.fake.state().read_only_gate = Some(Arc::new(Semaphore::new(0)));
        let mut task = world.spawn_move("a", Target::Placement);
        assert!(until(&mut task, s0.fake.read_only_came(1)).await.is_some(), "read-only came");
        assert_eq!(world.operations("a").await, [op("move", "started", false)]);
    });
    first.shutdown_background();
    wait_stopped_children(parent.path());
    let db = parent.path().join("root/orgs/a/data/db");
    std::fs::create_dir_all(&db).unwrap();
    std::fs::write(db.join("data.sqlite"), "the live data").unwrap();
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Arc::clone(&parent), false, "cap = 3\n", "").await;
        assert_eq!(world.operations("a").await, [op("move", "kept_old", true)]);
        assert_eq!(std::fs::read_to_string(db.join("data.sqlite")).unwrap(), "the live data", "nothing was restored");
        assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
        assert_eq!(world.started(), 0, "no shard started for the resume, so no read-only went to one");
        world.open("a").await;
        assert_eq!(world.open_in("a"), Some(world.shard(0).await.handle.generation), "the next request opens the org");
    });
}

/// V8 (checklist 23): a `move` row with no end in the state `started` while its org is open in a shard that runs (the
/// end of a move that the store did not write): the resume turns read-only off in that shard and ends the row; the org
/// stays open there. The twin, with no shard that runs, is `v8_a_cut_after_read_only_restores_nothing`.
#[tokio::test]
async fn v8_a_started_row_with_its_shard_running_turns_read_only_off() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    let source = world.open("a").await;
    let s0 = world.shard(0).await;
    let row = world.store.org_by_slug("a").await.unwrap().unwrap();
    world.store.start_operation(&row.id, "move", world.clock.now_ms()).await.unwrap();
    guarded(world.ops.resume(&[])).await;
    assert_eq!(s0.fake.state().read_only, [("a".to_string(), false)], "read-only went off in the shard that runs");
    assert_eq!(world.operations("a").await, [op("move", "kept_old", true)]);
    assert_eq!(world.open_in("a"), Some(source));
}

// ---------------------------------------------------------------------------------------------------------------------
// V-E1 real shards.

/// V-E1 (ruling 24): a move of a real org between two real shards. A row written in S is readable in T after the move;
/// a write while read-only is on gets the core's read-only answer through the router, and after read-only goes off a
/// write passes (the twin).
#[tokio::test]
async fn v_e1_real_move() {
    let scene = crate::end_to_end::scene(Mode::Direct).await;
    let world = &scene.world;
    let row = crate::end_to_end::write_note(world, "a1", "before-move").await;
    let source = crate::end_to_end::handle_of(world, "a1");
    let client = source.client(Arc::clone(&world.timer));
    guarded(client.read_only("a1", true)).await.unwrap();
    let (status, body) = world.http("a1", "POST", "/api/demo/note", Some(&crate::end_to_end::note("in-read-only"))).await;
    assert_eq!(status, 503, "the core's read-only answer: {body}");
    assert!(body.contains("read_only"), "the core's read-only code: {body}");
    guarded(client.read_only("a1", false)).await.unwrap();
    let passed = crate::end_to_end::write_note(world, "a1", "writable").await;
    assert_eq!(guarded(world.lifecycle.move_org("a1", Target::Placement)).await, Ok(MoveOutcome::Done));
    let target = crate::end_to_end::handle_of(world, "a1");
    assert_ne!(target.generation, source.generation, "the org is in another shard");
    let (_, rows) = crate::end_to_end::watch(&scene, "a1").await;
    assert_eq!(rows, BTreeSet::from([row, passed]), "T reads the rows that S wrote, and not the refused one");
    crate::end_to_end::write_note(world, "a1", "after-move").await;
}

/// Carry 8: on real shards, `org plan --now` of an open org moves it (the row `move` ends `done`) and `shard drain`
/// moves each org of the shard and then stops it; each org keeps its rows.
#[tokio::test]
async fn v_e1_plan_now_and_drain_on_real_shards() {
    let scene = crate::end_to_end::scene(Mode::Direct).await;
    let world = &scene.world;
    let mut rows = std::collections::BTreeMap::new();
    for slug in crate::end_to_end::SHARED {
        rows.insert(slug, crate::end_to_end::write_note(world, slug, &format!("r-{slug}")).await);
    }
    let shared = crate::end_to_end::handle_of(world, "a1");
    world.run(AdminOp::OrgPlan { slug: "a2".into(), plan: "backed".into(), now: true }).await.unwrap();
    let a2 = world.store.org_by_slug("a2").await.unwrap().unwrap();
    let moves: Vec<String> =
        world.store.operations(&a2.id).await.unwrap().into_iter().filter(|op| op.kind == "move").map(|op| op.state).collect();
    assert_eq!(moves, ["done"], "the plan change of an open org is a move");
    let drained = world.run(AdminOp::ShardDrain { name: shared.name.clone() }).await.unwrap();
    assert_eq!(drained["stopped"], true, "the drained shard stops: {drained}");
    guarded(shared.ended()).await;
    for slug in crate::end_to_end::SHARED {
        assert_ne!(crate::end_to_end::handle_of(world, slug).generation, shared.generation, "{slug} left the drained shard");
        let (_, seen) = crate::end_to_end::watch(&scene, slug).await;
        assert_eq!(seen, BTreeSet::from([rows[slug].clone()]), "{slug} keeps its rows");
    }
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

// ---------------------------------------------------------------------------------------------------------------------
// Fix round 1 of Task 9b.

/// The bodies of the opens of `slug` in all the fakes, with the generation of each shard.
fn opens_of(world: &World, slug: &str) -> Vec<(u64, OpenBody)> {
    let shards = world.attached.lock().unwrap_or_else(PoisonError::into_inner).clone();
    shards
        .iter()
        .flat_map(|one| {
            let generation = one.handle.generation;
            one.fake.state().opens.clone().into_iter().filter(|open| open.org == slug).map(move |open| (generation, open))
        })
        .collect()
}

/// The upload limit of the plan of an open: `5` for `shared`, `50` for `bigger`.
fn upload_mb(open: &OpenBody) -> Option<&str> {
    open.set.get("files.maxUploadMb").map(String::as_str)
}

/// Makes `slug` of the plan `shared` with a stale hash and opens it: its first open builds, so its build is a real build
/// of the plan `shared` below `builds/`. Gives its row after the open.
async fn built_and_open(world: &World, slug: &str) -> ferrobase_router::store::OrgRow {
    world.ready(slug, "shared", 1).await;
    world.store.set_build(slug, &key_for(1), "stale").await.unwrap();
    world.open(slug).await;
    world.store.org_by_slug(slug).await.unwrap().unwrap()
}

/// The number of [`BuildEvent::Running`] events of `slug` that `events` holds now.
fn builds_ran(events: &mut broadcast::Receiver<BuildEvent>, slug: &str) -> usize {
    let mut ran = 0;
    while let Ok(event) = events.try_recv() {
        if matches!(&event, BuildEvent::Running { slug: one } if one == slug) {
            ran += 1;
        }
    }
    ran
}

/// The detail of the last `plan` event of the org `slug`.
async fn last_plan_event(world: &World, slug: &str) -> serde_json::Value {
    let row = world.store.org_by_slug(slug).await.unwrap().unwrap();
    let event = world.store.last_event(&row.id, "plan").await.unwrap().expect("a plan event");
    serde_json::from_str(event.detail.as_deref().unwrap()).unwrap()
}

/// C2 (ruling 24, I1, R2): `org plan --now` of an open org whose open with the new plan fails in each shard. The snapshot
/// is written back and the org opens again with its OLD plan and its OLD build (the row names them again), so the
/// retry does not fail on the plan again. The fake build has a key for each plan: the refused open has the new build,
/// the reopen has the old build again, and no build runs for the reopen. (The shard key has no build key, ruling 44:
/// the build of an open is its `prebuilt`.) The twin is `c2_twin_plan_now_opens_with_the_new_build`.
#[tokio::test]
async fn c2_a_failed_plan_now_reopens_with_the_old_plan_and_build() {
    let world = World::start("cap = 3\n", "").await;
    let old = built_and_open(&world, "a").await;
    let old_prebuilt = opens_of(&world, "a")[0].1.prebuilt.clone();
    let refusal = ("files.maxUploadMb".to_string(), "50".to_string(), (500, "open_failed".to_string()));
    world.shard(0).await.fake.state().refuse_set = Some(refusal.clone());
    world.template().refuse_set = Some(refusal);
    let mut built = world.builds.events();
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    let answer = admin.run(AdminOp::OrgPlan { slug: "a".into(), plan: "bigger".into(), now: true }).await;
    assert!(answer.is_err(), "the new plan did not apply: {answer:?}");
    assert_eq!(world.operations("a").await, [op("move", "reverted", true)]);
    let row = world.store.org_by_slug("a").await.unwrap().unwrap();
    assert_eq!(row.plan, "shared", "the row has the old plan again");
    assert_eq!((&row.build_key, &row.inputs_hash), (&old.build_key, &old.inputs_hash), "the row has the old build again");
    let event = last_plan_event(&world, "a").await;
    assert_eq!((event["plan"].as_str(), event["from"].as_str()), (Some("shared"), Some("bigger")), "R3: {event}");
    assert_eq!(builds_ran(&mut built, "a"), 1, "only the build of the new plan ran; the reopen took the old build");
    let opens = opens_of(&world, "a");
    let refused: Vec<&OpenBody> = opens.iter().map(|(_, open)| open).filter(|open| upload_mb(open) == Some("50")).collect();
    assert_eq!(refused.len(), 1, "one open with the new plan: {opens:?}");
    assert_ne!(refused[0].prebuilt, old_prebuilt, "the refused open has the new build");
    assert_ne!(refused[0].prebuilt.file_name(), old.build_key.as_deref().map(std::ffi::OsStr::new), "a new build key");
    let kept: Vec<&OpenBody> = opens.iter().map(|(_, open)| open).filter(|open| upload_mb(open) == Some("5")).collect();
    assert_eq!(kept.len(), 2, "the first open and the open after the restore: {opens:?}");
    assert!(kept.iter().all(|open| open.prebuilt == old_prebuilt), "each open of the old plan has the old build: {opens:?}");
    assert_eq!(opens.last().map(|(_, open)| upload_mb(open)), Some(Some("5")), "the reopen is the last open");
    assert!(world.open_in("a").is_some(), "the org is open with its old plan");
}

/// The twin of `c2_a_failed_plan_now_reopens_with_the_old_plan_and_build`: with no refusal the move ends `done`, and the
/// org opens with the new plan and its new build (a new build key).
#[tokio::test]
async fn c2_twin_plan_now_opens_with_the_new_build() {
    let world = World::start("cap = 3\n", "").await;
    let old = built_and_open(&world, "a").await;
    let old_prebuilt = opens_of(&world, "a")[0].1.prebuilt.clone();
    let mut built = world.builds.events();
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    admin.run(AdminOp::OrgPlan { slug: "a".into(), plan: "bigger".into(), now: true }).await.unwrap();
    assert_eq!(world.operations("a").await, [op("move", "done", true)]);
    let row = world.store.org_by_slug("a").await.unwrap().unwrap();
    assert_eq!(row.plan, "bigger");
    assert_ne!(row.build_key, old.build_key, "the new build has a new key");
    assert_eq!(builds_ran(&mut built, "a"), 1);
    let opens = opens_of(&world, "a");
    assert_eq!(opens.len(), 2);
    assert_eq!(upload_mb(&opens[1].1), Some("50"));
    assert_eq!(opens[1].1.prebuilt, old_prebuilt.parent().unwrap().join(row.build_key.unwrap()));
}

/// A retry of the restores after a revert that put the old plan back does not say that the plan changed after the move
/// began: nothing changed it. The twin, with that line, is `r1_a_plan_change_during_a_reverted_move_stays`.
#[tokio::test]
async fn c2b_a_retried_restore_of_a_plan_move_says_nothing_of_a_later_plan() {
    ferrobase_testlog::keep_call_sites_open();
    let capture = Capturing::start();
    let world = World::start("cap = 3\n", "").await;
    built_and_open(&world, "a").await;
    let refusal = ("files.maxUploadMb".to_string(), "50".to_string(), (500, "open_failed".to_string()));
    let s0 = world.shard(0).await;
    s0.fake.state().refuse_set = Some(refusal.clone());
    s0.fake.state().refuse_open.insert("a".to_string(), (500, "open_failed".to_string()));
    world.template().refuse_set = Some(refusal);
    for _ in 0..2 {
        world.template().refuse_next_open.push_back((500, "open_failed".to_string()));
    }
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    let answer = admin.run(AdminOp::OrgPlan { slug: "a".into(), plan: "bigger".into(), now: true }).await;
    assert!(answer.is_err(), "{answer:?}");
    assert_eq!(world.operations("a").await, [op("move", "restoring", false)], "the reopen failed too");
    assert_eq!(world.store.org_by_slug("a").await.unwrap().unwrap().plan, "shared", "the old plan is back");

    world.template().refuse_next_open.clear();
    let retry = Admin::start(world.store.clone(), &world.settings, Arc::new(world.ops.clone()), Arc::clone(&world.timer)).await.unwrap();
    assert_eq!(guarded(retry.retry_restores()).await, ["a"]);
    assert_eq!(world.operations("a").await, [op("move", "reverted", true)]);
    let later = capture.all().into_iter().filter(|event| event.message.contains("changed after the move began")).count();
    assert_eq!(later, 0);
}

/// The open in `world` of an org `slug` of the plan `shared` with a request in flight, and the move of it with
/// `Target::Placement` on its own task, which waits for that request (the drain of a move). Gives the request and the
/// move after the snapshot came.
async fn moving_with_a_request(world: &World, slug: &str) -> (OrgRequest, tokio::task::JoinHandle<Result<MoveOutcome, MoveError>>) {
    world.ready(slug, "shared", 1).await;
    let early = world.get(slug).await.unwrap();
    let s0 = world.shard(0).await;
    let mut task = world.spawn_move(slug, Target::Placement);
    assert!(until(&mut task, s0.fake.snapshots_came(1)).await.is_some(), "the snapshot came");
    (early, task)
}

/// R1 (a): `org plan` during the drain of a move that is no plan change, and the open in T fails. The revert does not
/// put the plan before the move back: the plan of the operator stays, with no `reverted` plan event, and the org opens
/// with it. The twin is `r1_twin_a_plan_change_during_a_move_that_ends_done`.
#[tokio::test]
async fn r1_a_plan_change_during_a_reverted_move_stays() {
    let world = World::start("cap = 3\n", "").await;
    let (early, task) = moving_with_a_request(&world, "a").await;
    world.template().refuse_next_open.push_back((500, "open_failed".to_string()));
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    admin.run(AdminOp::OrgPlan { slug: "a".into(), plan: "bigger".into(), now: false }).await.unwrap();
    drop(early);
    assert_eq!(joined(task).await, Ok(MoveOutcome::Reverted));
    let row = world.store.org_by_slug("a").await.unwrap().unwrap();
    assert_eq!(row.plan, "bigger", "the plan of the operator stays");
    let event = last_plan_event(&world, "a").await;
    assert_eq!((event["plan"].as_str(), event.get("reverted")), (Some("bigger"), None), "{event}");
    assert_eq!(opens_of(&world, "a").last().map(|(_, open)| upload_mb(open)), Some(Some("50")), "the reopen has the new plan");
}

/// The twin of `r1_a_plan_change_during_a_reverted_move_stays`: the open in T does not fail, and the org opens in T
/// with the plan of the operator.
#[tokio::test]
async fn r1_twin_a_plan_change_during_a_move_that_ends_done() {
    let world = World::start("cap = 3\n", "").await;
    let (early, task) = moving_with_a_request(&world, "a").await;
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    admin.run(AdminOp::OrgPlan { slug: "a".into(), plan: "bigger".into(), now: false }).await.unwrap();
    drop(early);
    assert_eq!(joined(task).await, Ok(MoveOutcome::Done));
    assert_eq!(world.store.org_by_slug("a").await.unwrap().unwrap().plan, "bigger");
    assert_eq!(opens_of(&world, "a").last().map(|(_, open)| upload_mb(open)), Some(Some("50")));
}

/// `org plan --now bigger` of `slug` on its own task, which waits for the org lock that the move holds: gives the
/// task after the plan change started (the row has the new plan).
async fn plan_now_waiting(world: &World, slug: &str) -> tokio::task::JoinHandle<Result<serde_json::Value, String>> {
    let mut events = world.lifecycle.events();
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    let owned = slug.to_string();
    let mut task = ferrobase_spawn::spawn(async move {
        admin.run(AdminOp::OrgPlan { slug: owned, plan: "bigger".into(), now: true }).await.map_err(|error| format!("{error:?}"))
    });
    let started = until(&mut task, life_event(&mut events, |event| matches!(event, LifeEvent::PlanNowStarts { slug: one } if one == slug)));
    assert!(started.await.is_some(), "the plan change started");
    task
}

/// R1 (b): `org plan --now` during the drain of a move that is no plan change, and the open in T fails. The revert does
/// not put the old plan back, so the plan change then applies the new plan, as the answer of the admin says. The twin
/// is `r1_twin_plan_now_during_a_move_that_ends_done`.
#[tokio::test]
async fn r1_plan_now_during_a_reverted_move_applies_the_new_plan() {
    let world = World::start("cap = 3\n", "").await;
    let (early, task) = moving_with_a_request(&world, "a").await;
    world.template().refuse_next_open.push_back((500, "open_failed".to_string()));
    let plan = plan_now_waiting(&world, "a").await;
    drop(early);
    assert_eq!(joined(task).await, Ok(MoveOutcome::Reverted));
    let answer = joined(plan).await;
    assert!(answer.is_ok(), "{answer:?}");
    assert_eq!(world.store.org_by_slug("a").await.unwrap().unwrap().plan, "bigger", "the row has the plan of the answer");
    assert_eq!(opens_of(&world, "a").last().map(|(_, open)| upload_mb(open)), Some(Some("50")), "the org opens with it");
}

/// R1 (the compare and set): the plan of the org changes in the store while the open in T of the move of `org plan
/// --now` runs (after that open read the row), and that open fails. The revert puts the plan before the move back only
/// while the row has the plan of the move, so the later plan stays (here `solo`), and the org opens with it. The twin,
/// where the plan stays, is `c2_a_failed_plan_now_reopens_with_the_old_plan_and_build`.
#[tokio::test]
async fn r1_a_plan_write_during_a_plan_move_stays() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let s0 = world.shard(0).await;
    let refusal = ("files.maxUploadMb".to_string(), "50".to_string(), (500, "open_failed".to_string()));
    s0.fake.state().refuse_set = Some(refusal.clone());
    world.template().refuse_set = Some(refusal);
    let gate = Arc::new(Semaphore::new(0));
    world.lifecycle.give_gate(Arc::clone(&gate));
    let mut events = world.lifecycle.events();
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    let mut plan = ferrobase_spawn::spawn(async move {
        admin.run(AdminOp::OrgPlan { slug: "a".into(), plan: "bigger".into(), now: true }).await.map_err(|error| format!("{error:?}"))
    });
    let picked = until(&mut plan, life_event(&mut events, |event| matches!(event, LifeEvent::BeforeGive { slug, .. } if slug == "a")));
    assert!(picked.await.is_some(), "the open in T read the row and picked its shard");
    world.store.change_org("a", OrgChange::Plan("solo".to_string()), "plan", world.clock.now_ms(), None).await.unwrap();
    gate.add_permits(16);
    let answer = joined(plan).await;
    assert!(answer.is_err(), "the new plan did not apply: {answer:?}");
    assert_eq!(world.operations("a").await, [op("move", "reverted", true)]);
    assert_eq!(world.store.org_by_slug("a").await.unwrap().unwrap().plan, "solo", "the later plan stays");
    assert!(world.open_in("a").is_some(), "the org is open");
}

/// The twin of `r1_plan_now_during_a_reverted_move_applies_the_new_plan`: the open in T does not fail.
#[tokio::test]
async fn r1_twin_plan_now_during_a_move_that_ends_done() {
    let world = World::start("cap = 3\n", "").await;
    let (early, task) = moving_with_a_request(&world, "a").await;
    let plan = plan_now_waiting(&world, "a").await;
    drop(early);
    assert_eq!(joined(task).await, Ok(MoveOutcome::Done));
    let answer = joined(plan).await;
    assert!(answer.is_ok(), "{answer:?}");
    assert_eq!(world.store.org_by_slug("a").await.unwrap().unwrap().plan, "bigger");
    assert_eq!(opens_of(&world, "a").last().map(|(_, open)| upload_mb(open)), Some(Some("50")));
}

/// Writes three ended operations of `slug` that are no moves, and gives their ids: a `move-<id>` of such an id has no
/// move row, and its id is not above the highest id of the store (R5), so it is an orphan.
async fn other_operations(world: &World, slug: &str) -> [i64; 3] {
    let row = world.store.org_by_slug(slug).await.unwrap().unwrap();
    let mut ids = [0; 3];
    for id in &mut ids {
        *id = world.store.start_operation(&row.id, "package", world.clock.now_ms()).await.unwrap();
        world.store.end_operation(*id, "done", world.clock.now_ms(), None).await.unwrap();
    }
    ids
}

/// The names of the entries of [`plant_orphans`] of the ids `ids`.
fn orphan_names(ids: [i64; 3]) -> [String; 3] {
    [format!("move-{}", ids[0]), format!("move-{}.part", ids[1]), format!("move-{}", ids[2])]
}

/// Plants the entries of `control/deploy/<slug>/` of the sweep tests, with the ids `ids` (of [`other_operations`]): an
/// orphan `move-<id>/` with a file, a cut copy `move-<id>.part/`, a link `move-<id>` to a directory outside (with a
/// file), and a file `notes`, which is no snapshot. Gives the outside directory.
fn plant_orphans(root: &Path, parent: &Path, slug: &str, ids: [i64; 3]) -> PathBuf {
    let deploy = root.join("control").join("deploy").join(slug);
    let [dir, part, link] = orphan_names(ids);
    for dir in [dir, part] {
        std::fs::create_dir_all(deploy.join(&dir)).unwrap();
        std::fs::write(deploy.join(&dir).join("data.sqlite"), "old").unwrap();
    }
    let outside = parent.join("outside-dir");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("kept"), "a file outside").unwrap();
    std::os::unix::fs::symlink(&outside, deploy.join(link)).unwrap();
    std::fs::write(deploy.join("notes"), "no snapshot").unwrap();
    outside
}

/// Checks the entries of [`plant_orphans`] of the ids `ids` after a sweep: the orphans, the cut copy and the link are
/// gone (the link itself, not its target), and `notes` stays.
fn swept(root: &Path, outside: &Path, slug: &str, ids: [i64; 3]) {
    let deploy = root.join("control").join("deploy").join(slug);
    for name in orphan_names(ids) {
        assert!(std::fs::symlink_metadata(deploy.join(&name)).is_err(), "{name} is removed");
    }
    assert_eq!(std::fs::read_to_string(outside.join("kept")).unwrap(), "a file outside", "the link was not followed");
    assert!(deploy.join("notes").exists(), "a name that is not move-<id> stays");
}

/// C3 and M1: at the next start of the router, a snapshot directory with no row (an orphan), a cut copy `.part` and a
/// link named as a snapshot are removed, with no follow of the link; a name that is not `move-<id>` stays. The twin in
/// the same test: the snapshot of a `reverted` move younger than 7 days stays.
#[test]
fn c3_an_orphan_snapshot_goes_at_the_next_start() {
    let parent = Arc::new(private_dir());
    let first = runtime();
    let (kept, ids) = first.block_on(async {
        let world = World::start_in(Arc::clone(&parent), true, "cap = 3\n", "").await;
        world.ready("a", "shared", 1).await;
        world.open("a").await;
        world.template().refuse_next_open.push_back((500, "open_failed".to_string()));
        assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Reverted));
        (snapshot_dir(&world.root, "a", world.move_id("a").await), other_operations(&world, "a").await)
    });
    first.shutdown_background();
    wait_stopped_children(parent.path());
    let root = parent.path().join("root");
    let outside = plant_orphans(&root, parent.path(), "a", ids);
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Arc::clone(&parent), false, "cap = 3\n", "").await;
        swept(&world.root, &outside, "a", ids);
        assert!(kept.exists(), "the snapshot of a reverted move younger than 7 days stays");
    });
}

/// C3: the end of a move removes the orphans of its org (as the start does). The twin: the snapshot of that move, which
/// ended `reverted`, stays.
#[tokio::test]
async fn c3_an_orphan_snapshot_goes_after_a_move_ends() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let ids = other_operations(&world, "a").await;
    let outside = plant_orphans(&world.root, world.parent.path(), "a", ids);
    world.template().refuse_next_open.push_back((500, "open_failed".to_string()));
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Reverted));
    swept(&world.root, &outside, "a", ids);
    assert!(snapshot_dir(&world.root, "a", world.move_id("a").await).exists(), "the snapshot of this move stays");
}

/// R5: the hourly sweep holds no org lock, so it removes a `move-<id>` with no move row only when its id is not above
/// the highest id of the store (ids grow): a `move-<id>` above it can be the snapshot of a later move. The twin in the
/// same test: an orphan of a lower id goes.
#[tokio::test]
async fn r5_the_sweep_keeps_a_snapshot_above_the_highest_id() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let [low, _, highest] = other_operations(&world, "a").await;
    let deploy = world.root.join("control").join("deploy").join("a");
    for id in [low, highest + 1, highest + 2] {
        std::fs::create_dir_all(deploy.join(format!("move-{id}"))).unwrap();
    }
    std::fs::create_dir_all(deploy.join(format!("move-{}.part", highest + 1))).unwrap();
    assert_eq!(world.lifecycle.sweep_snapshots().await, 1);
    let later: BTreeSet<String> =
        [format!("move-{}", highest + 1), format!("move-{}.part", highest + 1), format!("move-{}", highest + 2)].into();
    assert_eq!(names_in(&deploy), later, "the later ones stay, and the orphan move-{low} goes");
}

/// Plants a `move` row of `slug` in the state `closed` with `detail`, and its snapshot (0700, one main database of the
/// bytes `FAKE_SNAPSHOT`): a move whose end was not written. Gives the id of the row.
async fn closed_move(world: &World, slug: &str, detail: &str) -> i64 {
    let row = world.store.org_by_slug(slug).await.unwrap().unwrap();
    let id = world.store.start_operation(&row.id, "move", world.clock.now_ms()).await.unwrap();
    let snapshot = snapshot_dir(&world.root, slug, id);
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::set_permissions(&snapshot, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(snapshot.join("data.sqlite"), FAKE_SNAPSHOT).unwrap();
    world.store.set_operation_step(id, "closed", detail).await.unwrap();
    id
}

/// I2: a `move` row left `closed` (the end of a move was not written) is tried again by the retry of the restores, with
/// no restart: the snapshot is written back, and the org opens. The twin with a note that does not parse is
/// `i2_a_closed_move_with_no_note_names_the_operator_action`.
#[tokio::test]
async fn i2_the_retry_restores_a_closed_move() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    let row = world.store.org_by_slug("a").await.unwrap().unwrap();
    let note = format!(
        r#"{{"files":["data.sqlite"],"build":"{}","hash":"{}","plan":null}}"#,
        row.build_key.clone().unwrap(),
        row.inputs_hash.clone().unwrap()
    );
    // The org opened once (so it has its directory) and is closed, as after the close of a move.
    world.open("a").await;
    assert!(world.lifecycle.close("a").await.unwrap());
    closed_move(&world, "a", &note).await;
    assert!(matches!(world.get("a").await, Err(GetError::Unavailable { .. })), "no open while the move has no end");
    let admin = Admin::start(world.store.clone(), &world.settings, Arc::new(world.ops.clone()), Arc::clone(&world.timer)).await.unwrap();
    assert_eq!(guarded(admin.retry_restores()).await, ["a"]);
    assert_eq!(world.operations("a").await, [op("move", "reverted", true)]);
    assert_eq!(std::fs::read(world.db("a").join("data.sqlite")).unwrap(), FAKE_SNAPSHOT, "the snapshot was written back");
    assert!(world.open_in("a").is_some());
}

/// I2 and R6: a `closed` move row whose note does not parse: each retry tries it, the org stays unavailable, the row
/// stays, and one `error` line (not one at each retry) says what the operator does.
#[tokio::test]
async fn i2_a_closed_move_with_no_note_names_the_operator_action() {
    let capture = Capturing::start();
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    let id = closed_move(&world, "a", "not a note").await;
    let admin = Admin::start(world.store.clone(), &world.settings, Arc::new(world.ops.clone()), Arc::clone(&world.timer)).await.unwrap();
    assert_eq!(guarded(admin.retry_restores()).await, ["a"]);
    assert_eq!(guarded(admin.retry_restores()).await, ["a"], "the second retry");
    assert_eq!(world.operations("a").await, [op("move", "closed", false)]);
    assert!(matches!(world.get("a").await, Err(GetError::Unavailable { .. })));
    let lines = error_lines(&capture);
    let action: Vec<&String> = lines.iter().filter(|line| line.contains("the operator")).collect();
    assert_eq!(action.len(), 1, "one line names the operator action: {lines:?}");
    assert!(action[0].contains(&format!("move-{id}")) && action[0].contains("router.sqlite"), "{lines:?}");
}

/// M2 (risk 2): the open in T gets no answer, so T holds the org (checklist 4). Before the restore writes, the router
/// closes the org in T; the restore comes only after that close, and the org opens again with the snapshot's data.
#[tokio::test]
async fn m2_an_open_with_no_answer_in_t_is_closed_before_the_restore() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let gate = Arc::new(Semaphore::new(0));
    {
        let mut template = world.template();
        template.drop_open_next = true;
        template.close_gate = Some(Arc::clone(&gate));
    }
    let seen: Arc<Mutex<Vec<OpenSeen>>> = Arc::new(Mutex::new(Vec::new()));
    let (recorded, attached) = (Arc::clone(&seen), Arc::clone(&world.attached));
    world.on_open(move |open, generation| {
        let db = open.data.join("db");
        let mut seen = recorded.lock().unwrap_or_else(PoisonError::into_inner);
        seen.push((generation, std::fs::read(db.join("data.sqlite")).ok()));
        if seen.len() == 1 {
            half_open(&db);
        }
        // The open that gets no answer is the first one in this shard; a later open there gets its answer.
        let mine = attached.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|one| one.handle.generation == generation).cloned();
        if let Some(one) = mine {
            one.fake.state().drop_open = false;
        }
    });
    let mut task = world.spawn_move("a", Target::Placement);
    let t = until(&mut task, world.shard(1)).await;
    assert!(t.is_some(), "the move starts a target");
    let t = t.unwrap();
    assert!(until(&mut task, t.fake.closes_came(1)).await.is_some(), "the router closes the org in T, which holds it");
    assert_eq!(std::fs::read(world.db("a").join("data.sqlite")).unwrap(), HALF, "no restore before T closed the org");
    gate.add_permits(16);
    assert_eq!(joined(task).await, Ok(MoveOutcome::Reverted));
    let last = seen.lock().unwrap_or_else(PoisonError::into_inner).last().cloned();
    assert_eq!(last.and_then(|(_, bytes)| bytes), Some(FAKE_SNAPSHOT.to_vec()), "the reopen came after the restore");
    assert_eq!(world.violations(), Vec::<String>::new());
}

/// M3: the copy of a snapshot to another file system copies only the listed database files and has bounds: more names
/// than `RESTORABLE` holds, or more bytes than the bound, fail with no copy left. The twin copies the listed files.
#[test]
fn m3_the_copy_of_a_snapshot_has_bounds() {
    let scene = restore_scene();
    std::fs::write(scene.snap.join("x"), "a file that the answer names").unwrap();
    std::fs::write(scene.snap.join("y"), "a file that the answer does not name").unwrap();
    let copy = scene.dir.path().join("copy");
    let over = listed(&["data.sqlite", "logs.sqlite", "x"]);
    assert!(copy_snapshot_files(&scene.snap, &copy, &over, 1 << 20).is_err(), "more names than RESTORABLE are refused");
    assert!(std::fs::symlink_metadata(&copy).is_err(), "no copy is left");
    let both = listed(&["data.sqlite", "logs.sqlite"]);
    assert!(copy_snapshot_files(&scene.snap, &copy, &both, 4).is_err(), "more bytes than the bound are refused");
    assert!(std::fs::symlink_metadata(&copy).is_err(), "no copy is left");
    let copied = copy_snapshot_files(&scene.snap, &copy, &both, 1 << 20);
    assert!(copied.is_ok(), "the twin: the listed files are copied: {copied:?}");
    assert_eq!(names_in(&copy), set_of(&["data.sqlite", "logs.sqlite"]));
    assert_eq!(mode_of(&copy), 0o700);
    assert_eq!(std::fs::read(copy.join("data.sqlite")).unwrap(), FAKE_SNAPSHOT);
}

/// M4: the kept snapshot holds only the listed database files: a file and a link that the answer does not name are
/// removed when the snapshot goes below `control/deploy/` (the link with no follow), so the revert passes.
#[tokio::test]
async fn m4_the_kept_snapshot_holds_only_the_listed_databases() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let outside = world.parent.path().join("outside");
    std::fs::write(&outside, "a file outside the snapshot").unwrap();
    let s0 = world.shard(0).await;
    {
        let mut state = s0.fake.state();
        let files = [("data.sqlite", FAKE_SNAPSHOT.to_vec()), ("x", b"data parked by the shard".to_vec())];
        state.snapshot_files = Some(files.into_iter().map(|(name, bytes)| (name.to_string(), bytes)).collect());
        state.snapshot_links.insert("y".to_string(), outside.clone());
        state.snapshot_answer = Some(vec!["data.sqlite".to_string()]);
    }
    world.template().refuse_org_next.push_back(("a".to_string(), (500, "open_failed".to_string())));
    world.half_first_open();
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Ok(MoveOutcome::Reverted));
    let kept = snapshot_dir(&world.root, "a", world.move_id("a").await);
    assert_eq!(names_in(&kept), set_of(&["data.sqlite"]), "only the listed database stays");
    assert_eq!(names_in(&world.db("a")), set_of(&["data.sqlite"]));
    assert_eq!(std::fs::read(world.db("a").join("data.sqlite")).unwrap(), FAKE_SNAPSHOT);
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "a file outside the snapshot", "the link was not followed");
}

/// R4: a listed database name that is no regular file (here a link to a file outside) does not stay in the kept
/// snapshot either: it is removed with no follow of the link. The restore then refuses the snapshot (a listed file is
/// absent), so the org is unavailable. The twin, where each listed name is a regular file, is
/// `m4_the_kept_snapshot_holds_only_the_listed_databases`.
#[tokio::test]
async fn r4_a_listed_name_that_is_no_file_does_not_stay() {
    let world = World::start("cap = 3\n", "").await;
    world.ready("a", "shared", 1).await;
    world.open("a").await;
    let outside = world.parent.path().join("outside");
    std::fs::write(&outside, "a file outside the snapshot").unwrap();
    let s0 = world.shard(0).await;
    {
        let mut state = s0.fake.state();
        state.snapshot_files = Some([("data.sqlite".to_string(), FAKE_SNAPSHOT.to_vec())].into());
        state.snapshot_links.insert("logs.sqlite".to_string(), outside.clone());
        state.snapshot_answer = Some(vec!["data.sqlite".to_string(), "logs.sqlite".to_string()]);
    }
    world.template().refuse_org_next.push_back(("a".to_string(), (500, "open_failed".to_string())));
    assert_eq!(world.lifecycle.move_org("a", Target::Placement).await, Err(MoveError::Unavailable));
    let kept = snapshot_dir(&world.root, "a", world.move_id("a").await);
    assert_eq!(names_in(&kept), set_of(&["data.sqlite"]), "the link with a listed name is removed");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "a file outside the snapshot", "the link was not followed");
}
