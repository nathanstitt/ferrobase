//! The placement of each org in a shard and its open at the first use (plan 9-2, Task 6: P1-P14).
//!
//! The tests run `Placement` and `Lifecycle` in the test's process over `Privileged::Direct` or over the in-process
//! helper of ruling 41 (`HelperConfig::for_test`), on a `TestClock`. Each shard is a fake `ferrobase` (a shell script
//! that writes the ready line from its arguments and lives); after its ready line the hook of `Shards::on_ready` binds a
//! `FakeShard` on its three socket paths, which answers the open and the close. The same script is the fake
//! `ferrobase build` of the plan change of P14. The steps that need root are in `tests/root_uid.rs` (RU2, RU3).
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes. Sets are compared as sets.
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ferrobase_data::Clock as _;
use ferrobase_router::{
    admin::{Admin, AdminOp},
    builds::{BuildEvent, Builds, build_stamp},
    child::{KILL_AFTER, Sig},
    forms::SpawnForm,
    helper::{self, HelperConfig, checks::HelloFields, wire::Request},
    lifecycle::{GetError, LifeEvent, Lifecycle, OrgRequest, RETRY_AFTER, RouteState},
    org_files::{CEILINGS, OrgFiles, org_env_source},
    place::{BACK_OFF_FIRST, FAILURE_WINDOW, Placement},
    privileged::{Direct, Expect, HelperClient, Privileged, sha256_file},
    root::Root,
    settings::{PrivMode, RouterSettings},
    store::{NewOrg, OrgStatus, Store},
    supervise::{ShardHandle, ShardKey, Shards},
    test_support::FakeShard,
    uids::{GiveTarget, Owner, Slot},
};
use ferrobase_shard_protocol::{CLOSE_PATH, OPEN_PATH};
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use tokio::sync::{Semaphore, broadcast, mpsc, watch};

use crate::common::{fake_bin, mode_of, private_dir, unlock_tree};

/// The first uid of the range of the in-process helper (`HelperConfig::for_test`).
const UID_BASE: u32 = 3_999_100;

/// The count of uids of the range of the in-process helper.
const UID_RANGE: u32 = 8;

/// The hash of the binary in the shard key of the tests.
const BINARY: [u8; 32] = [7; 32];

/// The build id that the fake `ferrobase build` writes.
const FAKE_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The fake `ferrobase`: `shard` writes the ready line that names the three socket paths of its arguments and lives
/// (and ignores SIGTERM when the file `IGNORE_TERM` exists); `build` writes a small build into `--out`.
const FAKE: &str = r#"if [ "$1" = shard ]; then
    if [ -f IGNORE_TERM ]; then trap '' TERM; fi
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

/// The mode of the privileged steps of a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Direct,
    Helper,
}

/// A build key of the tests: `<64 hex of n>-<16 hex of n>`.
fn key_for(n: u8) -> String {
    format!("{n:064x}-{n:016x}")
}

/// What each new `FakeShard` gets.
#[derive(Default)]
struct Template {
    /// The refusals of the open of these orgs, in each new fake.
    refuse_open: BTreeMap<String, (u16, String)>,
    /// The refusals of each open of the next new fakes, one fake for each, in order.
    refuse_next_open: std::collections::VecDeque<(u16, String)>,
    /// `drop_open` of each new fake.
    drop_open: bool,
    /// The open gate of each new fake.
    open_gate: Option<Arc<Semaphore>>,
}

/// A started shard and the fake that serves its sockets.
struct Attached {
    handle: ShardHandle,
    fake: FakeShard,
}

/// The placement and the lifecycle of a test, with their root, clock and privileged steps.
struct World {
    _parent: tempfile::TempDir,
    root: PathBuf,
    app: PathBuf,
    clock: TestClock,
    timer: Arc<dyn Timer>,
    settings: Arc<RouterSettings>,
    shards: Shards,
    store: Store,
    builds: Builds,
    lifecycle: Lifecycle,
    template: Arc<Mutex<Template>>,
    attached: Arc<Mutex<Vec<Arc<Attached>>>>,
    count: watch::Receiver<usize>,
    requests: Option<mpsc::UnboundedReceiver<Request>>,
    /// The gives that the helper got and that no call of [`World::gives_of`] took yet: the org and the owner.
    gives: Vec<(String, Owner)>,
    helper: Option<tokio::task::JoinHandle<Result<(), helper::HelperError>>>,
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(task) = &self.helper {
            task.abort();
        }
        unlock_tree(&self.root.join("builds"));
    }
}

