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
    admin::AdminHooks as _,
    builds::{Builds, build_stamp},
    child::{KILL_AFTER, RunEvent},
    front::{Drained, Front},
    helper::{self, GiveFault, HelperConfig, checks::HelloFields, wire::Request},
    hostnames::HostTable,
    idle::{Idle, IdleEvent},
    lifecycle::{GetError, LifeEvent, Lifecycle, OrgRequest, RETRY_AFTER, RouteState},
    mail::MailFront,
    mail_domains::DomainTable,
    org_files::OrgFiles,
    place::Placement,
    privileged::{Direct, Expect, HelperClient, Privileged, sha256_file},
    root::Root,
    serve,
    settings::{PrivMode, RouterSettings},
    store::{NewOrg, OrgStatus, Store},
    supervise::{STOP_GRACE, ShardHandle, Shards},
    test_support::FakeShard,
    tls::RouterTls,
    uids::{GiveTarget, Owner},
};
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use tokio::sync::{Semaphore, broadcast, mpsc, watch};

use crate::{
    common::{fake_bin, private_dir},
    tls::{Files, LEAF_KEY_PEM, NOW_MS, good_chain},
};
use ferrobase_tls::acme_http::Roots;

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
    /// The hold of the gives of the first helper (a test seam of a stuck helper).
    give_hold: Option<watch::Sender<bool>>,
    privileged: Arc<Privileged>,
    /// The fault of one give of the first helper, which a test arms (`Helper` mode).
    fault: GiveFault,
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

/// Starts an in-process helper of `root` with a recorder, the stop `stop` and the give hold `hold`; ends when it
/// serves.
async fn start_helper(
    root: &Path,
    bin: &Path,
    timer: &Arc<dyn Timer>,
    stop: Option<watch::Receiver<bool>>,
    hold: Option<watch::Receiver<bool>>,
) -> (tokio::task::JoinHandle<Result<(), helper::HelperError>>, mpsc::UnboundedReceiver<Request>) {
    start_helper_with(root, bin, timer, stop, hold, GiveFault::default()).await
}

