//! The idle close (park), the crash of a shard, the loss of the root helper and the stop of the router (plan 9-2,
//! Task 8: K1-K8).
//!
//! The tests run `Placement`, `Lifecycle` and `Idle` in the test's process over `Privileged::Direct` or over the
//! in-process helper of ruling 41 (`HelperConfig::for_test`), on a `TestClock`. Each shard is a fake `ferrobase` (a
//! shell script that writes the ready line and lives); after its ready line the hook of `Shards::on_ready` binds a
//! `FakeShard` on its three socket paths. The fake gives `lastActivityMs` = the time of the open on the test clock,
//! and a request through `Lifecycle::get` does not change it: the router's own time of the last request does.
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes. Sets are compared as sets.
use std::{
    collections::BTreeSet,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ferrobase_router::{
    builds::Builds,
    child::RunEvent,
    front::Front,
    helper::{self, HelperConfig, checks::HelloFields, wire::Request},
    idle::{Idle, IdleEvent},
    lifecycle::{GetError, LifeEvent, Lifecycle, OrgRequest, RETRY_AFTER, RouteState},
    org_files::OrgFiles,
    place::Placement,
    privileged::{Direct, Expect, HelperClient, Privileged, sha256_file},
    root::Root,
    serve,
    settings::{PrivMode, RouterSettings},
    store::{NewOrg, OrgStatus, Store},
    supervise::{ShardHandle, Shards},
    test_support::FakeShard,
    uids::{GiveTarget, Owner},
};
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use tokio::sync::{Semaphore, broadcast, mpsc, watch};

use crate::common::{fake_bin, private_dir};

/// The first uid of the range of the in-process helper (`HelperConfig::for_test`).
const UID_BASE: u32 = 3_999_100;

/// The count of uids of the range of the in-process helper.
const UID_RANGE: u32 = 8;

/// The hash of the binary in the shard key of the tests.
const BINARY: [u8; 32] = [7; 32];

/// The `idleMinutes` of the plan `shared`.
const IDLE_MINUTES: u64 = 5;

/// The fake `ferrobase`: `shard` writes the ready line that names the three socket paths of its arguments and lives.
const FAKE: &str = r#"if [ "$1" = shard ]; then
    printf '{"event":"ready","configSocket":"%s","httpSocket":"%s","listenSocket":"%s"}\n' "$3" "$5" "$7"
    exec sleep 300
fi
exit 1"#;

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

/// A started shard and the fake that serves its sockets.
struct Attached {
    handle: ShardHandle,
    fake: FakeShard,
}

/// The parts of a router of a test, with their root, clock and privileged steps.
struct World {
    _parent: tempfile::TempDir,
    root: PathBuf,
    bin: PathBuf,
    clock: TestClock,
    timer: Arc<dyn Timer>,
    settings: Arc<RouterSettings>,
    shards: Shards,
    store: Store,
    placement: Placement,
    lifecycle: Lifecycle,
    idle: Idle,
    attached: Arc<Mutex<Vec<Arc<Attached>>>>,
    count: watch::Receiver<usize>,
    /// The requests of the helper that no call took yet (`Helper` mode).
    requests: Option<mpsc::UnboundedReceiver<Request>>,
    /// The tasks of the in-process helpers.
    helpers: Vec<tokio::task::JoinHandle<Result<(), helper::HelperError>>>,
    /// The stop of the first helper (a test seam of the loss of the helper).
    stop: Option<watch::Sender<bool>>,
}

impl Drop for World {
    fn drop(&mut self) {
        for task in &self.helpers {
            task.abort();
        }
    }
}

/// Writes `text` into `path` with mode 0600.
fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Starts an in-process helper of `root` with a recorder and the stop `stop`; ends when it serves.
async fn start_helper(
    root: &Path,
    bin: &Path,
    timer: &Arc<dyn Timer>,
    stop: Option<watch::Receiver<bool>>,
) -> (tokio::task::JoinHandle<Result<(), helper::HelperError>>, mpsc::UnboundedReceiver<Request>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let mut config = HelperConfig::for_test(root, bin).with_requests(sender);
    if let Some(stop) = stop {
        config = config.with_stop(stop);
    }
    let mut events = config.events();
    let task = ferrobase_spawn::spawn(helper::serve(config, Arc::clone(timer)));
    tokio::time::timeout(HANG_GUARD, async { while events.recv().await.unwrap() != RunEvent::Serving {} })
        .await
        .expect("the helper serves");
    (task, receiver)
}

impl World {
    /// A world in `mode` with the keys `shards` of `[shards]`.
    async fn start(mode: Mode, shards: &str) -> World {
        let parent = private_dir();
        let root = parent.path().join("root");
        let app = parent.path().join("app");
        std::fs::create_dir(&app).unwrap();
        let bin = fake_bin(parent.path(), "ferrobase", FAKE);
        let clock = TestClock::at(1_000_000);
        let timer: Arc<dyn Timer> = Arc::new(clock.clone());
        let mut shards_toml = shards.to_string();
        if mode == Mode::Helper {
            shards_toml.push_str(&format!("\nuidBase = {UID_BASE}\nuidRange = {UID_RANGE}\n"));
        }
        let text = format!(
            "[router]\nbaseDomain = \"example.test\"\npublicScheme = \"http\"\npublicPort = 8080\nferrobaseBin = \"{}\"\n\n\
             [router.http]\nbind = \"127.0.0.1:0\"\n\n[apps]\none = \"{}\"\n\n\
             [plans.shared]\nshared = true\nidleMinutes = {IDLE_MINUTES}\n\n\
             [plans.never]\nshared = true\nidleMinutes = 0\n\n[shards]\n{shards_toml}\n",
            bin.display(),
            app.display(),
        );
        let settings = Arc::new(RouterSettings::parse(root.clone(), &text).unwrap());
        let (privileged, helpers, requests, stop) = match mode {
            Mode::Direct => {
                std::fs::create_dir(&root).unwrap();
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
                private_file(&root.join("router.toml"), &text);
                Root::check(&root, PrivMode::Direct).unwrap();
                (Privileged::Direct(Direct::with(&root, &bin, None, Arc::clone(&timer)).unwrap()), Vec::new(), None, None)
            }
            Mode::Helper => {
                let (stop, stopped) = watch::channel(false);
                let (task, requests) = start_helper(&root, &bin, &timer, Some(stopped)).await;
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
                (Privileged::Helper(client), vec![task], Some(requests), Some(stop))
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
            placement.clone(),
            builds,
            Arc::clone(&privileged),
            shards.clone(),
            Arc::clone(&timer),
        );
        let idle =
            Idle::new(lifecycle.clone(), placement.clone(), shards.clone(), store.clone(), Arc::clone(&settings), Arc::clone(&timer));
        let attached = Arc::new(Mutex::new(Vec::new()));
        let (counter, count) = watch::channel(0usize);
        {
            let (attached, timer) = (Arc::clone(&attached), Arc::clone(&timer));
            shards.on_ready(Arc::new(move |handle: &ShardHandle| {
                let fake = FakeShard::bind(&handle.config, &handle.http, &handle.listen, Arc::clone(&timer)).unwrap();
                let mut attached = attached.lock().unwrap_or_else(PoisonError::into_inner);
                attached.push(Arc::new(Attached { handle: handle.clone(), fake }));
                counter.send_replace(attached.len());
            }));
        }
        World {
            _parent: parent,
            root,
            bin,
            clock,
            timer,
            settings,
            shards,
            store,
            placement,
            lifecycle,
            idle,
            attached,
            count,
            requests,
            helpers,
            stop,
        }
    }

    /// Makes the org `slug` of `plan`, `active`, with a valid build: the key `key_for(n)` and the hash of its org files.
    async fn ready(&self, slug: &str, plan: &str, n: u8) {
        let new = NewOrg { slug: slug.into(), plan: plan.into(), app: "one".into(), hidden: false };
        self.store.create_org(new, self.timer.now_ms()).await.unwrap();
        self.store.set_status(slug, OrgStatus::Active).await.unwrap();
        let row = self.store.org_by_slug(slug).await.unwrap().unwrap();
        let hash = OrgFiles::hash(&row, &self.settings.plans[plan], &self.settings).unwrap();
        self.store.set_build(slug, &key_for(n), &hash.0).await.unwrap();
    }

    /// The `i`th shard that started (from 0), after it started.
    async fn shard(&self, i: usize) -> Arc<Attached> {
        let mut count = self.count.clone();
        tokio::time::timeout(HANG_GUARD, count.wait_for(|count| *count > i)).await.expect("the shard started").unwrap();
        Arc::clone(&self.attached.lock().unwrap_or_else(PoisonError::into_inner)[i])
    }

    /// `get` of `slug`, with the hang guard.
    async fn get(&self, slug: &str) -> Result<OrgRequest, GetError> {
        tokio::time::timeout(HANG_GUARD, self.lifecycle.get(slug)).await.expect("the get ended")
    }

    /// A sweep at the time of the test clock, with the hang guard.
    async fn sweep(&self) -> ferrobase_router::idle::Swept {
        tokio::time::timeout(HANG_GUARD, self.idle.sweep(self.timer.now_ms())).await.expect("the sweep ended")
    }

    /// The sweep at the time of the test clock on its own task.
    fn spawn_sweep(&self) -> tokio::task::JoinHandle<ferrobase_router::idle::Swept> {
        let (idle, now) = (self.idle.clone(), self.timer.now_ms());
        ferrobase_spawn::spawn(async move { idle.sweep(now).await })
    }

    /// The requests that the helper got since the last call, in order.
    fn requests(&mut self) -> Vec<Request> {
        let receiver = self.requests.as_mut().unwrap();
        let mut taken = Vec::new();
        while let Ok(request) = receiver.try_recv() {
            taken.push(request);
        }
        taken
    }

    /// The kinds of the events of the org `slug`, in order.
    async fn event_kinds(&self, slug: &str) -> Vec<String> {
        let id = self.store.org_by_slug(slug).await.unwrap().unwrap().id;
        self.store.events(&id).await.unwrap().into_iter().map(|event| event.kind).collect()
    }

    /// True when the route of `slug` is open.
    fn is_open(&self, slug: &str) -> bool {
        matches!(self.lifecycle.route_state(slug), RouteState::Open(_))
    }
}

/// The orgs of the gives of an org directory in `requests`, with their owner, in order.
fn org_gives(requests: &[Request]) -> Vec<(String, Owner)> {
    requests
        .iter()
        .filter_map(|request| match request {
            Request::Give { target: GiveTarget::Org(org), to } => Some((org.clone(), *to)),
            _ => None,
        })
        .collect()
}

/// The names of `requests`, in order.
fn names(requests: &[Request]) -> Vec<&'static str> {
    requests.iter().map(Request::name).collect()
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

/// The `Released` event of the org `slug`: true when its directory went back.
async fn released(events: &mut broadcast::Receiver<LifeEvent>, slug: &str) -> bool {
    match life_event(events, |event| matches!(event, LifeEvent::Released { slug: one, .. } if one == slug)).await {
        LifeEvent::Released { given_back, .. } => given_back,
        _ => unreachable!("the pick takes only `Released`"),
    }
}

/// Sends SIGKILL to the process of `shard`.
fn kill_pid(shard: &Attached) {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(shard.handle.pid).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL).unwrap();
}

/// Sends SIGKILL to the process of `shard` and waits for its end.
async fn kill(shard: &Attached) {
    kill_pid(shard);
    tokio::time::timeout(HANG_GUARD, shard.handle.ended()).await.expect("the shard ended");
}

/// The pid files of the shards below `root`.
fn pid_files(root: &Path) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let Ok(shards) = std::fs::read_dir(root.join("run")) else { return found };
    for shard in shards {
        let Ok(files) = std::fs::read_dir(shard.unwrap().path()) else { continue };
        for file in files {
            let path = file.unwrap().path();
            if path.extension().is_some_and(|extension| extension == "pid") {
                found.insert(path);
            }
        }
    }
    found
}