/// Writes `text` into `path` with mode 0600.
fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Makes each directory of `dirs`, in order, with mode 0700.
fn private_dirs(dirs: &[&Path]) {
    for dir in dirs {
        std::fs::create_dir(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

impl World {
    /// A world in `mode` with the keys `shards` of `[shards]`; `record`: a recorder of the requests of the helper.
    async fn start(mode: Mode, shards: &str, record: bool) -> World {
        let parent = private_dir();
        let root = parent.path().join("root");
        let app = parent.path().join("app");
        std::fs::create_dir(&app).unwrap();
        let ignore_term = parent.path().join("ignore-term");
        let body = FAKE.replace("FAKE_ID", FAKE_ID).replace("IGNORE_TERM", &format!("'{}'", ignore_term.display()));
        let bin = fake_bin(parent.path(), "ferrobase", &body);
        let clock = TestClock::at(1_000_000);
        let timer: Arc<dyn Timer> = Arc::new(clock.clone());
        let mut shards_toml = shards.to_string();
        if mode == Mode::Helper {
            shards_toml.push_str(&format!("\nuidBase = {UID_BASE}\nuidRange = {UID_RANGE}\n"));
        }
        let text = format!(
            "[router]\nbaseDomain = \"example.test\"\npublicScheme = \"http\"\npublicPort = 8080\nferrobaseBin = \"{}\"\n\n\
             [router.http]\nbind = \"127.0.0.1:0\"\n\n[apps]\none = \"{}\"\n\n\
             [plans.shared]\nshared = true\nset = {{ \"files.maxUploadMb\" = \"5\" }}\n\n\
             [plans.bigger]\nshared = true\nset = {{ \"files.maxUploadMb\" = \"50\" }}\n\n\
             [plans.idle4]\nshared = true\nset = {{ \"serverCode.sharedIdleRuntimes\" = \"4\" }}\n\n\
             [plans.solo]\nshared = false\n\n[shards]\n{shards_toml}\n",
            bin.display(),
            app.display(),
        );
        let settings = Arc::new(RouterSettings::parse(root.clone(), &text).unwrap());
        let (privileged, helper, requests) = match mode {
            Mode::Direct => {
                std::fs::create_dir(&root).unwrap();
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
                private_file(&root.join("router.toml"), &text);
                Root::check(&root, PrivMode::Direct).unwrap();
                (Privileged::Direct(Direct::with(&root, &bin, None, Arc::clone(&timer)).unwrap()), None, None)
            }
            Mode::Helper => {
                let mut config = HelperConfig::for_test(&root, &bin);
                let mut requests = None;
                if record {
                    let (sender, receiver) = mpsc::unbounded_channel();
                    config = config.with_requests(sender);
                    requests = Some(receiver);
                }
                let mut events = config.events();
                let task = ferrobase_spawn::spawn(helper::serve(config, Arc::clone(&timer)));
                tokio::time::timeout(HANG_GUARD, async {
                    while events.recv().await.unwrap() != ferrobase_router::child::RunEvent::Serving {}
                })
                .await
                .expect("the helper serves");
                let (uid, gid) = (nix::unistd::geteuid().as_raw(), nix::unistd::getegid().as_raw());
                let fields = HelloFields {
                    uid_base: UID_BASE,
                    uid_range: UID_RANGE,
                    router_uid: uid,
                    router_gid: gid,
                    binary_sha256: sha256_file(&bin).unwrap(),
                    cgroup_root: None,
                };
                let client = HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
                (Privileged::Helper(client), Some(task), requests)
            }
        };
        private_file(&root.join("operator.env"), "FERROBASE_TEST_VALUE=1\n");
        let privileged = Arc::new(privileged);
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
        let template = Arc::new(Mutex::new(Template::default()));
        let attached = Arc::new(Mutex::new(Vec::new()));
        let (counter, count) = watch::channel(0usize);
        {
            let (template, attached, timer) = (Arc::clone(&template), Arc::clone(&attached), Arc::clone(&timer));
            shards.on_ready(Arc::new(move |handle: &ShardHandle| {
                let fake = FakeShard::bind(&handle.config, &handle.http, &handle.listen, Arc::clone(&timer)).unwrap();
                {
                    let mut template = template.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut state = fake.state();
                    state.refuse_open = template.refuse_open.clone();
                    state.open_gate = template.open_gate.clone();
                    state.drop_open = template.drop_open;
                    if let Some((status, code)) = template.refuse_next_open.pop_front() {
                        state.refuse.insert(OPEN_PATH.to_string(), (status, code));
                    }
                }
                let mut attached = attached.lock().unwrap_or_else(PoisonError::into_inner);
                attached.push(Arc::new(Attached { handle: handle.clone(), fake }));
                counter.send_replace(attached.len());
            }));
        }
        World {
            _parent: parent,
            root,
            app,
            clock,
            timer,
            settings,
            shards,
            store,
            builds,
            lifecycle,
            template,
            attached,
            count,
            requests,
            gives: Vec::new(),
            helper,
        }
    }

    /// Makes the org `slug` of `plan`, `active`, with a valid build: the key `key_for(n)` and the hash of its org files.
    async fn ready(&self, slug: &str, plan: &str, n: u8) {
        let new = NewOrg { slug: slug.into(), plan: plan.into(), app: "one".into(), hidden: false };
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

    /// The orgs of each open that a shard got, in each shard, in order of the shards.
    fn opens(&self) -> Vec<Vec<String>> {
        let attached = self.attached.lock().unwrap_or_else(PoisonError::into_inner);
        attached.iter().map(|one| one.fake.state().opens.iter().map(|open| open.org.clone()).collect()).collect()
    }

    /// The count of opens that each shard got, in all.
    fn open_count(&self) -> usize {
        self.opens().iter().map(Vec::len).sum()
    }

    /// `get` of `slug`, with the hang guard.
    async fn get(&self, slug: &str) -> Result<OrgRequest, GetError> {
        tokio::time::timeout(HANG_GUARD, self.lifecycle.get(slug)).await.expect("the get ended")
    }

    /// Each new fake shard ignores SIGTERM.
    fn shards_ignore_term(&self) {
        std::fs::write(self._parent.path().join("ignore-term"), "").unwrap();
    }

    /// The signals (child id and signal) that the helper got since the last call, in order; the gives stay for
    /// [`World::gives_of`].
    fn signals(&mut self) -> Vec<(u64, Sig)> {
        let requests = self.requests.as_mut().unwrap();
        let mut signals = Vec::new();
        while let Ok(request) = requests.try_recv() {
            match request {
                Request::Give { target: GiveTarget::Org(org), to } => self.gives.push((org, to)),
                Request::Signal { child, sig } => signals.push((child, sig)),
                _ => {}
            }
        }
        signals
    }

    /// The gives of the org `slug` that the helper got since the last call for `slug`, in order.
    fn gives_of(&mut self, slug: &str) -> Vec<Owner> {
        let requests = self.requests.as_mut().unwrap();
        while let Ok(request) = requests.try_recv() {
            if let Request::Give { target: GiveTarget::Org(org), to } = request {
                self.gives.push((org, to));
            }
        }
        let mut mine = Vec::new();
        self.gives.retain(|(org, to)| {
            if org == slug {
                mine.push(*to);
            }
            org != slug
        });
        mine
    }

    /// The `get` of `slug` on its own task.
    fn spawn_get(&self, slug: &str) -> tokio::task::JoinHandle<Result<OrgRequest, GetError>> {
        let (lifecycle, slug) = (self.lifecycle.clone(), slug.to_string());
        ferrobase_spawn::spawn(async move { lifecycle.get(&slug).await })
    }
}

/// The value of `shard.maxOrgs` of each shard form that `shards` sent, in order.
fn caps(shards: &Shards) -> Vec<String> {
    shards
        .sent_forms()
        .into_iter()
        .filter_map(|form| match form {
            SpawnForm::Shard { set, .. } => set.get("shard.maxOrgs").cloned(),
            SpawnForm::Build { .. } | SpawnForm::Package { .. } => None,
        })
        .collect()
}

/// Waits for the first lifecycle event that `pick` takes.
async fn life_event(events: &mut broadcast::Receiver<LifeEvent>, pick: impl Fn(&LifeEvent) -> bool) -> LifeEvent {
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let event = events.recv().await.unwrap();
            if pick(&event) {
                return event;
            }
        }
    })
    .await
    .expect("the lifecycle event came")
}

/// Ends the join of a task with the hang guard.
async fn joined<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(HANG_GUARD, task).await.expect("the task ended").unwrap()
}

// ---------------------------------------------------------------------------------------------------------------------
// P1-P3 placement.

/// P1: the first request opens the org in a shard of its key (the canonical app directory and the binary); the next
/// request uses the open org and sends no second open.
#[tokio::test]
async fn p1_the_first_request_opens_the_org_in_the_shard_of_its_key() {
    let world = World::start(Mode::Direct, "cap = 2\n", false).await;
    world.ready("a", "shared", 1).await;
    let first = world.get("a").await.unwrap();
    let key = ShardKey { app: world.app.canonicalize().unwrap(), binary: BINARY };
    assert_eq!(first.shard().key, key);
    assert_eq!(first.slug(), "a");
    let shard = world.shard(0).await;
    assert_eq!(shard.handle.generation, first.shard().generation);
    let second = world.get("a").await.unwrap();
    assert_eq!(second.shard().generation, first.shard().generation);
    assert_eq!(world.opens(), [["a"]]);
    assert_eq!(world.started(), 1);
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Open(handle) if handle.generation == first.shard().generation));
}