/// [`start_helper`] with the fault `fault` of one give, which the test arms.
async fn start_helper_with(
    root: &Path,
    bin: &Path,
    timer: &Arc<dyn Timer>,
    stop: Option<watch::Receiver<bool>>,
    hold: Option<watch::Receiver<bool>>,
    fault: GiveFault,
) -> (tokio::task::JoinHandle<Result<(), helper::HelperError>>, mpsc::UnboundedReceiver<Request>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let mut config = HelperConfig::for_test(root, bin).with_requests(sender).with_give_fault(fault);
    if let Some(stop) = stop {
        config = config.with_stop(stop);
    }
    if let Some(hold) = hold {
        config = config.with_give_hold(hold);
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
        World::start_with(mode, shards, "").await
    }

    /// [`World::start`] with the more tables `tables` after `[router]` (for example `[router.tls]` and `[router.mail]`).
    async fn start_with(mode: Mode, shards: &str, tables: &str) -> World {
        let parent = private_dir();
        let fault = GiveFault::default();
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
            "[router]\nbaseDomain = \"example.test\"\npublicScheme = \"http\"\npublicPort = 8080\nferrobaseBin = \"{}\"\n{tables}\n\
             [router.http]\nbind = \"127.0.0.1:0\"\n\n[apps]\none = \"{}\"\n\n\
             [plans.shared]\nshared = true\nidleMinutes = {IDLE_MINUTES}\n\n\
             [plans.never]\nshared = true\nidleMinutes = 0\n\n[shards]\n{shards_toml}\n",
            bin.display(),
            app.display(),
        );
        let settings = Arc::new(RouterSettings::parse(root.clone(), &text).unwrap());
        let (privileged, helpers, requests, stop, give_hold) = match mode {
            Mode::Direct => {
                std::fs::create_dir(&root).unwrap();
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
                private_file(&root.join("router.toml"), &text);
                Root::check(&root, PrivMode::Direct).unwrap();
                (Privileged::Direct(Direct::with(&root, &bin, None, Arc::clone(&timer)).unwrap()), Vec::new(), None, None, None)
            }
            Mode::Helper => {
                let (stop, stopped) = watch::channel(false);
                let (give_hold, held) = watch::channel(false);
                let (task, requests) = start_helper_with(&root, &bin, &timer, Some(stopped), Some(held), fault.clone()).await;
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
                (Privileged::Helper(client), vec![task], Some(requests), Some(stop), Some(give_hold))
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
            give_hold,
            privileged,
            fault,
        }
    }

    /// The client of the helper (`Helper` mode).
    fn client(&self) -> &HelperClient {
        match &*self.privileged {
            Privileged::Helper(client) => client,
            Privileged::Direct(_) => panic!("the world runs in Direct mode"),
        }
    }

    /// Waits for the next request of the helper that `pick` takes; the requests before it are gone.
    async fn request_where(&mut self, pick: impl Fn(&Request) -> bool) -> Request {
        let receiver = self.requests.as_mut().unwrap();
        tokio::time::timeout(HANG_GUARD, async {
            loop {
                let request = receiver.recv().await.unwrap();
                if pick(&request) {
                    return request;
                }
            }
        })
        .await
        .expect("the request came")
    }

    /// Makes the org `slug` of `plan`, `active`, with a valid build: the key `key_for(n)` and the hash of its org files.
    async fn ready(&self, slug: &str, plan: &str, n: u8) {
        let new = NewOrg { slug: slug.into(), plan: plan.into(), app: "one".into(), hidden: false };
        self.store.create_org(new, self.timer.now_ms()).await.unwrap();
        self.store.set_status(slug, OrgStatus::Active).await.unwrap();
        let row = self.store.org_by_slug(slug).await.unwrap().unwrap();
        let hash = OrgFiles::hash(&row, &self.settings.plans[plan], &self.settings).unwrap();
        let stamp = build_stamp(&hash, &sha256_file(&self.settings.ferrobase_bin).unwrap());
        self.store.set_build(slug, &key_for(n), &stamp).await.unwrap();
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
    // The end hooks of the two orgs run in either order: a set.
    let mut given = BTreeSet::new();
    for _ in 0..2 {
        if let LifeEvent::Released { slug, given_back } = life_event(&mut events, |event| matches!(event, LifeEvent::Released { .. })).await
        {
            assert!(given_back, "{slug}");
            given.insert(slug);
        }
    }
    assert_eq!(given, BTreeSet::from(["a".to_string(), "b".to_string()]));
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

/// K5b (9-3 Task 7, checklist 30): the stop drains the mail front with the web front, and the shards stop only after
/// the mail drain: a mail connection that stays open keeps the shards up for `MAIL_DRAIN` on the clock, then the drain
/// cuts it. The stop gives the counts of the mail drain and names them in its `info` line.
#[tokio::test]
async fn k5b_the_stop_drains_the_mail_front_before_the_shards_stop() {
    use tokio::io::AsyncReadExt as _;
    let capture = ferrobase_testlog::Capturing::start();
    let files = Files::new();
    files.write(&good_chain(1), LEAF_KEY_PEM);
    let mail_table = "[router.mail]\nmxHostname = \"mx.example.test\"\n[[router.mail.ports]]\nbind = \"127.0.0.1:0\"\n\
                      kind = \"submission\"\nlistener = \"mail.submission\"\n";
    let world = World::start_with(Mode::Direct, "cap = 1\n", &format!("{}{mail_table}", files.lines())).await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    let tls = RouterTls::start(&world.settings, &world.store, Arc::new(TestClock::at(NOW_MS)), &Roots::System).await.unwrap();
    let tls = tls.expect("TLS is on");
    let lifecycle = world.lifecycle.clone();
    let mail = MailFront::new(
        Arc::clone(&world.settings),
        lifecycle,
        Arc::clone(&world.timer),
        &tls,
        HostTable::default(),
        DomainTable::default(),
        None,
    )
    .unwrap();
    let port = world.settings.mail.ports[0].clone();
    let (mut client, server) = tokio::io::duplex(4096);
    let connection = mail.admit(server, "127.0.0.1:1".parse().unwrap(), &port).expect("a place");
    let _task = ferrobase_spawn::spawn(connection);
    let mut greeting = [0_u8; 27];
    tokio::time::timeout(HANG_GUARD, client.read_exact(&mut greeting)).await.expect("the greeting came").unwrap();
    assert_eq!(&greeting, b"220 mx.example.test ESMTP\r\n", "the mail connection is open");
    let front = Front::new(world.lifecycle.clone(), Arc::clone(&world.settings), Arc::clone(&world.timer));
    let start_ms = world.timer.now_ms();
    let stop = {
        let (shards, placement, timer, mail) = (world.shards.clone(), world.placement.clone(), Arc::clone(&world.timer), mail.clone());
        ferrobase_spawn::spawn(async move { serve::stop(&front, Some(&mail), &shards, &placement, &*timer).await })
    };
    let drain_end = start_ms + 30_000;
    tokio::time::timeout(HANG_GUARD, world.clock.sleeping_until(drain_end)).await.expect("the mail drain waits");
    assert_eq!(world.shards.live(), 1, "the shards wait for the mail drain");
    world.clock.advance(Duration::from_millis(29_999));
    assert_eq!(world.shards.live(), 1, "not before 30 s");
    world.clock.advance(Duration::from_millis(1));
    let stopped = tokio::time::timeout(HANG_GUARD, stop).await.expect("the stop ended").unwrap();
    assert_eq!(stopped.mail_drained, Some(Drained { waited: 1, cut: 1 }), "the open mail connection was cut");
    assert_eq!((stopped.shards_left, stopped.orgs_left), (BTreeSet::new(), BTreeSet::new()), "nothing is left");
    assert!(shard.handle.has_ended());
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(HANG_GUARD, client.read_to_end(&mut rest)).await.expect("the cut closed the connection");
    let lines: Vec<(Option<String>, Option<String>)> = capture
        .named("the requests in flight ended; the shards stop")
        .iter()
        .map(|event| (event.field("mail_waited").map(str::to_owned), event.field("mail_cut").map(str::to_owned)))
        .collect();
    assert_eq!(lines, [(Some("1".to_owned()), Some("1".to_owned()))], "the info line of the stop names the mail counts");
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
    let stopped = tokio::time::timeout(HANG_GUARD, serve::stop(&front, None, &world.shards, &world.placement, &*world.timer))
        .await
        .expect("the stop ended");
    assert_eq!((stopped.shards_left, stopped.orgs_left), (BTreeSet::new(), BTreeSet::new()), "nothing is left");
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
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed), "the route of a is closed");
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

    let (task, requests) = start_helper(&world.root, &world.bin, &world.timer, None, None).await;
    world.helpers.push(task);
    world.requests = Some(requests);
    world.clock.advance(Duration::from_secs(2));
    life_event(&mut waits, |event| *event == LifeEvent::Recovered).await;
    // The recovery took the org lock of a after the end hook of the shard: its event is recorded.
    assert_eq!(world.event_kinds("a").await, ["open", "crash"]);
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

/// K3 (the twin of 0): `shards.idleStopMinutes = 0` never stops an empty shard.
#[tokio::test]
async fn k3_an_idle_stop_time_of_0_never_stops_a_shard() {
    let world = World::start(Mode::Direct, "cap = 3\nidleStopMinutes = 0\n").await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    assert!(world.lifecycle.close("a").await.unwrap());
    assert_eq!(world.sweep().await.stopped, BTreeSet::new());
    world.clock.advance(minutes(600));
    assert_eq!(world.sweep().await.stopped, BTreeSet::new(), "idleStopMinutes = 0 never stops a shard");
    assert!(!shard.handle.has_ended());
}

/// I1: the stop of the router has a bound. With a helper that answers no give, it ends after
/// `STOP_GRACE + KILL_AFTER` for the shards and `STOP_GRACE` for the orgs on the test clock, and names the shard and
/// the org that are left.
#[tokio::test]
async fn i1_the_stop_ends_when_the_helper_answers_no_give() {
    let capture = ferrobase_testlog::Capturing::start();
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    world.give_hold.as_ref().unwrap().send_replace(true);
    world.requests();
    let front = Front::new(world.lifecycle.clone(), Arc::clone(&world.settings), Arc::clone(&world.timer));
    let stop = {
        let (shards, placement, timer) = (world.shards.clone(), world.placement.clone(), Arc::clone(&world.timer));
        ferrobase_spawn::spawn(async move { serve::stop(&front, None, &shards, &placement, &*timer).await })
    };
    // The SIGTERM ended the shard; the give back of its socket directory waits in the helper.
    world.request_where(|request| matches!(request, Request::Give { target: GiveTarget::RunDir(..), .. })).await;
    world.clock.advance(STOP_GRACE + KILL_AFTER + STOP_GRACE);
    let stopped = tokio::time::timeout(HANG_GUARD, stop).await.expect("the stop ended").unwrap();
    assert_eq!(stopped.shards_left, BTreeSet::from([shard.handle.name.clone()]));
    assert_eq!(stopped.orgs_left, BTreeSet::from(["a".to_string()]));
    // K4: the stop that did not end in its time has its one `error` line.
    let late: Vec<String> = capture
        .all()
        .into_iter()
        .filter(|event| event.level == tracing::Level::ERROR && event.message.contains("the stop did not end in its time"))
        .map(|event| event.message)
        .collect();
    assert_eq!(late.len(), 1, "{late:?}");
    world.give_hold.as_ref().unwrap().send_replace(false);
}

/// I2 (a): the end of a shard that the loss of the helper cut comes after the recovery: its directories and the
/// directory of its org go back at once, and the slot is free. (K8 is the twin: an end before the recovery waits for
/// it.)
#[tokio::test]
async fn i2_a_lost_end_after_the_recovery_frees_the_slot() {
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    let _recovery = world.lifecycle.start_recovery().expect("a recovery in Helper mode");
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    let slot = shard.handle.slot.unwrap();
    let gate = Arc::new(Semaphore::new(0));
    world.shards.hold_lost_finish(Arc::clone(&gate));
    let mut events = world.lifecycle.events();
    let mut waits = world.lifecycle.events();
    world.stop.as_ref().unwrap().send_replace(true);
    kill_pid(&shard);
    life_event(&mut waits, |event| matches!(event, LifeEvent::HelperWait { .. })).await;
    let (task, requests) = start_helper(&world.root, &world.bin, &world.timer, None, None).await;
    world.helpers.push(task);
    world.requests = Some(requests);
    world.clock.advance(Duration::from_secs(1));
    life_event(&mut waits, |event| *event == LifeEvent::Recovered).await;
    assert_eq!(world.shards.slot_hold(slot), Some((true, 2)), "the end of the shard waits at the gate");
    gate.add_permits(1);
    assert!(released(&mut events, "a").await, "after the recovery the directory of the org goes back at once");
    tokio::time::timeout(HANG_GUARD, shard.handle.ended()).await.expect("the shard ended");
    assert_eq!(world.shards.slot_hold(slot), None, "the slot is free");
}

/// I2 (b): the shard ended with its exit, and the helper went away while the directories of the shard went back. The
/// slot is free after the recovery.
#[tokio::test]
async fn i2_a_give_that_the_loss_cut_frees_the_slot_after_the_recovery() {
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    let _recovery = world.lifecycle.start_recovery().expect("a recovery in Helper mode");
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    let slot = shard.handle.slot.unwrap();
    let mut events = world.lifecycle.events();
    let mut waits = world.lifecycle.events();
    let mut exits = world.shards.exited();
    world.give_hold.as_ref().unwrap().send_replace(true);
    world.requests();
    kill_pid(&shard);
    world.request_where(|request| matches!(request, Request::Give { target: GiveTarget::RunDir(..), .. })).await;
    world.stop.as_ref().unwrap().send_replace(true);
    let exit = tokio::time::timeout(HANG_GUARD, exits.recv()).await.expect("the exit came").unwrap();
    assert!(!exit.lost, "the shard ended with its exit: {exit:?}");
    assert!(!released(&mut events, "a").await, "the helper is lost: the directory of the org stays");
    life_event(&mut waits, |event| matches!(event, LifeEvent::HelperWait { .. })).await;
    let (task, requests) = start_helper(&world.root, &world.bin, &world.timer, None, None).await;
    world.helpers.push(task);
    world.requests = Some(requests);
    world.clock.advance(Duration::from_secs(1));
    life_event(&mut waits, |event| *event == LifeEvent::Recovered).await;
    assert_eq!(world.shards.slot_hold(slot), None, "the slot is free");
    // K5: the directory of the org went back in the recovery.
    assert!(org_gives(&world.requests()).contains(&("a".to_string(), Owner::Router)), "the directory of a went back");
}

/// I2 (c): a give back of an org directory that failed at a close keeps the org pending: its next open gives the
/// directory back first, and the slot does not keep the lend of the failed give.
#[tokio::test]
async fn i2_a_failed_give_back_at_a_close_is_given_again_before_the_next_open() {
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let slot = world.shard(0).await.handle.slot.unwrap();
    let dir = world.root.join("orgs").join("a");
    let away = world.root.join("orgs").join("a.away");
    std::fs::rename(&dir, &away).unwrap();
    let mut events = world.lifecycle.events();
    assert!(world.lifecycle.close("a").await.is_err(), "the give back failed");
    assert!(!released(&mut events, "a").await, "the give back failed");
    std::fs::rename(&away, &dir).unwrap();
    world.requests();
    drop(world.get("a").await.unwrap());
    assert_eq!(
        org_gives(&world.requests()),
        [("a".to_string(), Owner::Router), ("a".to_string(), slot.owner())],
        "the directory goes back before the open"
    );
    assert_eq!(world.shards.slot_hold(slot), Some((true, 2)), "the shard and the org directory, once");
}

/// K3: a give back that failed at a close (the helper answered) goes back at the next idle sweep, also when the org
/// never opens again; the slot drops the lend of the org. The twin: while the router is halted the sweep gives nothing.
#[tokio::test]
async fn k3_the_sweep_gives_a_pending_directory_back() {
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let slot = world.shard(0).await.handle.slot.unwrap();
    let dir = world.root.join("orgs").join("a");
    let away = world.root.join("orgs").join("a.away");
    std::fs::rename(&dir, &away).unwrap();
    assert!(world.lifecycle.close("a").await.is_err(), "the give back failed");
    std::fs::rename(&away, &dir).unwrap();
    assert_eq!(world.shards.slot_hold(slot), Some((true, 2)), "the failed give back keeps the lend");

    world.requests();
    world.lifecycle.set_halted(true);
    world.sweep().await;
    assert_eq!(org_gives(&world.requests()), [], "the twin: no give while halted");
    world.lifecycle.set_halted(false);
    world.sweep().await;
    assert_eq!(org_gives(&world.requests()), [("a".to_string(), Owner::Router)], "the sweep gives the directory back");
    assert_eq!(world.shards.slot_hold(slot), Some((true, 1)), "the shard only");
    world.sweep().await;
    assert_eq!(org_gives(&world.requests()), [], "once: the org is no longer pending");
}

/// K6: a halt that comes during the give of the directory to the slot stops the open after the give (the second
/// check of the halt): no open request, and the slot keeps the lend until the recovery. The twin: with no halt the
/// directory goes back from the failed close and then to the slot, and the org opens.
#[tokio::test]
async fn k6_a_halt_during_the_give_to_the_slot_stops_the_open() {
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    // The shard starts first: the hold below holds each give, those of a shard start too.
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    let slot = shard.handle.slot.unwrap();
    assert!(world.lifecycle.close("a").await.unwrap());
    let opens = shard.fake.state().opens.len();
    world.requests();

    world.give_hold.as_ref().unwrap().send_replace(true);
    let get = {
        let lifecycle = world.lifecycle.clone();
        ferrobase_spawn::spawn(async move { lifecycle.get("a").await.map(drop) })
    };
    world
        .request_where(|request| matches!(request, Request::Give { target: GiveTarget::Org(org), to } if org == "a" && *to == slot.owner()))
        .await;
    world.lifecycle.set_halted(true);
    world.give_hold.as_ref().unwrap().send_replace(false);
    let answer = tokio::time::timeout(HANG_GUARD, get).await.expect("the get ended").unwrap();
    assert_eq!(answer, Err(GetError::Unavailable { retry_after: RETRY_AFTER }));
    assert_eq!(shard.fake.state().opens.len(), opens, "no open request");
    assert_eq!(world.shards.slot_hold(slot), Some((true, 2)), "the directory stays with the slot until the recovery");

    // The twin.
    world.lifecycle.set_halted(false);
    world.requests();
    drop(world.get("a").await.unwrap());
    assert_eq!(
        org_gives(&world.requests()),
        [("a".to_string(), Owner::Router), ("a".to_string(), slot.owner())],
        "the pending directory goes back first, then to the slot"
    );
    assert_eq!(shard.fake.state().opens.len(), opens + 1, "the twin opens");
}

/// K7: the give back of a full shard fails once, and the next try of the open (another shard) gives the pending
/// directory back first. The gives come in order, and the first slot holds only its own directories after it.
#[tokio::test]
async fn k7_a_pending_give_runs_inside_the_next_try_of_the_open() {
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 1).await;
    // Shard 0 starts with b, and b closes: an empty shard 0 that answers shard_full for a.
    drop(world.get("b").await.unwrap());
    let first = world.shard(0).await;
    let slot0 = first.handle.slot.unwrap();
    assert!(world.lifecycle.close("b").await.unwrap());
    first.fake.state().refuse_open.insert("a".into(), (503, "shard_full".into()));
    world.fault.arm(GiveTarget::Org("a".into()), Some(Owner::Router));
    world.requests();

    let request = world.get("a").await.unwrap();
    let slot1 = request.shard().slot.unwrap();
    assert_ne!(slot1, slot0);
    assert_eq!(
        org_gives(&world.requests()),
        [
            ("a".to_string(), slot0.owner()),
            ("a".to_string(), Owner::Router),
            ("a".to_string(), Owner::Router),
            ("a".to_string(), slot1.owner()),
        ],
        "to shard 0; back (fails); back again (the pending give); to shard 1"
    );
    assert_eq!(world.shards.slot_hold(slot0), Some((true, 1)), "shard 0 holds only its own directories");
}