/// The minutes `minutes` as a duration.
fn minutes(minutes: u64) -> Duration {
    Duration::from_secs(minutes * 60)
}

// ---------------------------------------------------------------------------------------------------------------------

/// K1: an idle org is parked after the `idleMinutes` of its plan (twin: one ms before, it stays open); one request
/// resets the time; `idleMinutes = 0` never parks.
#[tokio::test]
async fn k1_an_idle_org_is_parked_after_its_plans_time() {
    let world = World::start(Mode::Direct, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 1).await;
    world.ready("n", "never", 1).await;
    for slug in ["a", "b", "n"] {
        drop(world.get(slug).await.unwrap());
    }
    world.clock.advance(minutes(IDLE_MINUTES - 1));
    drop(world.get("b").await.unwrap());
    world.clock.advance(minutes(1) - Duration::from_millis(1));
    assert_eq!(world.sweep().await.parked, BTreeSet::new(), "one ms before the idle time, no org is parked");
    world.clock.advance(Duration::from_millis(1));
    assert_eq!(world.sweep().await.parked, BTreeSet::from(["a".to_string()]), "a is idle; b had a request; n never parks");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
    assert_eq!(world.event_kinds("a").await, ["open", "park"]);
    assert!(world.is_open("b") && world.is_open("n"));
    world.clock.advance(minutes(IDLE_MINUTES - 1));
    assert_eq!(world.sweep().await.parked, BTreeSet::from(["b".to_string()]), "the request of b reset its time");
    world.clock.advance(minutes(60));
    assert_eq!(world.sweep().await.parked, BTreeSet::new(), "idleMinutes = 0 never parks");
    assert!(world.is_open("n"));
}