/// P2: a shared plan fills a shard to its cap (`shards.cap` = 2), then starts a second shard.
#[tokio::test]
async fn p2_a_shared_plan_fills_a_shard_then_starts_a_second() {
    let world = World::start(Mode::Direct, "cap = 2\n", false).await;
    for (n, slug) in ["a", "b", "c"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
        world.get(slug).await.unwrap();
    }
    assert_eq!(world.opens(), vec![vec!["a", "b"], vec!["c"]]);
    assert_eq!(caps(&world.shards), ["2", "2"]);
}

/// P2 (fix round 1 of g105): an org counts its own MiB in the room of a shard. A `shard.memoryMb` of 1400 MiB holds 3
/// orgs of 440 MiB (`cap = 3`; a shared thread of 320 MiB holds 4 places of 80 MiB, and the org keeps 2 runtimes). An
/// org of a plan with 4 idle runtimes counts 2 × 140 + 4 × 80 = 600 MiB: `a` (440) and `b` (600) use 1040 MiB, so `c`
/// (600) does not fit, and the placement starts a second shard for it before any open.
#[tokio::test]
async fn p2_an_org_with_more_idle_runtimes_counts_its_larger_memory() {
    let shards = "cap = 3\n[shards.set]\n\"shard.memoryMb\" = \"1400\"\n\"shard.org.sharedThreadMemoryMb\" = \"320\"\n";
    let world = World::start(Mode::Direct, shards, false).await;
    for (n, (slug, plan)) in [("a", "shared"), ("b", "idle4"), ("c", "idle4")].into_iter().enumerate() {
        world.ready(slug, plan, u8::try_from(n).unwrap() + 1).await;
        world.get(slug).await.unwrap();
    }
    assert_eq!(world.opens(), vec![vec!["a", "b"], vec!["c"]], "the first shard has no room for 600 MiB more");
    assert_eq!(world.open_count(), 3, "no open went to a shard that is full for the org");
}

/// P3: a plan that does not share gets a shard of its own (cap 1), and a shared org does not go there.
#[tokio::test]
async fn p3_a_plan_that_does_not_share_gets_its_own_shard() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "solo", 1).await;
    world.ready("b", "solo", 2).await;
    world.ready("c", "shared", 3).await;
    world.ready("d", "shared", 4).await;
    for slug in ["a", "b", "c", "d"] {
        world.get(slug).await.unwrap();
    }
    assert_eq!(world.opens(), vec![vec!["a"], vec!["b"], vec!["c", "d"]]);
    assert_eq!(caps(&world.shards), ["1", "1", "3"]);
}

// ---------------------------------------------------------------------------------------------------------------------
// P4 the wait while a shard holds the org.

/// P4: while a shard holds the org (its close waits at the gate of the fake shard), a request waits and no shard gets
/// an open; after the close the request opens the org.
#[tokio::test]
async fn p4_an_open_waits_while_a_shard_holds_the_org() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    shard.fake.state().close_gate = Some(Arc::clone(&gate));
    let closing = {
        let lifecycle = world.lifecycle.clone();
        ferrobase_spawn::spawn(async move { lifecycle.close("a").await })
    };
    tokio::time::timeout(HANG_GUARD, shard.fake.closes_came(1)).await.expect("the close came");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closing));
    let waiting = world.spawn_get("a");
    tokio::time::timeout(HANG_GUARD, world.lifecycle.waiting("a", 1)).await.expect("the request waits");
    assert_eq!(world.open_count(), 1, "no open while the shard holds the org");
    gate.add_permits(1);
    assert!(joined(closing).await.unwrap(), "the close closed the org");
    let request = joined(waiting).await.unwrap();
    assert_eq!(request.slug(), "a");
    assert_eq!(world.open_count(), 2);
}

/// P4 (checklist 4): a close that the shard refused leaves the org in that shard: the next request asks that shard to
/// close it again and opens nothing while it refuses (no open, no new shard); when the close passes, the org opens.
#[tokio::test]
async fn p4_a_shard_that_did_not_close_the_org_holds_it() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    shard.fake.state().refuse.insert(CLOSE_PATH.to_string(), (500, "stop_failed".to_string()));
    assert!(world.lifecycle.close("a").await.is_err(), "the refused close is an error");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    assert_eq!(shard.fake.state().closes.len(), 0, "a refused path records no close");
    assert_eq!((world.open_count(), world.started()), (1, 1), "no open and no shard while a shard holds the org");
    shard.fake.state().refuse.remove(CLOSE_PATH);
    let request = world.get("a").await.unwrap();
    assert_eq!(request.slug(), "a");
    assert_eq!(shard.fake.state().closes.len(), 1, "the shard closed the org first");
    assert_eq!(world.open_count(), 2);
}

// ---------------------------------------------------------------------------------------------------------------------
// P5 one open for many requests.

/// P5 (checklist 3): concurrent requests share one open, and the open goes on when the first caller went away; a
/// failed open wakes each waiter with the error, and the next request tries again.
#[tokio::test]
async fn p5_concurrent_gets_open_once_and_the_open_outlives_its_caller() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 2).await;
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let first = world.spawn_get("a");
    let shard = world.shard(0).await;
    tokio::time::timeout(HANG_GUARD, shard.fake.opens_came(1)).await.expect("the open came");
    first.abort();
    let first = tokio::time::timeout(HANG_GUARD, first).await.expect("the first get ended");
    assert!(first.is_err_and(|error| error.is_cancelled()), "the first caller went away before the gate opens");
    let (second, third) = (world.spawn_get("a"), world.spawn_get("a"));
    tokio::time::timeout(HANG_GUARD, world.lifecycle.waiting("a", 2)).await.expect("two requests wait");
    gate.add_permits(1);
    assert_eq!(joined(second).await.unwrap().slug(), "a");
    assert_eq!(joined(third).await.unwrap().slug(), "a");
    assert_eq!(world.opens(), [["a"]], "one open");

    shard.fake.state().refuse_open.insert("b".into(), (500, "invalid_config".into()));
    let (one, two) = (world.spawn_get("b"), world.spawn_get("b"));
    tokio::time::timeout(HANG_GUARD, world.lifecycle.waiting("b", 2)).await.expect("two requests wait");
    gate.add_permits(1);
    let failed = GetError::Unavailable { retry_after: RETRY_AFTER };
    assert_eq!(joined(one).await.unwrap_err(), failed);
    assert_eq!(joined(two).await.unwrap_err(), failed);
    assert_eq!(world.opens(), [["a", "b"]], "the two waiters shared one open");
    shard.fake.state().refuse_open.clear();
    gate.add_permits(1);
    assert_eq!(world.get("b").await.unwrap().slug(), "b");
}

// ---------------------------------------------------------------------------------------------------------------------
// P6 a full shard.