/// The idle sweep parks no org while the helper is lost or its recovery runs (ruling 40). The twin: after it, the idle
/// org is parked.
#[tokio::test]
async fn the_sweep_parks_no_org_while_the_router_is_halted() {
    let world = World::start(Mode::Direct, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    world.clock.advance(minutes(IDLE_MINUTES + 1));
    world.lifecycle.set_halted(true);
    assert_eq!(world.sweep().await.parked, BTreeSet::new(), "no park while halted");
    assert!(world.is_open("a"));
    world.lifecycle.set_halted(false);
    assert_eq!(world.sweep().await.parked, BTreeSet::from(["a".to_string()]), "the twin: parked");
}

/// I3: a request that took the control connection of the old session fails after the reconnect. The helper is not
/// marked lost, and the next open of an org starts its shard. (K8 is the twin: a failure of the current session marks
/// the helper lost.)
#[tokio::test]
async fn i3_a_late_failure_of_the_old_session_marks_nothing() {
    let world = World::start(Mode::Helper, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    let (reached, mut reach) = mpsc::unbounded_channel();
    let gate = Arc::new(Semaphore::new(0));
    world.client().hold_next_request(reached, Arc::clone(&gate));
    let old = {
        let privileged = Arc::clone(&world.privileged);
        ferrobase_spawn::spawn(async move { privileged.list_builds().await.map(drop) })
    };
    tokio::time::timeout(HANG_GUARD, reach.recv()).await.expect("the request took the old stream").unwrap();
    tokio::time::timeout(HANG_GUARD, world.privileged.reconnect()).await.expect("the reconnect ended").unwrap();
    gate.add_permits(1);
    let failed = tokio::time::timeout(HANG_GUARD, old).await.expect("the old request ended").unwrap();
    assert!(failed.is_err(), "the old session is closed");
    assert!(!world.privileged.is_lost(), "a failure of the old session does not mark the new session lost");
    drop(world.get("a").await.unwrap());
    assert!(!world.shard(0).await.handle.has_ended(), "the shard of the open lives");
}

/// M2: a halt that comes after the open began stops it before the give of the directory to the slot. The twin: with
/// no halt the open gives the directory and opens.
#[tokio::test]
async fn m2_a_halt_during_the_open_stops_it_before_the_give() {
    let mut world = World::start(Mode::Helper, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    let gate = Arc::new(Semaphore::new(0));
    world.lifecycle.give_gate(Arc::clone(&gate));
    let mut events = world.lifecycle.events();
    world.requests();
    let get = {
        let lifecycle = world.lifecycle.clone();
        ferrobase_spawn::spawn(async move { lifecycle.get("a").await.map(drop) })
    };
    life_event(&mut events, |event| matches!(event, LifeEvent::BeforeGive { .. })).await;
    world.lifecycle.set_halted(true);
    gate.add_permits(1);
    let answer = tokio::time::timeout(HANG_GUARD, get).await.expect("the get ended").unwrap();
    assert_eq!(answer, Err(GetError::Unavailable { retry_after: RETRY_AFTER }));
    assert_eq!(org_gives(&world.requests()), [], "no give to the slot");
    assert!(world.shard(0).await.fake.state().opens.is_empty(), "no open request");

    world.lifecycle.set_halted(false);
    gate.add_permits(1);
    let request = world.get("a").await.unwrap();
    let slot = request.shard().slot.unwrap();
    assert_eq!(org_gives(&world.requests()), [("a".to_string(), slot.owner())], "the twin: the give and the open");
    assert_eq!(world.shard(0).await.fake.state().opens.len(), 1);
}

/// M3: a plan change does not run while the router is halted: the org stays open. The twin: with no halt the plan
/// change closes the org.
#[tokio::test]
async fn m3_no_plan_change_while_the_router_is_halted() {
    let world = World::start(Mode::Direct, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let row = world.store.org_by_slug("a").await.unwrap().unwrap();
    world.lifecycle.set_halted(true);
    let refused = tokio::time::timeout(HANG_GUARD, world.lifecycle.on_plan_now(&row)).await.expect("the hook ended");
    assert!(refused.is_err());
    assert!(world.is_open("a"), "the org stays open");
    assert_eq!(world.shard(0).await.fake.state().closes.len(), 0, "no close while the router is halted");
    world.lifecycle.set_halted(false);
    // The plan change of an open org is a move (plan 9-3, ruling 26): it closes the org in its shard and opens it again.
    let _ = tokio::time::timeout(HANG_GUARD, world.lifecycle.on_plan_now(&row)).await.expect("the hook ended");
    assert_eq!(world.shard(0).await.fake.state().closes.len(), 1, "the twin: the plan change ran");
}

/// B5: a close that the shard refused leaves the org closed in the router but held by the shard. The idle sweep closes
/// it in that shard (the holder), so the shard does not keep its place. The twin: while the shard still refuses the
/// close, the org stays held.
#[tokio::test]
async fn k1_the_sweep_closes_an_org_that_a_shard_held_after_a_refused_close() {
    let world = World::start(Mode::Direct, "cap = 3\n").await;
    world.ready("a", "shared", 1).await;
    drop(world.get("a").await.unwrap());
    let shard = world.shard(0).await;
    let close_path = ferrobase_shard_protocol::CLOSE_PATH.to_string();
    shard.fake.state().refuse.insert(close_path.clone(), (500, "stop_failed".to_string()));
    assert!(world.lifecycle.close("a").await.is_err(), "the refused close is an error");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
    world.clock.advance(minutes(IDLE_MINUTES));
    assert_eq!(world.sweep().await.parked, BTreeSet::new(), "the shard still refuses the close");
    assert!(world.placement.holder("a").is_some(), "the twin: the shard holds the org");
    shard.fake.state().refuse.remove(&close_path);
    assert_eq!(world.sweep().await.parked, BTreeSet::from(["a".to_string()]));
    assert!(world.placement.holder("a").is_none(), "the shard does not hold the org");
    assert_eq!(shard.fake.state().closes.len(), 1, "the sweep closed the org in its shard");
}