/// K2: a crash marks the orgs of the shard closed (event `crash`, the directory goes back); the next request opens
/// the org in a new shard after the back-off of the key (twin: before the back-off it is unavailable).
#[tokio::test]
async fn k2_a_crash_closes_the_orgs_and_the_next_request_opens_after_the_back_off() {
    let world = World::start(Mode::Direct, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    drop(world.get("b").await.unwrap());
    let mut events = world.lifecycle.events();
    let first = world.shard(0).await;
    kill(&first).await;
    assert!(released(&mut events, "a").await);
    assert!(released(&mut events, "b").await);
    for slug in ["a", "b"] {
        assert!(matches!(world.lifecycle.route_state(slug), RouteState::Closed), "{slug}");
        assert_eq!(world.event_kinds(slug).await, ["open", "crash"], "{slug}");
    }
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: Duration::from_secs(1) }, "the back-off");
    world.clock.advance(Duration::from_secs(1));
    let request = world.get("a").await.unwrap();
    assert_ne!(request.shard().generation, first.handle.generation, "a new shard");
    assert_eq!(world.shard(1).await.fake.state().opens.len(), 1);
}

/// K3: a shard with no org stops after `shards.idleStopMinutes` (twin: one ms before, it runs).
#[tokio::test]
async fn k3_an_empty_shard_stops_after_its_idle_stop_time() {
    let world = World::start(Mode::Direct, "cap = 3\nidleStopMinutes = 10\n").await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    assert!(world.lifecycle.close("a").await.unwrap());
    assert_eq!(world.sweep().await.stopped, BTreeSet::new(), "the first sweep sees the shard empty");
    world.clock.advance(minutes(10) - Duration::from_millis(1));
    assert_eq!(world.sweep().await.stopped, BTreeSet::new(), "one ms before the idle stop time, the shard runs");
    assert!(!shard.handle.has_ended());
    world.clock.advance(Duration::from_millis(1));
    assert_eq!(world.sweep().await.stopped, BTreeSet::from([shard.handle.name.clone()]));
    let exit = tokio::time::timeout(HANG_GUARD, shard.handle.ended()).await.expect("the shard ended");
    assert!(!exit.crashed, "a stop is no crash");
    assert!(world.placement.running().is_empty());
}