/// P6: a `shard_full` answer moves the org to another shard (here a new one), and no later org goes to the full shard.
#[tokio::test]
async fn p6_shard_full_moves_the_org_to_another_shard() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 2).await;
    world.template().refuse_next_open.push_back((503, "shard_full".into()));
    let a = world.get("a").await.unwrap();
    let second = world.shard(1).await;
    assert_eq!(a.shard().generation, second.handle.generation);
    let b = world.get("b").await.unwrap();
    assert_eq!(b.shard().generation, second.handle.generation, "the full shard gets no org");
    assert_eq!(world.opens(), vec![vec![], vec!["a", "b"]], "a refused path records no open");
}

// ---------------------------------------------------------------------------------------------------------------------
// P7 orgs that are not routable.

/// P7: a suspended, archived, purging or hidden org is `Unknown`, starts no shard and sends no open; an unknown slug
/// too. The twin: an active org opens.
#[tokio::test]
async fn p7_orgs_that_are_not_active_or_are_hidden_are_unknown() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    for (n, (slug, status)) in
        [("s", OrgStatus::Suspended), ("r", OrgStatus::Archived), ("p", OrgStatus::Purging), ("h", OrgStatus::Active)]
            .into_iter()
            .enumerate()
    {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
        world.store.set_status(slug, status).await.unwrap();
    }
    world.store.set_hidden("h", true).await.unwrap();
    for slug in ["s", "r", "p", "h", "none"] {
        assert_eq!(world.get(slug).await.unwrap_err(), GetError::Unknown, "{slug}");
    }
    assert_eq!(world.started(), 0);
    assert!(world.shards.sent_forms().is_empty());
    world.ready("a", "shared", 9).await;
    assert_eq!(world.get("a").await.unwrap().slug(), "a");
}

// ---------------------------------------------------------------------------------------------------------------------
// P8 the open body.

/// P8 (checklist 16): the open bodies of two orgs: each path is of its own org, `set` holds the plan's `set`, the
/// public URL, each process ceiling, the backup prefix of its own org only for the org whose env source names a bucket
/// (R-11-3), and no `shard.org.*` key; `operator.env` is 0600 and holds the per-org source of its own org only.
#[tokio::test]
async fn p8_the_open_body_of_two_orgs() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    let source = org_env_source(&world.root, "b");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::set_permissions(source.parent().unwrap(), std::fs::Permissions::from_mode(0o700)).unwrap();
    private_file(&source, "FERROBASE_ONLY_B=1\nFERROBASE_BACKUP_S3_BUCKET=bucket-b\n");
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 2).await;
    world.get("a").await.unwrap();
    world.get("b").await.unwrap();
    let shard = world.shard(0).await;
    let opens = shard.fake.state().opens.clone();
    let ceilings: BTreeSet<&str> = CEILINGS.iter().map(|(key, _)| *key).collect();
    for (open, n) in opens.iter().zip([1u8, 2]) {
        let org = open.org.as_str();
        let dir = world.root.join("orgs").join(org);
        assert_eq!(open.data, dir.join("data"), "{org}");
        assert_eq!(open.env_file, dir.join("runtime/operator.env"), "{org}");
        assert_eq!(open.prebuilt, world.root.join("builds").join(key_for(n)), "{org}");
        assert_eq!(open.app_dir, world.app, "{org}");
        assert_eq!(open.set.get("http.publicUrl").map(String::as_str), Some(format!("http://{org}.example.test:8080").as_str()));
        assert_eq!(open.set.get("files.maxUploadMb").map(String::as_str), Some("5"), "the plan's set");
        let id = world.store.org_by_slug(org).await.unwrap().unwrap().id;
        // R-11-3: only the org whose env source names a backup bucket gets the prefix, that of its own org.
        assert_eq!(open.set.get("backup.s3.prefix"), (org == "b").then_some(&id), "{org}");
        assert_eq!(open.set.get("files.s3.prefix"), None, "{org}");
        assert!(open.set.keys().all(|key| !key.starts_with("shard.org.")), "{org}: {:?}", open.set.keys());
        let keys: BTreeSet<&str> = open.set.keys().map(String::as_str).collect();
        assert!(ceilings.is_subset(&keys), "{org}: each ceiling is in set");
        assert_eq!(mode_of(&open.env_file), 0o600, "{org}");
        let env = std::fs::read_to_string(&open.env_file).unwrap();
        assert!(env.contains("FERROBASE_TEST_VALUE=1"), "{org}");
        assert_eq!(env.contains("FERROBASE_ONLY_B=1"), org == "b", "{org}: {env}");
    }
    assert_eq!(opens.iter().map(|open| open.org.as_str()).collect::<Vec<_>>(), ["a", "b"]);
}

// ---------------------------------------------------------------------------------------------------------------------
// P9 the exclusion and the back-off.

/// P9 (checklist 33): `open_failed` excludes that shard for the org (each next try starts a new shard); the third
/// failure in 10 minutes backs the org off (1 s, then 2 s on the test clock) with no new shard. The twins: a good org
/// still opens in the first shard; failures more than 10 minutes apart do not back off.
#[tokio::test]
async fn p9_open_failed_excludes_the_shard_and_three_failures_back_off() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 2).await;
    world.template().refuse_open.insert("a".into(), (500, "open_failed".into()));
    let failed = GetError::Unavailable { retry_after: RETRY_AFTER };
    for started in 1..=3 {
        assert_eq!(world.get("a").await.unwrap_err(), failed);
        assert_eq!(world.started(), started, "each try after open_failed starts a new shard");
    }
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: BACK_OFF_FIRST });
    assert_eq!(world.started(), 3, "no shard starts in the back-off");
    let b = world.get("b").await.unwrap();
    assert_eq!(b.shard().generation, world.shard(0).await.handle.generation, "a good org opens in the first shard");
    world.clock.advance(BACK_OFF_FIRST);
    assert_eq!(world.get("a").await.unwrap_err(), failed);
    assert_eq!(world.started(), 4);
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: BACK_OFF_FIRST * 2 }, "it doubles");

    world.ready("c", "shared", 3).await;
    world.template().refuse_open.insert("c".into(), (500, "open_failed".into()));
    // The live shards refuse `c` too: each try picks one of them.
    for n in 0..world.started() {
        world.shard(n).await.fake.state().refuse_open.insert("c".into(), (500, "open_failed".into()));
    }
    for _ in 0..4 {
        assert_eq!(world.get("c").await.unwrap_err(), failed, "failures 10 minutes apart do not back off");
        world.clock.advance(FAILURE_WINDOW + Duration::from_millis(1));
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// P10 the change of owner around the open and the close.

/// P10 (checklist 8, 23): with a uid base (the in-process helper), the directory goes to the shard's slot before the
/// open (the open waits at the gate while the give is recorded already) and back to the router after the close (not
/// while the close waits at its gate).
#[tokio::test]
async fn p10_the_give_runs_before_the_open_and_after_the_close() {
    let mut world = World::start(Mode::Helper, "cap = 3\n", true).await;
    world.ready("a", "shared", 1).await;
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let opening = world.spawn_get("a");
    let shard = world.shard(0).await;
    let slot = shard.handle.slot.expect("a slot in Helper mode");
    tokio::time::timeout(HANG_GUARD, shard.fake.opens_came(1)).await.expect("the open came");
    assert_eq!(world.gives_of("a"), [slot.owner()], "the give to the slot came before the open");
    gate.add_permits(1);
    drop(joined(opening).await.unwrap());
    let close_gate = Arc::new(Semaphore::new(0));
    shard.fake.state().close_gate = Some(Arc::clone(&close_gate));
    let closing = {
        let lifecycle = world.lifecycle.clone();
        ferrobase_spawn::spawn(async move { lifecycle.close("a").await })
    };
    tokio::time::timeout(HANG_GUARD, shard.fake.closes_came(1)).await.expect("the close came");
    assert_eq!(world.gives_of("a"), Vec::<Owner>::new(), "no give back while the shard holds the org");
    close_gate.add_permits(1);
    assert!(joined(closing).await.unwrap());
    assert_eq!(world.gives_of("a"), [Owner::Router], "the give back after the close");
}

/// The slot that the next job takes after the end of a shard that held an org: the org directory goes back to the
/// router's uid at the end of the shard unless it holds a hard link (`hard_link`).
async fn slot_after_the_end_of_the_shard(hard_link: bool) -> Option<Slot> {
    let world = World::start(Mode::Helper, "cap = 3\n", false).await;
    world.ready("b", "shared", 1).await;
    let request = world.get("b").await.unwrap();
    assert_eq!(request.shard().slot, Some(Slot(0)));
    let pid = request.shard().pid;
    drop(request);
    if hard_link {
        // The open made the data directory already.
        let data = world.root.join("orgs/b/data");
        assert!(data.is_dir());
        std::fs::write(data.join("x"), "x").unwrap();
        std::fs::hard_link(data.join("x"), data.join("y")).unwrap();
    }
    let mut events = world.lifecycle.events();
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()), nix::sys::signal::Signal::SIGKILL).unwrap();
    let released = life_event(&mut events, |event| matches!(event, LifeEvent::Released { .. })).await;
    assert_eq!(released, LifeEvent::Released { slug: "b".into(), given_back: !hard_link });
    assert!(matches!(world.lifecycle.route_state("b"), RouteState::Closed));
    world.shards.take_job_slot().unwrap()
}

/// P10 (checklist 8): after the end of a shard the slot is free once the org directory went back; when the give back
/// fails, the slot stays taken (the next job takes slot 1).
#[tokio::test]
async fn p10_the_slot_stays_taken_until_the_directory_went_back() {
    assert_eq!(slot_after_the_end_of_the_shard(false).await, Some(Slot(0)));
    assert_eq!(slot_after_the_end_of_the_shard(true).await, Some(Slot(1)));
}

// ---------------------------------------------------------------------------------------------------------------------
// P11 the limits of the opens and the waits.

/// P11 (checklist 27): the fifth open waits for a place while four run (`shards.maxOpens` = 4).
#[tokio::test]
async fn p11_the_fifth_open_waits_while_four_run() {
    let world = World::start(Mode::Direct, "cap = 10\n", false).await;
    let slugs = ["a", "b", "c", "d", "e"];
    for (n, slug) in slugs.into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let mut events = world.lifecycle.events();
    let gets: Vec<_> = slugs.iter().map(|slug| world.spawn_get(slug)).collect();
    let shard = world.shard(0).await;
    tokio::time::timeout(HANG_GUARD, shard.fake.opens_came(4)).await.expect("four opens came");
    life_event(&mut events, |event| matches!(event, LifeEvent::WaitingForPlace { .. })).await;
    assert_eq!(shard.fake.state().opens.len(), 4, "the fifth open waits");
    gate.add_permits(5);
    for get in gets {
        joined(get).await.unwrap();
    }
    assert_eq!(shard.fake.state().opens.len(), 5);
}

/// P11: the 101st waiting request of one org gets 503 (`Unavailable` with `Retry-After: 2`); the 100 that wait open.
#[tokio::test]
async fn p11_the_101st_waiting_request_of_one_org_is_refused() {
    let world = World::start(Mode::Direct, "cap = 10\n", false).await;
    world.ready("a", "shared", 1).await;
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let gets: Vec<_> = (0..100).map(|_| world.spawn_get("a")).collect();
    tokio::time::timeout(HANG_GUARD, world.lifecycle.waiting("a", 100)).await.expect("100 requests wait");
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    gate.add_permits(1);
    for get in gets {
        joined(get).await.unwrap();
    }
}