/// K4: an open sync socket (or a listener connection) keeps the org open; the twin with none is parked.
#[tokio::test]
async fn k4_an_open_sync_socket_keeps_the_org_open() {
    let world = World::start(Mode::Direct, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    world.clock.advance(minutes(IDLE_MINUTES + 1));
    shard.fake.state().orgs.get_mut("a").unwrap().sockets = 1;
    assert_eq!(world.sweep().await.parked, BTreeSet::new(), "a sync socket keeps the org open");
    {
        let mut state = shard.fake.state();
        let report = state.orgs.get_mut("a").unwrap();
        report.sockets = 0;
        report.listener_conns = 1;
    }
    assert_eq!(world.sweep().await.parked, BTreeSet::new(), "a listener connection keeps the org open");
    shard.fake.state().orgs.get_mut("a").unwrap().listener_conns = 0;
    assert_eq!(world.sweep().await.parked, BTreeSet::from(["a".to_string()]), "the twin: no socket, parked");
}

/// K5: the stop of the router stops each shard and releases each org; no pid file is left, so the next start reaps
/// nothing.
#[tokio::test]
async fn k5_the_stop_closes_every_shard_and_the_next_start_reaps_nothing() {
    let world = World::start(Mode::Direct, "cap = 1\n").await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    drop(world.get("b").await.unwrap());
    let shards = [world.shard(0).await, world.shard(1).await];
    assert_eq!(pid_files(&world.root).len(), 2, "each shard has its pid file");
    let front = Front::new(world.lifecycle.clone(), Arc::clone(&world.settings), Arc::clone(&world.timer));
    tokio::time::timeout(HANG_GUARD, serve::stop(&front, &world.shards, &world.placement)).await.expect("the stop ended");
    for shard in &shards {
        assert!(shard.handle.has_ended());
    }
    assert_eq!(world.shards.live(), 0);
    assert!(world.placement.running().is_empty());
    for slug in ["a", "b"] {
        assert!(matches!(world.lifecycle.route_state(slug), RouteState::Closed), "{slug}");
        assert_eq!(world.event_kinds(slug).await, ["open", "close"], "{slug}: a stop is no crash");
    }
    assert_eq!(pid_files(&world.root), BTreeSet::new(), "no pid file is left");
    let next = Privileged::Direct(Direct::with(&world.root, &world.bin, None, Arc::clone(&world.timer)).unwrap());
    assert_eq!(next.reap().await.unwrap(), Vec::<u32>::new(), "the next start reaps nothing");
}

/// K6: at the start, and after a crash, an org directory goes back to the router's uid (through `Privileged::give`
/// to the in-process helper) before any open of the org.
#[tokio::test]
async fn k6_the_org_directory_goes_back_before_any_open() {
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 1).await;
    for slug in ["a", "b"] {
        let dir = world.root.join("orgs").join(slug);
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    world.requests();
    assert_eq!(world.lifecycle.give_back_all().await.unwrap(), 2);
    // A set: sorted by org.
    let mut gives = org_gives(&world.requests());
    gives.sort_by(|one, other| one.0.cmp(&other.0));
    assert_eq!(gives, [("a".to_string(), Owner::Router), ("b".to_string(), Owner::Router)], "at the start");
    let request = world.get("a").await.unwrap();
    let slot = request.shard().slot.unwrap();
    drop(request);
    assert_eq!(org_gives(&world.requests()), [("a".to_string(), slot.owner())], "then the open");

    let mut events = world.lifecycle.events();
    let first = world.shard(0).await;
    kill(&first).await;
    assert!(released(&mut events, "a").await);
    world.clock.advance(Duration::from_secs(1));
    let request = world.get("a").await.unwrap();
    let next = request.shard().slot.unwrap();
    assert_eq!(
        org_gives(&world.requests()),
        [("a".to_string(), Owner::Router), ("a".to_string(), next.owner())],
        "after the crash the directory goes back before the next open"
    );
}

/// K7: the count of requests and the time of the last request are read under the lock of the state, in the step
/// that begins the close: a request in flight, or a request that came after the sweep read the reports, keeps the
/// org open. The twin: with neither, the org is parked.
#[tokio::test]
async fn k7_a_request_after_the_read_keeps_the_org_open() {
    let world = World::start(Mode::Direct, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    let held = world.get("a").await.unwrap();
    world.clock.advance(minutes(IDLE_MINUTES + 1));
    assert_eq!(world.sweep().await.parked, BTreeSet::new(), "a request in flight keeps the org open");
    drop(held);

    let gate = Arc::new(Semaphore::new(0));
    world.idle.read_gate(Arc::clone(&gate));
    let mut events = world.idle.events();
    let sweep = world.spawn_sweep();
    let read = tokio::time::timeout(HANG_GUARD, events.recv()).await.expect("the sweep read").unwrap();
    assert!(matches!(read, IdleEvent::Read { .. }));
    drop(world.get("a").await.unwrap());
    gate.add_permits(1);
    let swept = tokio::time::timeout(HANG_GUARD, sweep).await.expect("the sweep ended").unwrap();
    assert_eq!(swept.parked, BTreeSet::new(), "a request after the read keeps the org open");
    assert!(world.is_open("a"));

    world.clock.advance(minutes(IDLE_MINUTES + 1));
    let sweep = world.spawn_sweep();
    tokio::time::timeout(HANG_GUARD, events.recv()).await.expect("the sweep read").unwrap();
    gate.add_permits(1);
    let swept = tokio::time::timeout(HANG_GUARD, sweep).await.expect("the sweep ended").unwrap();
    assert_eq!(swept.parked, BTreeSet::from(["a".to_string()]), "the twin: no request, parked");
}

/// K8 (ruling 40): the loss of the root helper. Its child connections end with no `Exited`: the router marks the
/// shard crashed, frees no slot, opens no org (`get` gives `Unavailable`), and connects again after 1 s, then 2 s, on
/// the test clock. After a new helper answers `Hello`, the directories go back, the slot is free, and the next request
/// opens the org. The twin: a crash with `Exited` frees the slot at once.
#[tokio::test]
async fn k8_the_loss_of_the_helper_holds_the_slot_until_a_new_hello() {
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    let _recovery = world.lifecycle.start_recovery().expect("a recovery in Helper mode");
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 1).await;

    // The twin first: a crash with `Exited` frees the slot at once.
    let mut events = world.lifecycle.events();
    drop(world.get("b").await.unwrap());
    let crashed = world.shard(0).await;
    let crashed_slot = crashed.handle.slot.unwrap();
    kill(&crashed).await;
    assert!(released(&mut events, "b").await);
    assert_eq!(world.shards.slot_hold(crashed_slot), None, "a crash with Exited frees the slot");
    world.clock.advance(Duration::from_secs(1));

    drop(world.get("a").await.unwrap());
    let shard = world.shard(1).await;
    let slot = shard.handle.slot.unwrap();
    let mut exits = world.shards.exited();
    // The waits of the recovery, on their own receiver: the first can come before the `Released` of the org.
    let mut waits = world.lifecycle.events();
    world.stop.as_ref().unwrap().send_replace(true);
    // The helper's children die with it (`KillMode=control-group`).
    kill_pid(&shard);
    let exit = tokio::time::timeout(HANG_GUARD, exits.recv()).await.expect("the exit came").unwrap();
    assert!(exit.lost && exit.crashed, "{exit:?}");
    assert!(!released(&mut events, "a").await, "the directory stays with the slot");
    assert_eq!(world.shards.slot_hold(slot), Some((true, 2)), "no slot is freed: the shard and the org directory");
    let wait = life_event(&mut waits, |event| matches!(event, LifeEvent::HelperWait { .. })).await;
    assert_eq!(wait, LifeEvent::HelperWait { delay: Duration::from_secs(1) });
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    world.requests();

    world.clock.advance(Duration::from_secs(1));
    let wait = life_event(&mut waits, |event| matches!(event, LifeEvent::HelperWait { .. })).await;
    assert_eq!(wait, LifeEvent::HelperWait { delay: Duration::from_secs(2) }, "no helper answers: the wait doubles");
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    assert_eq!(world.shards.slot_hold(slot), Some((true, 2)));

    let (task, requests) = start_helper(&world.root, &world.bin, &world.timer, None).await;
    world.helpers.push(task);
    world.requests = Some(requests);
    world.clock.advance(Duration::from_secs(2));
    life_event(&mut waits, |event| *event == LifeEvent::Recovered).await;
    let recovered = world.requests();
    assert_eq!(names(&recovered).first(), Some(&"hello"), "{:?}", names(&recovered));
    assert_eq!(org_gives(&recovered), [("a".to_string(), Owner::Router)], "the directory goes back after the Hello");
    assert!(!names(&recovered).contains(&"spawn"), "no open before the directories went back");
    assert_eq!(world.shards.slot_hold(slot), None, "the slot is free");

    let request = world.get("a").await.unwrap();
    let next = request.shard().slot.unwrap();
    let opened = world.requests();
    assert!(names(&opened).contains(&"spawn"));
    assert_eq!(org_gives(&opened), [("a".to_string(), next.owner())]);
}

/// K8 (the open seam): no open of an org starts while the helper is lost. The twin: with the helper, the open starts.
#[tokio::test]
async fn k8_no_open_starts_while_the_helper_is_lost() {
    let world = World::start(Mode::Helper, "cap = 3\n").await;
    let _recovery = world.lifecycle.start_recovery().expect("a recovery in Helper mode");
    world.ready("a", "shared", 1).await;
    // An org that no shard held: its directory is not pending, so only the loss stops its open.
    world.ready("b", "shared", 1).await;
    let mut events = world.lifecycle.events();
    drop(world.get("a").await.unwrap());
    let started = life_event(&mut events, |event| matches!(event, LifeEvent::OpenStarts { .. })).await;
    assert_eq!(started, LifeEvent::OpenStarts { slug: "a".to_string() }, "the twin: with the helper, the open starts");
    let shard = world.shard(0).await;
    world.stop.as_ref().unwrap().send_replace(true);
    kill_pid(&shard);
    assert!(!released(&mut events, "a").await);
    assert_eq!(world.get("a").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    assert_eq!(world.get("b").await.unwrap_err(), GetError::Unavailable { retry_after: RETRY_AFTER });
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        seen.push(event);
    }
    assert!(!seen.iter().any(|event| matches!(event, LifeEvent::OpenStarts { .. })), "no open starts: {seen:?}");
}