/// P11: at most 1000 requests wait in all: with 100 waiting for each of ten orgs, a request of an eleventh org is
/// refused; the 1000 that wait open.
#[tokio::test]
async fn p11_at_most_1000_requests_wait_in_all() {
    let world = World::start(Mode::Direct, "cap = 18\n", false).await;
    let slugs: Vec<String> = (0..11).map(|n| format!("o{n}")).collect();
    for (n, slug) in slugs.iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    let gate = Arc::new(Semaphore::new(0));
    world.template().open_gate = Some(Arc::clone(&gate));
    let mut gets = Vec::new();
    for slug in &slugs[..10] {
        gets.extend((0..100).map(|_| world.spawn_get(slug)));
        tokio::time::timeout(HANG_GUARD, world.lifecycle.waiting(slug, 100)).await.expect("100 requests wait");
    }
    assert_eq!(world.get(&slugs[10]).await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    gate.add_permits(10);
    for get in gets {
        joined(get).await.unwrap();
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// P12 no valid build.

/// P12 (checklist 55): an org with no build is `Unavailable`; it starts no shard and no build. The twin: an org with a
/// valid build opens. An org whose build is older than its inputs builds at its open (R-11-1, `org_ops` G21).
#[tokio::test]
async fn p12_an_org_with_no_build_is_unavailable_and_starts_no_build() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    let mut builds = world.builds.events();
    let new = NewOrg { slug: "none".into(), plan: "shared".into(), app: "one".into(), hidden: false };
    world.store.create_org(new, world.clock.now_ms()).await.unwrap();
    world.store.set_status("none", OrgStatus::Active).await.unwrap();
    assert_eq!(world.get("none").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    assert_eq!(world.started(), 0, "no shard");
    assert!(world.shards.sent_forms().is_empty(), "no shard and no build");
    assert!(!world.root.join("orgs/none/runtime").exists(), "no org file");
    assert!(matches!(builds.try_recv(), Err(broadcast::error::TryRecvError::Empty)), "no build event");
    world.ready("good", "shared", 3).await;
    assert_eq!(world.get("good").await.unwrap().slug(), "good");
    assert!(!world.shards.sent_forms().iter().any(|form| matches!(form, SpawnForm::Build { .. })));
    assert!(!matches!(builds.try_recv(), Ok(BuildEvent::Waiting { .. })));
}

// ---------------------------------------------------------------------------------------------------------------------
// P13 the fail-closed steps before the open.

/// The `error` lines of `capture`.
fn errors(capture: &ferrobase_testlog::Capturing) -> Vec<String> {
    capture.all().into_iter().filter(|event| event.level == tracing::Level::ERROR).map(|event| event.message).collect()
}

/// P13 (checklist 47): no `operator.env` source, and a source with a wrong mode: no shard, no open, and one `error`
/// line each. The twin: the good source opens.
#[tokio::test]
async fn p13_a_missing_or_open_env_source_gives_no_open() {
    let capture = ferrobase_testlog::Capturing::start();
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    let source = world.root.join("operator.env");
    std::fs::remove_file(&source).unwrap();
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    assert_eq!(errors(&capture).len(), 1, "{:?}", errors(&capture));
    std::fs::write(&source, "FERROBASE_TEST_VALUE=1\n").unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    assert_eq!(errors(&capture).len(), 2, "{:?}", errors(&capture));
    assert_eq!(world.started(), 0, "no shard and no open");
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(world.get("a").await.unwrap().slug(), "a");
    assert_eq!(world.opens(), [["a"]]);
    assert_eq!(errors(&capture).len(), 2, "the good case writes no error line");
}

/// P13 (checklist 47, 53): a give that the in-process helper refuses (`bad_path`: a hard-linked file in the org
/// directory) gives no `POST /shard/open` and one `error` line. The twin: with no hard link the org opens.
#[tokio::test]
async fn p13_a_failed_give_gives_no_open() {
    let capture = ferrobase_testlog::Capturing::start();
    let world = World::start(Mode::Helper, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    let data = world.root.join("orgs/a/data");
    private_dirs(&[world.root.join("orgs/a").as_path(), data.as_path()]);
    std::fs::write(data.join("x"), "x").unwrap();
    std::fs::hard_link(data.join("x"), data.join("y")).unwrap();
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    let shard = world.shard(0).await;
    assert!(shard.fake.state().opens.is_empty(), "no POST /shard/open");
    let lines = errors(&capture);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("cannot be given to its shard"), "{lines:?}");
    std::fs::remove_file(data.join("y")).unwrap();
    assert_eq!(world.get("a").await.unwrap().slug(), "a");
    assert_eq!(world.opens(), [["a"]]);
    assert_eq!(errors(&capture).len(), 1, "the good case writes no error line");
}

// ---------------------------------------------------------------------------------------------------------------------
// P14 the hooks of the admin ops.

/// P14 (ruling 51): `org suspend`, `org delete` and `org plan --now` of an open org close it and give its directory
/// back (the in-process helper records the gives); the plan change builds the org and opens it again with the new
/// plan. The twin: the suspend of a closed org sends no close.
#[tokio::test]
async fn p14_the_hooks_close_the_org_and_give_its_directory_back() {
    let mut world = World::start(Mode::Helper, "cap = 5\n", true).await;
    let admin =
        Admin::start(world.store.clone(), &world.settings, Arc::new(world.lifecycle.clone()), Arc::clone(&world.timer)).await.unwrap();
    for (n, slug) in ["a", "b", "c", "d"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    for slug in ["a", "b", "c"] {
        drop(world.get(slug).await.unwrap());
    }
    let shard = world.shard(0).await;
    let slot = shard.handle.slot.unwrap();
    for slug in ["a", "b", "c"] {
        assert_eq!(world.gives_of(slug), [slot.owner()], "{slug}");
    }

    admin.run(AdminOp::OrgSuspend { slug: "a".into() }).await.unwrap();
    admin.run(AdminOp::OrgDelete { slug: "b".into() }).await.unwrap();
    for slug in ["a", "b"] {
        assert_eq!(world.gives_of(slug), [Owner::Router], "{slug}");
        assert!(matches!(world.lifecycle.route_state(slug), RouteState::Closed), "{slug}");
    }

    admin.run(AdminOp::OrgPlan { slug: "c".into(), plan: "bigger".into(), now: true }).await.unwrap();
    let gives = world.gives_of("c");
    assert_eq!(gives.first(), Some(&Owner::Router), "the close gives the directory back first: {gives:?}");
    assert_eq!(gives.last(), Some(&slot.owner()), "the open gives it to the shard again: {gives:?}");
    let row = world.store.org_by_slug("c").await.unwrap().unwrap();
    assert_eq!(row.plan, "bigger");
    let hash = OrgFiles::hash(&row, &world.settings.plans["bigger"], &world.settings).unwrap();
    assert_eq!(row.inputs_hash, Some(world.stamp(&hash)), "the build has the new org files");
    let opens: Vec<_> = shard.fake.state().opens.iter().filter(|open| open.org == "c").cloned().collect();
    assert_eq!(opens.len(), 2, "opened again");
    assert_eq!(opens[1].set.get("files.maxUploadMb").map(String::as_str), Some("50"), "with the new plan");
    assert!(matches!(world.lifecycle.route_state("c"), RouteState::Open(_)));

    let closes: Vec<String> = shard.fake.state().closes.iter().map(|close| close.org.clone()).collect();
    admin.run(AdminOp::OrgSuspend { slug: "d".into() }).await.unwrap();
    assert_eq!(shard.fake.state().closes.iter().map(|close| close.org.clone()).collect::<Vec<_>>(), closes, "no close of a closed org");
    assert_eq!(closes, ["a", "b", "c"]);
    assert_eq!(world.gives_of("d"), Vec::<Owner>::new(), "no give of a closed org");
}

// ---------------------------------------------------------------------------------------------------------------------
// Fix round 1.

/// Kills the shard `shard` with SIGKILL and waits for its end.
async fn kill(shard: &Attached) {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(shard.handle.pid).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL).unwrap();
    tokio::time::timeout(HANG_GUARD, shard.handle.ended()).await.expect("the shard ended");
}

/// The `Released` events of the orgs `slugs`, as a set.
async fn released(events: &mut broadcast::Receiver<LifeEvent>, slugs: &[&str]) -> BTreeSet<(String, bool)> {
    let mut found = BTreeSet::new();
    while found.len() < slugs.len() {
        let event = life_event(events, |event| matches!(event, LifeEvent::Released { slug, .. } if slugs.contains(&slug.as_str()))).await;
        if let LifeEvent::Released { slug, given_back } = event {
            found.insert((slug, given_back));
        }
    }
    found
}

/// I1: a close whose caller goes away (an admin client that disconnects) still ends: the route ends `Closed` and the
/// directory goes back. The twin: a close whose caller waits gives `true`.
#[tokio::test]
async fn i1_a_close_ends_when_its_caller_goes_away() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 2).await;
    drop(world.get("a").await.unwrap());
    drop(world.get("b").await.unwrap());
    let shard = world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    shard.fake.state().close_gate = Some(Arc::clone(&gate));
    let mut events = world.lifecycle.events();
    let closing = {
        let lifecycle = world.lifecycle.clone();
        ferrobase_spawn::spawn(async move { lifecycle.close("a").await })
    };
    tokio::time::timeout(HANG_GUARD, shard.fake.closes_came(1)).await.expect("the close came");
    closing.abort();
    let closing = tokio::time::timeout(HANG_GUARD, closing).await.expect("the caller ended");
    assert!(closing.is_err_and(|error| error.is_cancelled()), "the caller went away");
    gate.add_permits(2);
    assert_eq!(released(&mut events, &["a"]).await, BTreeSet::from([("a".to_string(), true)]));
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
    assert!(world.lifecycle.close("b").await.unwrap(), "the twin: the caller waits");
    assert!(matches!(world.lifecycle.route_state("b"), RouteState::Closed));
}

/// The gives of `a` when its open waits at the give gate after the pick of shard 0, and (`end`) shard 0 ends there
/// and a new shard takes its slot 0.
async fn gives_when_the_shard_ends_before_the_give(end: bool) -> Vec<Owner> {
    let mut world = World::start(Mode::Helper, "cap = 3\n", true).await;
    world.ready("b", "shared", 1).await;
    world.ready("a", "shared", 2).await;
    drop(world.get("b").await.unwrap());
    let shard = world.shard(0).await;
    assert_eq!(shard.handle.slot, Some(Slot(0)));
    let gate = Arc::new(Semaphore::new(0));
    world.lifecycle.give_gate(Arc::clone(&gate));
    let mut events = world.lifecycle.events();
    let opening = world.spawn_get("a");
    let before = life_event(&mut events, |event| matches!(event, LifeEvent::BeforeGive { .. })).await;
    assert_eq!(before, LifeEvent::BeforeGive { slug: "a".into(), generation: shard.handle.generation });
    world.gives_of("a");
    if end {
        kill(&shard).await;
        assert_eq!(released(&mut events, &["b"]).await, BTreeSet::from([("b".to_string(), true)]));
        let key = ShardKey { app: world.app.canonicalize().unwrap(), binary: [9; 32] };
        let newer = tokio::time::timeout(HANG_GUARD, world.shards.start(&key, 1)).await.expect("the start ended").unwrap();
        assert_eq!(newer.slot, Some(Slot(0)), "the newer shard has the slot of the ended one");
        // The end was a crash: a start of the key of `a` backs off until then.
        world.clock.advance(ferrobase_router::supervise::BACK_OFF_FIRST);
    }
    gate.add_permits(2);
    let opened = joined(opening).await;
    // The gives first: a give to the slot of the ended shard is the defect, and the open then fails too.
    let gives = world.gives_of("a");
    let first = if end { Owner::Slot(1) } else { Owner::Slot(0) };
    assert_eq!(gives.first(), Some(&first), "the first give of `a` (end: {end}): {gives:?}");
    assert_eq!(opened.unwrap().slug(), "a");
    gives
}

/// I2 (checklist 8): a shard that ends between the pick and the give gets no directory, and the directory never goes
/// to the slot that a newer shard took; the org opens in another shard. The twin: with a live shard, the directory goes
/// to its slot.
#[tokio::test]
async fn i2_a_shard_that_ends_before_the_give_gets_no_directory() {
    assert_eq!(gives_when_the_shard_ends_before_the_give(true).await, [Owner::Slot(1)]);
    assert_eq!(gives_when_the_shard_ends_before_the_give(false).await, [Owner::Slot(0)]);
}

/// I3 (checklist 4, 8): at the end of a shard, an org that it held after an open with no answer (`a`) and after a
/// refused close (`c`) goes back to the router's uid, and the slot is free again. The twin: an org that closed before
/// (`b`) gets no other give.
#[tokio::test]
async fn i3_the_end_of_a_shard_gives_back_each_org_that_it_held() {
    let mut world = World::start(Mode::Helper, "cap = 3\n", true).await;
    for (n, slug) in ["a", "b", "c"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    drop(world.get("b").await.unwrap());
    let shard = world.shard(0).await;
    let slot = shard.handle.slot.unwrap().owner();
    shard.fake.state().drop_open = true;
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    shard.fake.state().drop_open = false;
    drop(world.get("c").await.unwrap());
    shard.fake.state().refuse.insert(CLOSE_PATH.to_string(), (500, "stop_failed".to_string()));
    assert!(world.lifecycle.close("c").await.is_err());
    shard.fake.state().refuse.remove(CLOSE_PATH);
    assert!(world.lifecycle.close("b").await.unwrap());
    assert_eq!(world.gives_of("a"), [slot]);
    assert_eq!(world.gives_of("b"), [slot, Owner::Router]);
    assert_eq!(world.gives_of("c"), [slot]);
    let mut events = world.lifecycle.events();
    kill(&shard).await;
    let found = released(&mut events, &["a", "c"]).await;
    assert_eq!(found, BTreeSet::from([("a".to_string(), true), ("c".to_string(), true)]));
    assert_eq!(world.gives_of("a"), [Owner::Router]);
    assert_eq!(world.gives_of("c"), [Owner::Router]);
    assert_eq!(world.gives_of("b"), Vec::<Owner>::new(), "the twin: no other give");
    assert_eq!(world.shards.take_job_slot().unwrap(), Some(Slot(0)), "the slot is free again");
}

/// I4 (checklist 4): after an open with no answer the shard holds the org: the next request sends the close to that
/// shard first, then opens. The twin: while that close is refused, no open is sent and no shard starts.
#[tokio::test]
async fn i4_an_open_with_no_answer_is_closed_before_the_next_open() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    world.template().drop_open = true;
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    let shard = world.shard(0).await;
    {
        let mut state = shard.fake.state();
        state.drop_open = false;
        state.refuse.insert(CLOSE_PATH.to_string(), (500, "stop_failed".to_string()));
    }
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    assert_eq!(shard.fake.state().refused.get(CLOSE_PATH), Some(&1), "the close went to the shard that holds the org");
    assert_eq!((world.open_count(), world.started()), (1, 1), "no open and no shard while the close is refused");
    shard.fake.state().refuse.remove(CLOSE_PATH);
    let request = world.get("a").await.unwrap();
    assert_eq!(request.shard().generation, shard.handle.generation);
    assert_eq!(shard.fake.state().closes.iter().map(|close| close.org.as_str()).collect::<Vec<_>>(), ["a"]);
    assert_eq!(world.open_count(), 2);
}

/// M1: an org of a plan that does not share opens again in its own empty shard, and another such org gets a shard of
/// its own; a `memory_full` answer of its shard moves it to a new shard of its own.
#[tokio::test]
async fn m1_a_plan_that_does_not_share_reuses_its_own_shard() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "solo", 1).await;
    world.ready("b", "solo", 2).await;
    drop(world.get("a").await.unwrap());
    assert!(world.lifecycle.close("a").await.unwrap());
    drop(world.get("a").await.unwrap());
    assert_eq!(world.started(), 1, "the own shard again");
    drop(world.get("b").await.unwrap());
    assert_eq!(world.opens(), vec![vec!["a", "a"], vec!["b"]]);
    assert!(world.lifecycle.close("a").await.unwrap());
    world.shard(0).await.fake.state().refuse.insert(OPEN_PATH.to_string(), (503, "memory_full".to_string()));
    let request = world.get("a").await.unwrap();
    assert_eq!(request.shard().generation, world.shard(2).await.handle.generation);
    assert_eq!(world.opens()[2], ["a"]);
}

/// M1b: a full shard of its own that holds no org stops and leaves the table: two full answers in a row from new
/// shards of a plan that does not share start the one retry shard each and no more, and the slot of the first full
/// shard is free again after its end. The fakes ignore SIGTERM (I-1): each full shard gets SIGTERM, then SIGKILL after
/// `KILL_AFTER` on the test clock.
#[tokio::test]
async fn m1b_a_full_shard_of_its_own_stops() {
    let mut world = World::start(Mode::Helper, "cap = 3\n", true).await;
    world.shards_ignore_term();
    world.ready("a", "solo", 1).await;
    for _ in 0..2 {
        world.template().refuse_next_open.push_back((503, "memory_full".into()));
    }
    let request = world.get("a").await.unwrap();
    assert_eq!(world.started(), 3, "the two full shards and the one that opened");
    assert_eq!(request.shard().generation, world.shard(2).await.handle.generation);
    let mut full_children = Vec::new();
    for i in 0..2 {
        full_children.push((world.shard(i).await.handle.child.id, Sig::Term));
    }
    assert_eq!(world.signals(), full_children, "a SIGTERM to each full shard");
    world.clock.advance(KILL_AFTER);
    for i in 0..2 {
        let full = world.shard(i).await;
        tokio::time::timeout(HANG_GUARD, full.handle.ended()).await.expect("the full shard stopped");
    }
    // The open shard can have the slot of a full shard that ended first; each other slot is free.
    let open_slot = request.shard().slot.unwrap();
    let lowest_free = if open_slot == Slot(0) { Slot(1) } else { Slot(0) };
    assert_eq!(world.shards.take_job_slot().unwrap(), Some(lowest_free), "the slots of the full shards are free");
}

/// The inode of each org file of `a`.
fn inodes(world: &World) -> [u64; 2] {
    use std::os::unix::fs::MetadataExt as _;
    let runtime = world.root.join("orgs/a/runtime");
    ["set.json", "operator.env"].map(|name| std::fs::metadata(runtime.join(name)).unwrap().ino())
}

/// M5: an open of an org whose org files did not change writes nothing (the files keep their inodes); a missing file
/// is written again.
#[tokio::test]
async fn m5_an_open_writes_the_org_files_only_when_needed() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let first = inodes(&world);
    assert!(world.lifecycle.close("a").await.unwrap());
    drop(world.get("a").await.unwrap());
    assert_eq!(inodes(&world), first, "no write");
    assert!(world.lifecycle.close("a").await.unwrap());
    std::fs::remove_file(world.root.join("orgs/a/runtime/set.json")).unwrap();
    drop(world.get("a").await.unwrap());
    assert_eq!(mode_of(&world.root.join("orgs/a/runtime/set.json")), 0o600, "written again");
}

/// M6 (checklist 4, 33): a close that the shard refuses counts as a failure: after three, the org backs off and no
/// request sends a new close. The twin: after the back-off, with the close accepted, the org opens.
#[tokio::test]
async fn m6_a_refused_close_backs_off() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    shard.fake.state().refuse.insert(CLOSE_PATH.to_string(), (500, "stop_failed".to_string()));
    assert!(world.lifecycle.close("a").await.is_err());
    for _ in 0..2 {
        assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    }
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: BACK_OFF_FIRST });
    assert_eq!(shard.fake.state().refused.get(CLOSE_PATH), Some(&3), "no close in the back-off");
    shard.fake.state().refuse.remove(CLOSE_PATH);
    world.clock.advance(BACK_OFF_FIRST);
    assert_eq!(world.get("a").await.unwrap().slug(), "a");
}

// ---------------------------------------------------------------------------------------------------------------------
// The carried items of Task 8 (C2-C4).

/// The kinds of the events of the org `slug`, in order.
async fn event_kinds(world: &World, slug: &str) -> Vec<String> {
    let id = world.store.org_by_slug(slug).await.unwrap().unwrap().id;
    world.store.events(&id).await.unwrap().into_iter().map(|event| event.kind).collect()
}

/// C2 (checklist 4): a `not_open` answer to a close does not prove that the shard does not hold the org. While
/// `GET /shard/orgs` still names the org, the close is an error, the shard holds the org, and a request opens
/// nothing. The twin: when the shard no longer names it, the same answer is a close, and the org opens.
#[tokio::test]
async fn c2_not_open_is_a_close_only_when_the_shard_does_not_name_the_org() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    shard.fake.state().refuse.insert(CLOSE_PATH.to_string(), (404, "not_open".to_string()));
    assert!(world.lifecycle.close("a").await.is_err(), "the shard still names the org: no close");
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    assert_eq!(shard.fake.state().refused.get(CLOSE_PATH), Some(&2), "the request asked the holder to close it again");
    assert_eq!(world.open_count(), 1, "no open while the shard can hold the org");
    shard.fake.state().orgs.remove("a");
    assert!(world.lifecycle.close("a").await.unwrap(), "the twin: the shard does not name the org: a close");
    shard.fake.state().refuse.remove(CLOSE_PATH);
    assert_eq!(world.get("a").await.unwrap().slug(), "a");
    assert_eq!(world.open_count(), 2);
}

/// C3: a close that ends because its shard crashed records `crash`, not `close`. The twin: a close that the shard
/// answers records `close`.
#[tokio::test]
async fn c3_a_close_on_a_crashed_shard_records_crash() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 2).await;
    drop(world.get("a").await.unwrap());
    drop(world.get("b").await.unwrap());
    let shard = world.shard(0).await;
    assert!(world.lifecycle.close("b").await.unwrap());
    assert_eq!(event_kinds(&world, "b").await, ["open", "close"], "the twin");
    shard.fake.state().close_gate = Some(Arc::new(Semaphore::new(0)));
    let closing = {
        let lifecycle = world.lifecycle.clone();
        ferrobase_spawn::spawn(async move { lifecycle.close("a").await })
    };
    tokio::time::timeout(HANG_GUARD, shard.fake.closes_came(2)).await.expect("the close came");
    kill(&shard).await;
    assert!(joined(closing).await.unwrap(), "the end of the shard ends the close");
    assert_eq!(event_kinds(&world, "a").await, ["open", "crash"]);
}

/// C4: while the end hook of an ended shard has not run, the route of its org is not `Open`. The twin: before the
/// end, the route is `Open`; after the hook, `Closed`.
#[tokio::test]
async fn c4_an_ended_shard_gives_no_open_route() {
    let world = World::start(Mode::Direct, "cap = 3\n", false).await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Open(_)), "the twin: before the end");
    let gate = Arc::new(Semaphore::new(0));
    world.lifecycle.end_gate(Arc::clone(&gate));
    let mut events = world.lifecycle.events();
    kill(&shard).await;
    let before = life_event(&mut events, |event| matches!(event, LifeEvent::BeforeEnd { .. })).await;
    assert_eq!(before, LifeEvent::BeforeEnd { slug: "a".into(), generation: shard.handle.generation });
    let state = world.lifecycle.route_state("a");
    assert!(!matches!(state, RouteState::Open(_)), "an ended shard gives no open route: {state:?}");
    gate.add_permits(1);
    assert_eq!(released(&mut events, &["a"]).await, BTreeSet::from([("a".to_string(), true)]));
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
}
