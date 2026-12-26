//! The shard processes on the router's side (plan 9-2, Task 4: U1-U14).
//!
//! The tests run `Shards` in the test's process over `Privileged::Direct` or over the in-process helper of ruling 41
//! (`HelperConfig::for_test`), on a `TestClock`. A shard is a fake `ferrobase` (a shell script that writes the ready line
//! from its arguments) where the test needs one that ignores SIGTERM or writes given lines, else the real `ferrobase`.
//! The router's start (the lock, the reap, the ready line) runs as a child process (`ferrobase-router serve`). The
//! client tests use `FakeShard`. The steps that need root are in `tests/root_uid.rs` (RU1).
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes.
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ferrobase_router::{
    child::Sig,
    forms::{ChildSpec, Layout, SpawnForm, child_spec},
    helper::{self, HelperConfig, checks::HelloFields},
    lines::MAX_LINE,
    lock::RootLock,
    privileged::{Code, Direct, Expect, HelperClient, PrivError, Privileged, sha256_file},
    root::Root,
    settings::{PrivMode, RouterSettings},
    supervise::{
        BACK_OFF_FIRST, BACK_OFF_MOST, BUSY_REST, CRASH_WINDOW, MAX_SOCKET_PATH, STOP_GRACE, ShardExit, ShardHandle, ShardKey, Shards,
        SuperviseError, check_nofile, check_socket_paths,
        client::{MAX_ANSWER, ShardClient, ShardRefusal, keep_known},
        logs::{EXIT_START_FAILED, EXIT_STOP_FAILED},
        longest_socket_path,
    },
    test_support::FakeShard,
    uids::{GiveTarget, Owner, Slot, Slots, UidMap, UidRange, give},
};
use ferrobase_shard_protocol::{OpenBody, OrgReport, OrgState};
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use serde_json::{Value, json};
use tokio::{io::AsyncBufReadExt as _, sync::broadcast};

use crate::common::{fake_bin, fd_child_runtime, ferrobase_bin, minimal_to_serve, private_dir, real_shard, run_fd_child, wait_child_gone};

// ---------------------------------------------------------------------------------------------------------------------
// The harness.

/// The first uid of the range of the in-process helper (`HelperConfig::for_test`).
const UID_BASE: u32 = 3_999_100;

/// The count of uids of the range of the in-process helper.
const UID_RANGE: u32 = 8;

/// The start of a fake `ferrobase`: for `shard`, the ready line that names the three socket paths of its arguments.
const READY: &str = r#"if [ "$1" = shard ]; then printf '{"event":"ready","configSocket":"%s","httpSocket":"%s","listenSocket":"%s"}\n' "$3" "$5" "$7"; fi"#;

/// A fake shard that writes its ready line and lives.
fn living() -> String {
    format!("{READY}\nexec sleep 300")
}

/// The mode of the privileged steps of a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Direct,
    Helper,
}

/// The test's own uid and gid.
fn own_ids() -> (u32, u32) {
    (nix::unistd::geteuid().as_raw(), nix::unistd::getegid().as_raw())
}

/// A shard key of the tests.
fn key(app: &str) -> ShardKey {
    ShardKey { app: PathBuf::from(app), binary: [7; 32] }
}

/// The `router.toml` of a test: the binary `bin`, then `router_extra` in `[router]`, then `[shards]` with `shards`.
fn settings_text(bin: &Path, router_extra: &str, shards: &str) -> String {
    format!(
        "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"{}\"\n{router_extra}\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n[shards]\ncap = 3\n{shards}\n",
        bin.display()
    )
}

/// The `Shards` of a test, with its root, its clock and its privileged steps.
struct World {
    _parent: tempfile::TempDir,
    root: PathBuf,
    bin: PathBuf,
    clock: TestClock,
    timer: Arc<dyn Timer>,
    privileged: Arc<Privileged>,
    shards: Shards,
    exits: broadcast::Receiver<ShardExit>,
    helper: Option<tokio::task::JoinHandle<Result<(), helper::HelperError>>>,
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(task) = &self.helper {
            task.abort();
        }
    }
}

/// What a [`World`] takes: the mode, the fake script (or the real `ferrobase`), and the settings.
struct Setup<'a> {
    mode: Mode,
    body: Option<&'a str>,
    router_extra: &'a str,
    shards: &'a str,
    cgroup_root: Option<&'a Path>,
}

impl<'a> Setup<'a> {
    fn new(mode: Mode, body: Option<&'a str>) -> Setup<'a> {
        Setup { mode, body, router_extra: "", shards: "", cgroup_root: None }
    }
}

impl World {
    async fn start(setup: Setup<'_>) -> World {
        let parent = private_dir();
        let root = parent.path().join("root");
        let bin = match setup.body {
            Some(body) => fake_bin(parent.path(), "ferrobase", body),
            None => ferrobase_bin(),
        };
        let clock = TestClock::at(1_000_000);
        let timer: Arc<dyn Timer> = Arc::new(clock.clone());
        let mut shards_toml = setup.shards.to_string();
        if setup.mode == Mode::Helper {
            shards_toml.push_str(&format!("\nuidBase = {UID_BASE}\n"));
            if !setup.shards.contains("uidRange") {
                shards_toml.push_str(&format!("uidRange = {UID_RANGE}\n"));
            }
        }
        if let Some(cgroup) = setup.cgroup_root {
            // 90% of 1500 MiB is 1350 MiB: 3 orgs of 440 MiB, the `cap = 3` of `settings_text`.
            shards_toml.push_str(&format!("\ncgroupRoot = \"{}\"\nmemoryMb = 1500\npids = 256\ncpu = 50\n", cgroup.display()));
        }
        let text = settings_text(&bin, setup.router_extra, &shards_toml);
        let settings = RouterSettings::parse(root.clone(), &text).unwrap();
        let (privileged, helper) = match setup.mode {
            Mode::Direct => {
                std::fs::create_dir(&root).unwrap();
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
                std::fs::write(root.join("router.toml"), &text).unwrap();
                std::fs::set_permissions(root.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
                Root::check(&root, PrivMode::Direct).unwrap();
                (Privileged::Direct(Direct::with(&root, &bin, setup.cgroup_root, Arc::clone(&timer)).unwrap()), None)
            }
            Mode::Helper => {
                let config = HelperConfig::for_test(&root, &bin);
                let mut events = config.events();
                let task = ferrobase_spawn::spawn(helper::serve(config, Arc::clone(&timer)));
                tokio::time::timeout(HANG_GUARD, async {
                    while events.recv().await.unwrap() != ferrobase_router::child::RunEvent::Serving {}
                })
                .await
                .expect("the helper serves");
                let (uid, gid) = own_ids();
                let fields = HelloFields {
                    uid_base: UID_BASE,
                    uid_range: UID_RANGE,
                    router_uid: uid,
                    router_gid: gid,
                    binary_sha256: sha256_file(&bin).unwrap(),
                    cgroup_root: None,
                };
                let client = HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
                (Privileged::Helper(client), Some(task))
            }
        };
        let privileged = Arc::new(privileged);
        let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer)).unwrap();
        let exits = shards.exited();
        World { _parent: parent, root, bin, clock, timer, privileged, shards, exits, helper }
    }

    /// The next exit of a shard.
    async fn exit(&mut self) -> ShardExit {
        tokio::time::timeout(HANG_GUARD, self.exits.recv()).await.expect("an exit came").unwrap()
    }

    /// The path below the root.
    fn path(&self, below: &str) -> PathBuf {
        self.root.join(below)
    }

    /// The paths of the shard `handle` below the root: its generation directory, its pid file and `shards/<name>/`.
    fn shard_paths(&self, handle: &ShardHandle) -> (PathBuf, PathBuf, PathBuf) {
        let run = self.root.join("run").join(&handle.name);
        (
            run.join(handle.generation.to_string()),
            run.join(format!("{}.pid", handle.generation)),
            self.root.join("shards").join(&handle.name),
        )
    }
}

/// Sends SIGKILL to the process `pid` from the test, as a crash.
fn kill(pid: u32) {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()), nix::sys::signal::Signal::SIGKILL).unwrap();
}

/// The uids of the in-process helper's range with no own ids: the uids that the real helper sets.
fn helper_ids() -> UidMap {
    let (uid, gid) = own_ids();
    UidMap { root_uid: 0, router_uid: uid, router_gid: gid, range: Some(UidRange { base: UID_BASE, count: UID_RANGE }), own: None }
}

/// The uids of `Direct` mode.
fn direct_ids() -> UidMap {
    let (uid, gid) = own_ids();
    UidMap { root_uid: uid, router_uid: uid, router_gid: gid, range: None, own: Some((uid, gid)) }
}

/// The names of the environment of a spec.
fn env_names(spec: &ChildSpec) -> BTreeSet<String> {
    spec.env.iter().map(|(name, _)| name.to_string_lossy().into_owned()).collect()
}

/// The value of the environment variable `name` of a spec.
fn env_value(spec: &ChildSpec, name: &str) -> String {
    spec.env.iter().find(|(found, _)| found == name).map(|(_, value)| value.to_string_lossy().into_owned()).unwrap()
}

/// The arguments of a spec as text.
fn args_of(spec: &ChildSpec) -> Vec<String> {
    spec.args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// U1 the ready line.

/// U1: a real `ferrobase shard` starts; its ready line names the three paths that the router gave; `stats` answers
/// with the cap; the stop ends it in order (no crash) and removes its directories.
#[tokio::test]
async fn u1_a_real_shard_starts_and_answers_stats() {
    let mut world = World::start(Setup::new(Mode::Direct, None)).await;
    let handle = world.shards.start(&key("/srv/apps/one"), 2).await.unwrap();
    let run = world.root.join("run").join(&handle.name).join(handle.generation.to_string());
    assert_eq!(
        (handle.config.clone(), handle.http.clone(), handle.listen.clone()),
        (run.join("config.sock"), run.join("http.sock"), run.join("listen.sock"))
    );
    assert!(handle.name.starts_with(&format!("shard-{}-", key("/srv/apps/one").hex12())), "{}", handle.name);
    let stats = handle.client(Arc::clone(&world.timer)).stats().await.unwrap();
    assert_eq!(stats.ceilings.max_orgs, 2, "shard.maxOrgs is the cap");
    assert_eq!(stats.orgs, 0);
    world.shards.stop_all(STOP_GRACE).await;
    let exit = world.exit().await;
    assert_eq!((exit.name.as_str(), exit.crashed, exit.code), (handle.name.as_str(), false, Some(0)), "{exit:?}");
    let (run, pid_file, dirs) = world.shard_paths(&handle);
    assert!(!run.exists() && !pid_file.exists() && !dirs.exists());
}

/// U1: a fake shard whose ready line names other paths is killed and the start fails; the twin with the right paths
/// starts.
#[tokio::test]
async fn u1_a_ready_line_with_other_paths_is_killed() {
    let swapped = r#"printf '{"event":"ready","configSocket":"%s","httpSocket":"%s","listenSocket":"%s"}\n' "$5" "$3" "$7"
exec sleep 300"#;
    let mut world = World::start(Setup::new(Mode::Direct, Some(swapped))).await;
    let error = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap_err();
    assert!(matches!(error, SuperviseError::BadReady { .. }), "{error}");
    let exit = world.exit().await;
    assert_eq!(exit.signal, Some(9), "the shard is killed: {exit:?}");
    assert_eq!(world.shards.live(), 0);

    let mut twin = World::start(Setup::new(Mode::Direct, Some(&living()))).await;
    let handle = twin.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    assert!(handle.pid > 0);
    kill(handle.pid);
    twin.exit().await;
}

/// U1: a shard that writes no ready line in 30 s on the timer is killed (the twin: the ready line comes at once, as in
/// the test above).
#[tokio::test]
async fn u1_no_ready_line_in_30_s_is_a_kill() {
    let world = World::start(Setup::new(Mode::Direct, Some("exec sleep 300"))).await;
    let before = world.clock.waits();
    let shards = world.shards.clone();
    let start = ferrobase_spawn::spawn(async move { shards.start(&key("/srv/apps/one"), 1).await });
    tokio::time::timeout(HANG_GUARD, world.clock.sleeping(before + 2)).await.expect("the ready wait waits on the clock");
    assert!(!start.is_finished(), "no ready line: the start waits");
    world.clock.advance(ferrobase_router::supervise::READY_WAIT);
    let error = tokio::time::timeout(HANG_GUARD, start).await.expect("the start ended").unwrap().unwrap_err();
    assert!(matches!(error, SuperviseError::NoReady { .. }), "{error}");
}

// ---------------------------------------------------------------------------------------------------------------------
// U2 the environment, the descriptors and the tmp directory.

/// U2: the `ChildSpec` of the form that the start sent holds only the names of ruling 16 (with a Sentry DSN), `HOME`
/// and `TMPDIR` are the shard's own directories; the pid file is written after the spawn; after the exit the shard's
/// `tmp`, its generation directory and its pid file are gone.
#[tokio::test]
async fn u2_the_child_env_and_the_tmp_after_the_exit() {
    let dsn = "shardSentryDsn =\"https://key@sentry.example.test/1\"";
    let mut world = World::start(Setup { router_extra: dsn, ..Setup::new(Mode::Direct, Some(&living())) }).await;
    let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    let forms = world.shards.sent_forms();
    let [form] = forms.as_slice() else { panic!("one form: {forms:?}") };
    let layout = Layout { root: world.root.clone(), ferrobase_bin: world.bin.clone(), has_cgroup: false };
    let spec = child_spec(form, &layout, &direct_ids()).unwrap();
    let want: BTreeSet<String> = ["HOME", "TMPDIR", "PATH", "TZ", "FERROBASE_LOG_SENTRY_DSN"].into_iter().map(str::to_string).collect();
    assert_eq!(env_names(&spec), want);
    let (run, pid_file, dirs) = world.shard_paths(&handle);
    assert_eq!(env_value(&spec, "HOME"), dirs.join("home").to_string_lossy());
    assert_eq!(env_value(&spec, "TMPDIR"), dirs.join("tmp").to_string_lossy());
    // The pid, then (Linux) the start time of the process, which tells the shard from a later process with its pid.
    let text = std::fs::read_to_string(&pid_file).unwrap();
    let mut parts = text.split_whitespace();
    assert_eq!(parts.next(), Some(handle.pid.to_string().as_str()), "the pid file after the spawn: {text}");
    if cfg!(target_os = "linux") {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", handle.pid)).unwrap();
        let start = stat.rsplit_once(')').unwrap().1.split_whitespace().nth(19).map(str::to_string);
        assert_eq!(parts.next().map(str::to_string), start, "the start time in the pid file: {text}");
    }
    assert_eq!(crate::common::mode_of(&pid_file), 0o600);
    for dir in [&run, &dirs, &dirs.join("home"), &dirs.join("tmp")] {
        assert_eq!(crate::common::mode_of(dir), 0o700, "{}", dir.display());
    }
    std::fs::write(dirs.join("tmp/scratch"), "x").unwrap();
    world.shards.stop_all(STOP_GRACE).await;
    world.exit().await;
    assert!(!dirs.join("tmp").exists(), "the shard's tmp is deleted after the exit");
    assert!(!run.exists() && !pid_file.exists());
}

/// U2 (the twin of the DSN): with no DSN in `router.toml`, the child gets `HOME`, `TMPDIR`, `PATH` and `TZ` only.
#[tokio::test]
async fn u2_with_no_dsn_the_env_is_four_names() {
    let world = World::start(Setup::new(Mode::Direct, Some(&living()))).await;
    let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    let layout = Layout { root: world.root.clone(), ferrobase_bin: world.bin.clone(), has_cgroup: false };
    let spec = child_spec(&world.shards.sent_forms()[0], &layout, &direct_ids()).unwrap();
    let want: BTreeSet<String> = ["HOME", "TMPDIR", "PATH", "TZ"].into_iter().map(str::to_string).collect();
    assert_eq!(env_names(&spec), want);
    kill(handle.pid);
}

/// U2b: the real child has only the four names in `/proc/<pid>/environ` (`TZ` is `UTC`); its stdin is `/dev/null`, its stdout and
/// stderr are pipes, and no descriptor of it is the lock of the root that the router holds.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn u2b_the_real_child_env_and_descriptors() {
    let world = World::start(Setup::new(Mode::Direct, None)).await;
    let lock = RootLock::take(&Root::check(&world.root, PrivMode::Direct).unwrap()).unwrap();
    let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    let environ = std::fs::read(format!("/proc/{}/environ", handle.pid)).unwrap();
    let entries: Vec<String> = environ
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect();
    let names: BTreeSet<String> = entries.iter().map(|entry| entry.split('=').next().unwrap().to_string()).collect();
    assert_eq!(names, ["HOME", "PATH", "TMPDIR", "TZ"].into_iter().map(str::to_string).collect::<BTreeSet<_>>());
    assert!(entries.iter().any(|entry| entry == "TZ=UTC"), "{entries:?}");
    let link = |fd: &str| std::fs::read_link(format!("/proc/{}/fd/{fd}", handle.pid)).unwrap().to_string_lossy().into_owned();
    assert_eq!(link("0"), "/dev/null");
    assert!(link("1").starts_with("pipe:") && link("2").starts_with("pipe:"), "{} {}", link("1"), link("2"));
    let lock_path = world.root.join(ferrobase_router::lock::LOCK_FILE);
    for entry in std::fs::read_dir(format!("/proc/{}/fd", handle.pid)).unwrap() {
        let target = std::fs::read_link(entry.unwrap().path()).unwrap_or_default();
        assert_ne!(target, lock_path, "the lock of the root is close-on-exec");
    }
    world.shards.stop_all(STOP_GRACE).await;
    drop(lock);
}

/// A fake shard that writes the set of its open descriptors (0-1023) to stderr as `fds: <n> …`, before its ready line.
/// The test `[ -e /dev/fd/<n> ]` is a built-in of the shell that opens nothing, on Linux and on macOS.
/// The list runs in a new shell from `-c`: the shell of the script holds the script open on a descriptor of its own,
/// with close-on-exec, which an inherited descriptor does not have.
const LIST_FDS: &str = r#"/bin/sh -c 'fds=""; n=0; while [ "$n" -lt 1024 ]; do if [ -e "/dev/fd/$n" ]; then fds="$fds $n"; fi; n=$((n+1)); done; echo "fds:$fds" >&2'"#;

/// Checklist 41 in one mode: the child has the descriptors 0, 1 and 2 only, also while the router holds the lock of the
/// root and the test holds other descriptors.
async fn the_child_has_only_fds_0_1_2(mode: Mode) {
    let capture = ferrobase_testlog::Capturing::start();
    let body = format!("{LIST_FDS}\n{}", living());
    let mut world = World::start(Setup::new(mode, Some(&body))).await;
    let _lock = (mode == Mode::Direct).then(|| RootLock::take(&Root::check(&world.root, PrivMode::Direct).unwrap()).unwrap());
    let _open = std::fs::File::open(&world.bin).unwrap();
    world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    world.shards.stop_all(STOP_GRACE).await;
    world.exit().await;
    let lists: Vec<String> = capture
        .named("shard output")
        .iter()
        .filter_map(|event| event.field("text").filter(|text| text.starts_with("fds:")).map(str::to_string))
        .collect();
    assert_eq!(lists, ["fds: 0 1 2"], "{mode:?}");
}

/// Checklist 41 in `Direct` mode: the router leaks none of its own descriptors to a child. The fake shard is `/bin/sh`,
/// so the close of the shard does not run here. It runs in an fd child, which first closes the descriptors that the
/// test process inherited from CI's runner, as a clean launcher would not pass them (ruling R-6-D1b).
#[tokio::test]
async fn the_child_has_only_fds_0_1_2_direct() {
    run_fd_child("supervise::fd_child_only_fds_0_1_2_direct").await;
}

/// Checklist 41 in `Helper` mode, in an fd child as [`the_child_has_only_fds_0_1_2_direct`].
#[tokio::test]
async fn the_child_has_only_fds_0_1_2_helper() {
    run_fd_child("supervise::fd_child_only_fds_0_1_2_helper").await;
}

/// The fd child of [`the_child_has_only_fds_0_1_2_direct`].
#[test]
#[ignore = "an fd child: run_fd_child starts it"]
fn fd_child_only_fds_0_1_2_direct() {
    fd_child_runtime().block_on(the_child_has_only_fds_0_1_2(Mode::Direct));
}

/// The fd child of [`the_child_has_only_fds_0_1_2_helper`].
#[test]
#[ignore = "an fd child: run_fd_child starts it"]
fn fd_child_only_fds_0_1_2_helper() {
    fd_child_runtime().block_on(the_child_has_only_fds_0_1_2(Mode::Helper));
}

// ---------------------------------------------------------------------------------------------------------------------
// U3 the log lines.

/// U3: in `Direct` mode the output of the shard goes through `lines`: a line over 1 MiB arrives cut to the limit, as
/// one `shard output` line of the router's log with the shard name.
#[tokio::test]
async fn u3_a_long_line_arrives_cut() {
    let capture = ferrobase_testlog::Capturing::start();
    let body = format!("{READY}\nhead -c {} /dev/zero | tr '\\0' a\necho\nexit 0", MAX_LINE + 4096);
    let mut world = World::start(Setup::new(Mode::Direct, Some(&body))).await;
    let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    world.exit().await;
    let lines = capture.named("shard output");
    let long: Vec<_> = lines.iter().filter(|event| event.field("text").is_some_and(|text| text.starts_with('a'))).collect();
    let [line] = long.as_slice() else { panic!("one long line: {} lines", lines.len()) };
    assert_eq!(line.field("text").unwrap().len(), MAX_LINE, "cut to the limit");
    assert_eq!(line.field("shard"), Some(handle.name.as_str()));
}

// ---------------------------------------------------------------------------------------------------------------------
// U4 the crash and the back-off.

/// U4: a killed shard is a crash with its signal and a back-off of 1 s on the test clock; a start of its key in the
/// back-off is refused, and after it passes it starts; the next crash doubles the back-off. A waiter on an answer of
/// the shard ends at the exit event, not at a time limit (checklist 6).
#[tokio::test]
async fn u4_a_killed_shard_is_a_crash_with_a_back_off() {
    let capture = ferrobase_testlog::Capturing::start();
    let mut world = World::start(Setup::new(Mode::Direct, Some(&living()))).await;
    let one = key("/srv/apps/one");
    let handle = world.shards.start(&one, 1).await.unwrap();
    kill(handle.pid);
    let exit = world.exit().await;
    assert_eq!((exit.crashed, exit.signal, exit.back_off), (true, Some(9), Some(BACK_OFF_FIRST)), "{exit:?}");
    let crashes = capture.named("a shard ended by itself");
    assert_eq!(crashes.len(), 1);
    assert_eq!(crashes[0].field("signal"), Some("9"));
    let refused = world.shards.start(&one, 1).await.unwrap_err();
    assert!(matches!(refused, SuperviseError::BackOff { retry_after } if retry_after == BACK_OFF_FIRST), "{refused}");
    // The twin: another key starts in the back-off of the first.
    let other = world.shards.start(&key("/srv/apps/two"), 1).await.unwrap();
    world.clock.advance(BACK_OFF_FIRST);
    let again = world.shards.start(&one, 1).await.unwrap();

    // A waiter on an open that the shard never answers ends at the exit.
    let listener = tokio::net::UnixListener::bind(&again.config).unwrap();
    let client = ShardClient::new(again.config.clone(), Arc::clone(&world.timer));
    let body = OpenBody {
        org: "a".into(),
        app_dir: "/srv/apps/one".into(),
        data: "/x".into(),
        prebuilt: "/y".into(),
        set: Default::default(),
        env_file: "/z".into(),
    };
    let waiter = {
        let again = again.clone();
        ferrobase_spawn::spawn(async move {
            tokio::select! {
                answer = client.open(&body) => format!("answer {answer:?}"),
                exit = again.ended() => format!("exit {:?}", exit.signal),
            }
        })
    };
    let (_held, _) = tokio::time::timeout(HANG_GUARD, listener.accept()).await.expect("the open connects").unwrap();
    kill(again.pid);
    assert_eq!(tokio::time::timeout(HANG_GUARD, waiter).await.expect("the waiter ended").unwrap(), "exit Some(9)");
    let exit = world.exit().await;
    assert_eq!(exit.back_off, Some(BACK_OFF_FIRST * 2), "the second crash of the key in 10 minutes doubles it");
    kill(other.pid);
}

/// Starts a shard of `key` in `world`, kills it, and gives the back-off of its crash.
async fn crash_once(world: &mut World, key: &ShardKey) -> Duration {
    let handle = world.shards.start(key, 1).await.unwrap();
    kill(handle.pid);
    let exit = world.exit().await;
    assert!(exit.crashed, "{exit:?}");
    exit.back_off.unwrap()
}

/// Ruling 18: the back-off doubles for each crash of a key in 10 minutes, and is never more than 60 s.
#[tokio::test]
async fn u4_the_back_off_is_at_most_60_s() {
    let mut world = World::start(Setup::new(Mode::Direct, Some(&living()))).await;
    let one = key("/srv/apps/one");
    let mut seen = Vec::new();
    for _ in 0..7 {
        let back_off = crash_once(&mut world, &one).await;
        seen.push(back_off.as_secs());
        world.clock.advance(back_off);
    }
    assert_eq!(seen, [1, 2, 4, 8, 16, 32, 60]);
    assert_eq!(BACK_OFF_MOST, Duration::from_secs(60));
}

/// Ruling 18: a crash 10 minutes or more after the crashes before it backs off 1 s again (the twin: the doubling of the
/// test above, with crashes 1 s apart).
#[tokio::test]
async fn u4_the_back_off_goes_back_to_1_s_after_10_minutes() {
    let mut world = World::start(Setup::new(Mode::Direct, Some(&living()))).await;
    let one = key("/srv/apps/one");
    assert_eq!(crash_once(&mut world, &one).await, BACK_OFF_FIRST);
    world.clock.advance(BACK_OFF_FIRST);
    assert_eq!(crash_once(&mut world, &one).await, BACK_OFF_FIRST * 2);
    world.clock.advance(CRASH_WINDOW);
    assert_eq!(crash_once(&mut world, &one).await, BACK_OFF_FIRST);
}

/// Ruling 18: a shard that ends with the code 70 or 1 by itself is a crash, and the crash line names the code and its
/// meaning.
#[tokio::test]
async fn u4_the_crash_line_names_the_exit_code() {
    for (code, meaning) in [(EXIT_STOP_FAILED, "the stop of an org failed"), (EXIT_START_FAILED, "a failure at the start")] {
        let capture = ferrobase_testlog::Capturing::start();
        let body = format!("{READY}\nexit {code}");
        let mut world = World::start(Setup::new(Mode::Direct, Some(&body))).await;
        world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
        let exit = world.exit().await;
        assert_eq!((exit.crashed, exit.code), (true, Some(code)), "{exit:?}");
        let crashes = capture.named("a shard ended by itself");
        let [line] = crashes.as_slice() else { panic!("one crash line: {crashes:?}") };
        assert_eq!(line.field("code"), Some(code.to_string().as_str()));
        assert!(line.field("meaning").is_some_and(|text| text.starts_with(meaning)), "{line:?}");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// U5 the stop.

/// U5 in one mode: a shard that ignores SIGTERM lives through the grace, and gets SIGKILL after 15 s on the test clock.
async fn stop_all_kills_after_the_grace(mode: Mode) {
    let body = format!("trap '' TERM\n{READY}\nexec sleep 300");
    let mut world = World::start(Setup::new(mode, Some(&body))).await;
    let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    let before = world.clock.waits();
    let shards = world.shards.clone();
    let stop = ferrobase_spawn::spawn(async move { shards.stop_all(STOP_GRACE).await });
    tokio::time::timeout(HANG_GUARD, world.clock.sleeping(before + 1)).await.expect("the grace waits on the clock");
    assert!(matches!(world.exits.try_recv(), Err(broadcast::error::TryRecvError::Empty)), "SIGTERM is ignored: no exit yet");
    assert!(!stop.is_finished());
    world.clock.advance(STOP_GRACE);
    let exit = world.exit().await;
    assert_eq!((exit.name.as_str(), exit.signal, exit.crashed), (handle.name.as_str(), Some(9), false), "{mode:?}: {exit:?}");
    tokio::time::timeout(HANG_GUARD, stop).await.expect("the stop ended").unwrap();
    assert_eq!(world.shards.live(), 0);
}

/// U5 in `Direct` mode.
#[tokio::test]
async fn u5_stop_all_kills_after_the_grace_direct() {
    stop_all_kills_after_the_grace(Mode::Direct).await;
}

/// U5 in `Helper` mode (the in-process helper).
#[tokio::test]
async fn u5_stop_all_kills_after_the_grace_helper() {
    stop_all_kills_after_the_grace(Mode::Helper).await;
}

/// U5 (the twin): a shard that takes SIGTERM ends before the grace, with no SIGKILL.
#[tokio::test]
async fn u5_a_shard_that_takes_sigterm_ends_at_once() {
    let mut world = World::start(Setup::new(Mode::Direct, Some(&living()))).await;
    world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    tokio::time::timeout(HANG_GUARD, world.shards.stop_all(STOP_GRACE)).await.expect("the stop ended with no clock move");
    assert_eq!(world.exit().await.signal, Some(15));
}

/// A start of `world` held before its gives: the task and the sender that lets it go on.
async fn held_start(world: &World) -> (tokio::task::JoinHandle<Result<ShardHandle, SuperviseError>>, tokio::sync::oneshot::Sender<()>) {
    let (reached, open) = world.shards.hold_next_start();
    let shards = world.shards.clone();
    let start = ferrobase_spawn::spawn(async move { shards.start(&key("/srv/apps/one"), 1).await });
    tokio::time::timeout(HANG_GUARD, reached).await.expect("the start waits at the gate").unwrap();
    (start, open)
}

/// Ruling 19: a start in flight while `stop_all` runs is stopped after its spawn and fails, and the stop ends when
/// that shard ended; a start after the stop is refused.
#[tokio::test]
async fn u5_a_start_in_flight_during_stop_all_is_stopped() {
    for mode in [Mode::Direct, Mode::Helper] {
        let mut world = World::start(Setup::new(mode, Some(&living()))).await;
        let (start, open) = held_start(&world).await;
        let before = world.clock.waits();
        let shards = world.shards.clone();
        let stop = ferrobase_spawn::spawn(async move { shards.stop_all(STOP_GRACE).await });
        tokio::time::timeout(HANG_GUARD, world.clock.sleeping(before + 1)).await.expect("the stop waits for its grace");
        open.send(()).unwrap();
        let error = tokio::time::timeout(HANG_GUARD, start).await.expect("the start ended").unwrap().unwrap_err();
        assert!(matches!(error, SuperviseError::Stopping), "{mode:?}: {error}");
        let exit = world.exit().await;
        assert_eq!((exit.signal, exit.crashed), (Some(15), false), "{mode:?}: {exit:?}");
        tokio::time::timeout(HANG_GUARD, stop).await.expect("the stop ended").unwrap();
        assert_eq!(world.shards.live(), 0);
        let refused = world.shards.start(&key("/srv/apps/two"), 1).await.unwrap_err();
        assert!(matches!(refused, SuperviseError::Stopping), "{mode:?}: {refused}");
    }
}

/// Ruling 19: a start in flight that spawns after the grace of the stop gets SIGKILL (a shard that ignores SIGTERM).
#[tokio::test]
async fn u5_a_start_in_flight_after_the_grace_gets_sigkill() {
    let body = format!("trap '' TERM\n{READY}\nexec sleep 300");
    let mut world = World::start(Setup::new(Mode::Direct, Some(&body))).await;
    let (start, open) = held_start(&world).await;
    let before = world.clock.waits();
    let shards = world.shards.clone();
    let stop = ferrobase_spawn::spawn(async move { shards.stop_all(STOP_GRACE).await });
    tokio::time::timeout(HANG_GUARD, world.clock.sleeping(before + 1)).await.expect("the stop waits for its grace");
    let mut killing = world.shards.killing_set();
    world.clock.advance(STOP_GRACE);
    // The stop listed the shards to kill (none had a child) before the start goes on: only the start can kill it.
    tokio::time::timeout(HANG_GUARD, killing.wait_for(|set| *set)).await.expect("the stop passed its grace").unwrap();
    open.send(()).unwrap();
    let error = tokio::time::timeout(HANG_GUARD, start).await.expect("the start ended").unwrap().unwrap_err();
    assert!(matches!(error, SuperviseError::Stopping), "{error}");
    assert_eq!(world.exit().await.signal, Some(9));
    tokio::time::timeout(HANG_GUARD, stop).await.expect("the stop ended").unwrap();
}

/// The twin of the start in flight: with no stop, the held start goes on and the shard runs.
#[tokio::test]
async fn u5_a_held_start_with_no_stop_completes() {
    let world = World::start(Setup::new(Mode::Direct, Some(&living()))).await;
    let (start, open) = held_start(&world).await;
    open.send(()).unwrap();
    let handle = tokio::time::timeout(HANG_GUARD, start).await.expect("the start ended").unwrap().unwrap();
    assert_eq!(world.shards.live(), 1);
    kill(handle.pid);
}

// ---------------------------------------------------------------------------------------------------------------------
// U6, U8, U9 the router's start: the lock, the reap, the accept.

/// A root of a router child in `parent`: `router.toml` = `minimal_to_serve()`, checked in `Direct` mode.
fn router_root(parent: &Path) -> Root {
    let root = parent.join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("router.toml"), minimal_to_serve()).unwrap();
    std::fs::set_permissions(root.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
    Root::check(&root, PrivMode::Direct).unwrap()
}

/// The shard name of the leftover shards.
const LEFTOVER: &str = "shard-0123456789ab-1";

/// A leftover real shard of an earlier router in `run/<LEFTOVER>/5/`, with its pid file: the child, its pid, the pid
/// file and the generation directory.
async fn leftover(root: &Root) -> (tokio::process::Child, u32, PathBuf, PathBuf) {
    let shard_run = root.path().join("run").join(LEFTOVER);
    let generation = shard_run.join("5");
    for dir in [&shard_run, &generation] {
        std::fs::create_dir(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let (child, pid) = real_shard(&generation).await;
    let pid_file = shard_run.join("5.pid");
    std::fs::write(&pid_file, pid.to_string()).unwrap();
    (child, pid, pid_file, generation)
}

/// Starts `ferrobase-router serve --root <root>` and gives the child and its ready line.
async fn router_child(root: &Path) -> (tokio::process::Child, Value) {
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"))
        .args(["serve", "--root"])
        .arg(root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(HANG_GUARD, stdout.read_line(&mut line)).await.expect("a ready line").unwrap();
    (child, serde_json::from_str(&line).unwrap())
}

/// Runs `ferrobase-router serve --root <root>` to its end: the success and stderr.
async fn router_refused(root: &Path) -> (bool, String) {
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"))
        .args(["serve", "--root"])
        .arg(root)
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(HANG_GUARD, output).await.expect("the router ended").unwrap();
    (output.status.success(), String::from_utf8_lossy(&output.stderr).into_owned())
}

/// U6: the router's start reaps a leftover shard after the lock and before the first accept: its ready line (written
/// after the bind, before the first accept) names the reaped pid, the shard is killed, and its pid file is gone.
#[tokio::test]
async fn u6_the_start_reaps_before_the_first_accept() {
    let parent = private_dir();
    let root = router_root(parent.path());
    let (mut shard, pid, pid_file, generation) = leftover(&root).await;
    let (mut router, ready) = router_child(root.path()).await;
    assert_eq!(ready["reaped"], json!([pid]), "{ready}");
    let status = tokio::time::timeout(HANG_GUARD, shard.wait()).await.expect("the shard ended").unwrap();
    use std::os::unix::process::ExitStatusExt as _;
    assert_eq!(status.signal(), Some(9));
    assert!(!pid_file.exists() && !generation.exists());
    router.kill().await.unwrap();
}

/// U6 in `Helper` mode (ruling 46): `Privileged::reap` gives the pids that the helper reaped before its `Hello`.
#[tokio::test]
async fn u6_in_helper_mode_the_reaped_pids_come_from_hello() {
    let parent = private_dir();
    let root = parent.path().join("root");
    let generation = root.join("run").join(LEFTOVER).join("5");
    std::fs::create_dir_all(&generation).unwrap();
    for dir in [root.clone(), root.join("run"), root.join("run").join(LEFTOVER)] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o711)).unwrap();
    }
    std::fs::set_permissions(&generation, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (mut shard, pid) = real_shard(&generation).await;
    std::fs::write(root.join("run").join(LEFTOVER).join("5.pid"), pid.to_string()).unwrap();
    let bin = fake_bin(parent.path(), "ferrobase", "exit 0");
    let config = HelperConfig::for_test(&root, &bin);
    let mut events = config.events();
    let clock = TestClock::at(1_000_000);
    let task = ferrobase_spawn::spawn(helper::serve(config, Arc::new(clock)));
    tokio::time::timeout(HANG_GUARD, async { while events.recv().await.unwrap() != ferrobase_router::child::RunEvent::Serving {} })
        .await
        .expect("the helper serves");
    let (uid, gid) = own_ids();
    let fields = HelloFields {
        uid_base: UID_BASE,
        uid_range: UID_RANGE,
        router_uid: uid,
        router_gid: gid,
        binary_sha256: sha256_file(&bin).unwrap(),
        cgroup_root: None,
    };
    let client = HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
    assert_eq!(Privileged::Helper(client).reap().await.unwrap(), vec![pid]);
    let status = tokio::time::timeout(HANG_GUARD, shard.wait()).await.expect("the shard ended").unwrap();
    use std::os::unix::process::ExitStatusExt as _;
    assert_eq!(status.signal(), Some(9));
    task.abort();
}

/// B7 (re-review M4): a stop whose remove of the admin socket fails (here a directory took its path) logs one `error`
/// line and goes on: the router ends with success, and the lock of the root is free, so a second router starts.
#[tokio::test]
async fn u8_a_failed_remove_of_the_admin_socket_does_not_stop_the_stop() {
    let parent = private_dir();
    let root = router_root(parent.path());
    let mut router = tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"))
        .args(["serve", "--root"])
        .arg(root.path())
        .env("RUST_LOG", "info")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = tokio::io::BufReader::new(router.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(HANG_GUARD, stdout.read_line(&mut line)).await.expect("a ready line").unwrap();
    let socket = root.path().join(ferrobase_router::admin::ADMIN_SOCKET);
    std::fs::remove_file(&socket).unwrap();
    std::fs::create_dir(&socket).unwrap();
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(i32::try_from(router.id().unwrap()).unwrap()), nix::sys::signal::Signal::SIGTERM)
        .unwrap();
    let mut stderr = router.stderr.take().unwrap();
    let mut log = String::new();
    tokio::time::timeout(HANG_GUARD, tokio::io::AsyncReadExt::read_to_string(&mut stderr, &mut log)).await.expect("the log ended").unwrap();
    let status = tokio::time::timeout(HANG_GUARD, router.wait()).await.expect("the router ended").unwrap();
    assert!(status.success(), "the stop goes on after the failed remove: {status:?} {log}");
    assert!(log.contains("the admin socket cannot be removed at the stop"), "{log}");
    std::fs::remove_dir(&socket).unwrap();
    let (mut second, ready) = router_child(root.path()).await;
    assert_eq!(ready["event"], "ready", "the lock of the root is free: {ready}");
    second.kill().await.unwrap();
}

/// U6 (A7): the reap removes the temp file `<generation>.pid.tmp` that a crash before the rename left in
/// `run/<shard>/`. The twin: a file of another name stays.
#[tokio::test]
async fn u6_the_reap_removes_the_temp_file_of_a_pid_file() {
    let parent = private_dir();
    let root = parent.path().join("root");
    let shard_run = root.join("run").join(LEFTOVER);
    std::fs::create_dir_all(&shard_run).unwrap();
    for dir in [root.clone(), root.join("run"), shard_run.clone()] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o711)).unwrap();
    }
    std::fs::write(shard_run.join("7.pid.tmp"), "123").unwrap();
    std::fs::write(shard_run.join("notes.tmp"), "kept").unwrap();
    let bin = fake_bin(parent.path(), "ferrobase", "exit 0");
    let config = HelperConfig::for_test(&root, &bin);
    let mut events = config.events();
    let task = ferrobase_spawn::spawn(helper::serve(config, Arc::new(TestClock::at(1_000_000))));
    tokio::time::timeout(HANG_GUARD, async { while events.recv().await.unwrap() != ferrobase_router::child::RunEvent::Serving {} })
        .await
        .expect("the helper serves");
    let (uid, gid) = own_ids();
    let fields = HelloFields {
        uid_base: UID_BASE,
        uid_range: UID_RANGE,
        router_uid: uid,
        router_gid: gid,
        binary_sha256: sha256_file(&bin).unwrap(),
        cgroup_root: None,
    };
    let client = HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
    assert_eq!(Privileged::Helper(client).reap().await.unwrap(), Vec::<u32>::new());
    assert!(!shard_run.join("7.pid.tmp").exists(), "the temp file of a pid file is gone");
    assert!(shard_run.join("notes.tmp").exists(), "the twin: another file stays");
    task.abort();
}

/// U9: a router that cannot take the lock of the root reaps nothing (the lock comes before the reap): the leftover
/// shard lives and its pid file stays (the twin: U6, where the lock is free).
#[tokio::test]
async fn u9_a_router_that_cannot_lock_reaps_nothing() {
    let parent = private_dir();
    let root = router_root(parent.path());
    let (mut shard, _, pid_file, generation) = leftover(&root).await;
    let held = RootLock::take(&root).unwrap();
    let (ok, stderr) = router_refused(root.path()).await;
    assert!(!ok);
    assert!(stderr.contains("another router runs on this root"), "{stderr}");
    assert!(pid_file.exists() && generation.exists(), "no reap ran");
    assert!(shard.try_wait().unwrap().is_none(), "the leftover shard lives");
    drop(held);
    shard.kill().await.unwrap();
}

/// The start of the router refuses a root below a symbolic link, with an error that names the link and no `CANTOPEN`
/// of the store. The twin: the same root by its path with no link serves.
#[tokio::test]
async fn the_start_refuses_a_root_below_a_symbolic_link() {
    let parent = private_dir();
    let real = parent.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = router_root(&real);
    let link = parent.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let (ok, stderr) = router_refused(&link.join("root")).await;
    assert!(!ok, "{stderr}");
    assert!(stderr.contains(&format!("the symbolic link {}", link.display())), "{stderr}");
    assert!(stderr.contains("refuses a symbolic link"), "{stderr}");
    assert!(!stderr.contains("unable to open database file"), "{stderr}");
    let (mut router, ready) = router_child(root.path()).await;
    assert_eq!(ready["event"], "ready", "the twin: the path with no link serves");
    router.kill().await.unwrap();
}

/// U8: a second router on the same root is refused by the lock, and the first one still serves (the second did not
/// remove its admin socket).
#[tokio::test]
async fn u8_a_second_router_on_the_same_root_is_refused() {
    let parent = private_dir();
    let root = router_root(parent.path());
    let (mut first, ready) = router_child(root.path()).await;
    assert_eq!(ready["event"], "ready");
    let (ok, stderr) = router_refused(root.path()).await;
    assert!(!ok);
    assert!(stderr.contains("another router runs on this root"), "{stderr}");
    let answer = ferrobase_router::admin::call(root.path(), &ferrobase_router::admin::AdminOp::OrgList).await.unwrap();
    assert!(answer.ok, "{answer:?}");
    first.kill().await.unwrap();
}

// ---------------------------------------------------------------------------------------------------------------------
// U7 cgroups.

/// A fake cgroup root: a 0700 temporary directory with `cgroup.subtree_control`.
fn fake_cgroup_root(controllers: &str) -> tempfile::TempDir {
    let dir = private_dir();
    std::fs::write(dir.path().join("cgroup.subtree_control"), controllers).unwrap();
    dir
}

/// U7: in `Direct` mode the router writes the cgroup of a shard: the limits before the child (the child reads them at
/// its start), the pid in `cgroup.procs` before the start ends (so before any open), and `shard.memoryMb` is 90% of
/// `shards.memoryMb`.
#[tokio::test]
async fn u7_the_cgroup_files_and_their_order() {
    let capture = ferrobase_testlog::Capturing::start();
    let cgroups = fake_cgroup_root("cpu io memory pids");
    // On stderr and before the ready line: the start waits for it, so the line is out before the stop.
    let body = format!(
        "echo \"limits=$(cat {}/*/memory.max) $(cat {}/*/pids.max)\" >&2\n{READY}\nexec sleep 300",
        cgroups.path().display(),
        cgroups.path().display()
    );
    let mut world = World::start(Setup { cgroup_root: Some(cgroups.path()), ..Setup::new(Mode::Direct, Some(&body)) }).await;
    let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    let made: Vec<PathBuf> =
        std::fs::read_dir(cgroups.path()).unwrap().map(|entry| entry.unwrap().path()).filter(|path| path.is_dir()).collect();
    let [cgroup] = made.as_slice() else { panic!("one cgroup: {made:?}") };
    let read = |name: &str| std::fs::read_to_string(cgroup.join(name)).unwrap();
    assert_eq!(read("memory.max"), (1500u64 * 1024 * 1024).to_string());
    assert_eq!(read("pids.max"), "256");
    assert_eq!(read("cpu.max"), "50000 100000");
    assert_eq!(read("cgroup.procs"), handle.pid.to_string(), "the pid is in cgroup.procs when the start ends");
    let SpawnForm::Shard { set, limits, .. } = &world.shards.sent_forms()[0] else { panic!("a shard form") };
    assert_eq!(set.get("shard.memoryMb").map(String::as_str), Some("1350"), "90% of 1500");
    assert!(limits.is_some());
    std::fs::write(cgroup.join("cgroup.events"), "populated 0\n").unwrap();
    world.shards.stop_all(STOP_GRACE).await;
    world.exit().await;
    let seen: Vec<String> = capture.named("shard output").iter().filter_map(|event| event.field("text").map(str::to_string)).collect();
    assert!(seen.contains(&format!("limits={} 256", 1500u64 * 1024 * 1024)), "the child saw the limits at its start: {seen:?}");
}

/// U7: a cgroup write that fails stops the start: no shard runs, and its directories are gone (the twin: the test
/// above).
#[tokio::test]
async fn u7_a_failed_cgroup_write_stops_the_start() {
    let cgroups = fake_cgroup_root("cpu memory pids");
    let world = World::start(Setup { cgroup_root: Some(cgroups.path()), ..Setup::new(Mode::Direct, Some(&living())) }).await;
    std::fs::set_permissions(cgroups.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let error = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap_err();
    std::fs::set_permissions(cgroups.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(error, SuperviseError::Privileged { source: PrivError::Io(_), .. }), "{error}");
    assert_eq!(world.shards.live(), 0);
    assert_eq!(std::fs::read_dir(world.path("shards")).unwrap().count(), 0, "no shard directory is left");
}

/// U7b: `shards.cgroupRoot` with no `shards.memoryMb`, `pids` or `cpu` is a start error (one case for each); the twin
/// with all three passes. In `Direct` mode a `cgroup.subtree_control` with no `pids` is a start error that names it.
#[tokio::test]
async fn u7b_a_cgroup_root_needs_its_limits() {
    let all = "cgroupRoot = \"/sys/fs/cgroup/router\"\nmemoryMb = 1500\npids = 256\ncpu = 50\n";
    for missing in ["memoryMb", "pids", "cpu"] {
        let text: String = all.lines().filter(|line| !line.starts_with(missing)).map(|line| format!("{line}\n")).collect();
        let error =
            RouterSettings::parse(PathBuf::from("/srv/router"), &settings_text(Path::new("/bin/f"), "", &text)).unwrap_err().to_string();
        assert!(error.contains(&format!("shards.{missing}")) && error.contains("cgroupRoot"), "{missing}: {error}");
    }
    RouterSettings::parse(PathBuf::from("/srv/router"), &settings_text(Path::new("/bin/f"), "", all)).unwrap();

    let cgroups = fake_cgroup_root("cpu memory io");
    let parent = private_dir();
    let text = format!("cgroupRoot = \"{}\"\nmemoryMb = 1500\npids = 256\ncpu = 50\n", cgroups.path().display());
    let settings = RouterSettings::parse(parent.path().to_path_buf(), &settings_text(Path::new("/bin/f"), "", &text)).unwrap();
    let timer: Arc<dyn Timer> = Arc::new(TestClock::at(0));
    let direct =
        Arc::new(Privileged::Direct(Direct::with(parent.path(), Path::new("/bin/f"), Some(cgroups.path()), Arc::clone(&timer)).unwrap()));
    let error = Shards::new(&settings, direct, timer).unwrap_err().to_string();
    assert!(error.contains("cgroup.subtree_control") && error.contains("pids"), "{error}");
}

/// U7b: no `shards.cgroupRoot` gives one `warn` at the start (the twin: with a cgroup root, none).
#[tokio::test]
async fn u7b_no_cgroup_root_warns_once() {
    let capture = ferrobase_testlog::Capturing::start();
    let _world = World::start(Setup::new(Mode::Direct, Some(&living()))).await;
    assert_eq!(capture.named("cgroups_off").len(), 1);
    let capture = ferrobase_testlog::Capturing::start();
    let cgroups = fake_cgroup_root("cpu memory pids");
    let _world = World::start(Setup { cgroup_root: Some(cgroups.path()), ..Setup::new(Mode::Direct, Some(&living())) }).await;
    assert!(capture.named("cgroups_off").is_empty());
}

/// Fix round 1 of g105: with no `shards.cap`, the cap is the largest that fits, and the start logs it once at `info`
/// (90% of a `shards.memoryMb` of 8192 MiB holds 16 orgs of 440 MiB). The twin: a cap that is given logs no such line.
#[tokio::test]
async fn a_derived_cap_is_logged_once_at_the_start() {
    let start = |shards: &str| {
        let parent = private_dir();
        let text = format!(
            "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"/bin/f\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n[shards]\n{shards}"
        );
        let parsed = RouterSettings::parse(parent.path().to_path_buf(), &text);
        assert!(parsed.is_ok(), "the router starts with [shards] {shards:?}: {parsed:?}");
        let settings = parsed.unwrap();
        let timer: Arc<dyn Timer> = Arc::new(TestClock::at(0));
        let direct = Arc::new(Privileged::Direct(Direct::with(parent.path(), Path::new("/bin/f"), None, Arc::clone(&timer)).unwrap()));
        let shards = Shards::new(&settings, direct, timer).unwrap();
        (parent, settings, shards)
    };
    let capture = ferrobase_testlog::Capturing::start();
    let (_parent, settings, _shards) = start("memoryMb = 8192\n");
    assert_eq!(settings.shards.cap, 16);
    let derived = capture.named("shards_cap_derived");
    assert_eq!(derived.len(), 1, "one line at the start: {:?}", capture.all());
    assert_eq!(derived[0].level, tracing::Level::INFO);
    assert_eq!(derived[0].fields.get("cap").map(String::as_str), Some("16"), "{:?}", derived[0]);
    let capture = ferrobase_testlog::Capturing::start();
    let (_parent, _settings, _shards) = start("cap = 3\nmemoryMb = 8192\n");
    assert!(capture.named("shards_cap_derived").is_empty(), "a given cap is not derived");
}

// ---------------------------------------------------------------------------------------------------------------------
// U10 slots, U11 the uid of the form.

/// U10: the slot to uid math (no root).
#[test]
fn u10_slot_to_uid() {
    let ids = helper_ids();
    assert_eq!(Slot(0).uid(&ids), Ok(UID_BASE));
    assert_eq!(Slot(UID_RANGE - 1).uid(&ids), Ok(UID_BASE + UID_RANGE - 1));
    assert_eq!(Slot(UID_RANGE).uid(&ids), Err(PrivError::Code(Code::BadUid)), "uidRange is out");
    assert_eq!(Slot(0).uid(&direct_ids()), Err(PrivError::Code(Code::BadUid)), "Direct mode has no slot");
}

/// U10: the lowest free slot; a slot whose child ended is not free before each of its directories went back; a full
/// range gives no slot; a resting slot is skipped until its time.
#[test]
fn u10_the_lowest_free_slot() {
    let mut slots = Slots::new(3);
    assert_eq!(slots.take(0), Some(Slot(0)));
    assert_eq!(slots.take(0), Some(Slot(1)));
    slots.lend(Slot(0));
    slots.lend(Slot(0));
    slots.ended(Slot(0));
    assert!(!slots.is_free(Slot(0)), "two directories are not back");
    slots.returned(Slot(0));
    assert!(!slots.is_free(Slot(0)), "one directory is not back");
    assert_eq!(slots.take(0), Some(Slot(2)), "slot 0 is still taken");
    assert_eq!(slots.take(0), None, "a full range");
    slots.returned(Slot(0));
    assert!(slots.is_free(Slot(0)));
    assert_eq!(slots.take(0), Some(Slot(0)), "the lowest free slot again");
    slots.ended(Slot(1));
    slots.rest(Slot(1), 100);
    assert_eq!(slots.take(99), None, "slot 1 rests");
    assert_eq!(slots.take(100), Some(Slot(1)), "the rest ended");
}

/// U10: in `Helper` mode a full range is a start error of the shard; a shard that ended and whose directories went back
/// frees its slot for the next start.
#[tokio::test]
async fn u10_a_full_range_is_a_start_error() {
    let mut world = World::start(Setup { shards: "uidRange = 1", ..Setup::new(Mode::Helper, Some(&living())) }).await;
    let first = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    assert_eq!(first.slot, Some(Slot(0)));
    let error = world.shards.start(&key("/srv/apps/two"), 1).await.unwrap_err();
    assert!(matches!(error, SuperviseError::NoSlot), "{error}");
    kill(first.pid);
    world.exit().await;
    let next = world.shards.start(&key("/srv/apps/two"), 1).await.unwrap();
    assert_eq!(next.slot, Some(Slot(0)), "the slot is free after the exit and the give-back");
    world.shards.stop_all(STOP_GRACE).await;
}

/// The carried item of Task 3b: the helper calls a slot `busy` that the router thinks free (a quarantined slot). The
/// start gives the directories back, rests the slot, and takes the next one; when no other slot is free the start
/// fails at once, and the rested slot is not tried again before its rest ends (no loop that does not end).
#[tokio::test]
async fn u10_a_busy_slot_rests_and_the_start_takes_another() {
    let world = World::start(Setup { shards: "uidRange = 2", ..Setup::new(Mode::Helper, Some(&living())) }).await;
    std::fs::create_dir_all(world.path("orgs/a/tmp")).unwrap();
    let build = SpawnForm::Build {
        slug: "a".into(),
        n: 1,
        slot: Some(0),
        app: PathBuf::from("/srv/apps/one"),
        set: Default::default(),
        memory_mb: 512,
        seconds: 60,
        limits: None,
        binary: None,
    };
    let _held = world.privileged.spawn(build).await.unwrap();
    let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    assert_eq!(handle.slot, Some(Slot(1)), "slot 0 is busy in the helper: the start took slot 1");
    let sent = world.shards.sent_forms().iter().map(SpawnForm::slot).collect::<Vec<_>>();
    assert_eq!(sent, vec![Some(0), Some(1)], "one try of slot 0, then slot 1");
    let error = world.shards.start(&key("/srv/apps/two"), 1).await.unwrap_err();
    assert!(matches!(error, SuperviseError::NoSlot), "{error}");
    assert_eq!(world.shards.sent_forms().len(), 2, "slot 0 rests: no spawn was sent");
    world.clock.advance(BUSY_REST);
    let error = world.shards.start(&key("/srv/apps/two"), 1).await.unwrap_err();
    assert!(matches!(error, SuperviseError::NoSlot), "{error}");
    assert_eq!(world.shards.sent_forms().len(), 3, "after the rest, one more try of slot 0");
    assert!(!world.path("shards").join(format!("shard-{}-1", key("/srv/apps/two").hex12())).exists());
    kill(handle.pid);
}

/// Ruling R-4-1 in one mode: a real shard killed with SIGKILL leaves its sockets; after its exit its generation
/// directory and its pid file are gone, and (in `Helper` mode) its slot is free for the next start.
async fn a_killed_shard_leaves_no_run_dir(mode: Mode) {
    let mut world = World::start(Setup { shards: "uidRange = 1", ..Setup::new(mode, None) }).await;
    let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    let (run, pid_file, dirs) = world.shard_paths(&handle);
    assert!(handle.config.exists(), "the shard bound its sockets");
    kill(handle.pid);
    let exit = world.exit().await;
    assert_eq!(exit.signal, Some(9));
    assert!(!run.exists(), "{mode:?}: the generation directory is gone");
    assert!(!pid_file.exists(), "{mode:?}: the pid file is gone");
    assert!(!dirs.exists(), "{mode:?}: shards/<name> is gone");
    world.clock.advance(BACK_OFF_FIRST);
    let next = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    if mode == Mode::Helper {
        assert_eq!(next.slot, Some(Slot(0)), "the slot is free again");
    }
    world.shards.stop_all(STOP_GRACE).await;
}

/// Ruling R-4-1 in `Direct` mode.
#[tokio::test]
async fn a_killed_shard_leaves_no_run_dir_direct() {
    a_killed_shard_leaves_no_run_dir(Mode::Direct).await;
}

/// Ruling R-4-1 in `Helper` mode.
#[tokio::test]
async fn a_killed_shard_leaves_no_run_dir_helper() {
    a_killed_shard_leaves_no_run_dir(Mode::Helper).await;
}

/// Ruling R-4-1 (the twin): a stray entry that is not a socket (a hard-linked file) in the generation directory still
/// makes the give refuse it, so the directory stays and the slot stays taken.
#[tokio::test]
async fn a_stray_file_in_the_run_dir_keeps_the_slot() {
    let capture = ferrobase_testlog::Capturing::start();
    let mut world = World::start(Setup { shards: "uidRange = 1", ..Setup::new(Mode::Helper, Some(&living())) }).await;
    let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    let (run, _, _) = world.shard_paths(&handle);
    std::fs::write(run.join("stray"), "x").unwrap();
    std::fs::hard_link(run.join("stray"), run.join("stray-2")).unwrap();
    kill(handle.pid);
    world.exit().await;
    assert!(run.join("stray").exists(), "the give refused the directory");
    assert_eq!(capture.named("the socket directory of an ended shard cannot be given back; the slot stays taken").len(), 1);
    world.clock.advance(BACK_OFF_FIRST);
    let error = world.shards.start(&key("/srv/apps/two"), 1).await.unwrap_err();
    assert!(matches!(error, SuperviseError::NoSlot), "{error}");
}

/// The give of `RunDir` to the router removes the sockets below it and refuses a fifo (no root: the test's uid).
#[test]
fn the_give_of_a_run_dir_removes_sockets_only() {
    use std::os::fd::OwnedFd;
    let parent = private_dir();
    let root = parent.path().join("root");
    let generation = root.join("run").join(LEFTOVER).join("5");
    std::fs::create_dir_all(&generation).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(generation.join("config.sock")).unwrap();
    std::fs::write(generation.join("data"), "x").unwrap();
    let open = || OwnedFd::from(std::fs::File::open(&root).unwrap());
    let target = GiveTarget::RunDir(LEFTOVER.into(), 5);
    let plan = give(&open(), &target, Owner::Router, &direct_ids()).unwrap();
    assert_eq!(plan.entries, 1, "the socket is gone and the file stays");
    assert!(!generation.join("config.sock").exists());
    assert!(generation.join("data").exists());
    nix::unistd::mkfifo(&generation.join("fifo"), nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    assert_eq!(give(&open(), &target, Owner::Router, &direct_ids()), Err(PrivError::Code(Code::BadPath)), "a fifo still refuses");
}

/// The root-run fix (RU4 gave one `io`): a slot uid that removes an entry of its own tree between the walk's read of
/// it and its change (the `rm d` of the RU4 swapper) makes the change fail with ENOENT; that is `bad_path` (the tree
/// changed), not `io`. The seam removes the link `l` just before its change. The twin: with no race the give passes.
#[test]
fn an_entry_that_goes_before_its_change_is_bad_path() {
    use std::os::fd::OwnedFd;

    use ferrobase_router::uids::give_racing;
    let parent = private_dir();
    let root = parent.path().join("root");
    let data = root.join("orgs/a/data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("x"), "x").unwrap();
    let open = || OwnedFd::from(std::fs::File::open(&root).unwrap());
    let target = GiveTarget::Org("a".into());
    std::os::unix::fs::symlink("x", data.join("l")).unwrap();
    let plan = give_racing(&open(), &target, Owner::Router, &direct_ids(), None, &mut |_| {}).unwrap();
    assert_eq!(plan.entries, 3, "the twin: data, x and l");
    let link = data.join("l");
    let mut remove = |name: &std::ffi::OsStr| {
        if name == "l" {
            std::fs::remove_file(&link).unwrap();
        }
    };
    let raced = give_racing(&open(), &target, Owner::Router, &direct_ids(), None, &mut remove);
    assert_eq!(raced, Err(PrivError::Code(Code::BadPath)), "an entry that went before its change");
}

/// The twin of RU4 with no root: gives in `Direct` mode (the test's uid) while a child of the same uid swaps `data/d`
/// for a link to another org's data and back, again and again. Each give is `given` or `bad_path` (never `io`), and no
/// entry of the other org changes. The counts go to stdout (`--nocapture`) for a stress run.
#[test]
fn a_give_during_a_swap_by_the_same_uid_is_given_or_bad_path() {
    use std::os::{fd::OwnedFd, unix::fs::MetadataExt as _};
    let ctime = |path: &Path| {
        let meta = std::fs::symlink_metadata(path).unwrap();
        (meta.ctime(), meta.ctime_nsec())
    };
    let parent = private_dir();
    let root = parent.path().join("root");
    let org = root.join("orgs/a/data");
    let other = root.join("orgs/b/data");
    std::fs::create_dir_all(org.join("d")).unwrap();
    std::fs::write(org.join("d/x"), "x").unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("y"), "y").unwrap();
    let before = ctime(&other.join("y"));
    let script = format!("cd {} || exit 1; while :; do mv d d.real; ln -s {} d; rm d; mv d.real d; done", org.display(), other.display());
    let mut swapper = std::process::Command::new("/bin/sh").args(["-c", &script]).stdin(std::process::Stdio::null()).spawn().unwrap();
    let open = || OwnedFd::from(std::fs::File::open(&root).unwrap());
    let target = GiveTarget::Org("a".into());
    let mut counts = BTreeMap::<String, usize>::new();
    let mut unexpected = Vec::new();
    for _ in 0..2_000 {
        let kind = match give(&open(), &target, Owner::Router, &direct_ids()) {
            Ok(_) => "given".to_string(),
            Err(PrivError::Code(Code::BadPath)) => "bad_path".to_string(),
            Err(other) => {
                unexpected.push(format!("{other:?}"));
                "other".to_string()
            }
        };
        *counts.entry(kind).or_default() += 1;
    }
    let running = swapper.try_wait().unwrap().is_none();
    swapper.kill().unwrap();
    swapper.wait().unwrap();
    println!("the gives during the swap: {counts:?}");
    assert!(running, "the swapper ran through all the gives: {counts:?}");
    assert!(unexpected.is_empty(), "{counts:?}: {unexpected:?}");
    assert_eq!(ctime(&other.join("y")), before, "no entry of orgs/b changed");
}

/// Checklist C16: the longest socket path of a shard below the root must fit `sun_path`; a root that is too long is a
/// start error of `Shards` (the twin: a short root, as in each other test).
#[tokio::test]
async fn a_root_too_long_for_the_socket_paths_is_a_start_error() {
    let parent = private_dir();
    // `<root>/` and the rest: the root of `fits` bytes gives a longest path of exactly the limit.
    let fits = MAX_SOCKET_PATH - longest_socket_path(Path::new("")) - 1;
    let root = |length: usize| PathBuf::from(format!("/{}", "r".repeat(length - 1)));
    assert_eq!(longest_socket_path(&root(fits)), MAX_SOCKET_PATH);
    check_socket_paths(&root(fits)).unwrap();
    let error = check_socket_paths(&root(fits + 1)).unwrap_err().to_string();
    assert!(error.contains("too long"), "{error}");
    let text = settings_text(Path::new("/bin/f"), "", "");
    let settings = RouterSettings::parse(root(fits + 1), &text).unwrap();
    let timer: Arc<dyn Timer> = Arc::new(TestClock::at(0));
    let direct = Arc::new(Privileged::Direct(Direct::with(parent.path(), Path::new("/bin/f"), None, Arc::clone(&timer)).unwrap()));
    assert!(matches!(Shards::new(&settings, direct, timer), Err(SuperviseError::Settings(_))));
}

/// U11: the shard form that the start sends gives a `ChildSpec` with the slot's uid and gid and the supervisor flags in
/// `Helper` mode, and none in `Direct` mode.
#[tokio::test]
async fn u11_the_uid_of_the_shard_form() {
    let helper = World::start(Setup::new(Mode::Helper, Some(&living()))).await;
    let handle = helper.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    let layout = Layout { root: helper.root.clone(), ferrobase_bin: helper.bin.clone(), has_cgroup: false };
    let form = helper.shards.sent_forms()[0].clone();
    assert_eq!(form.slot(), handle.slot.map(|slot| slot.0));
    let spec = child_spec(&form, &layout, &helper_ids()).unwrap();
    let uid = UID_BASE + handle.slot.unwrap().0;
    assert_eq!(spec.uid, Some((uid, uid)));
    let args = args_of(&spec);
    assert!(args.contains(&"--supervisor-uid".to_string()) && args.contains(&"--supervisor-gid".to_string()), "{args:?}");
    kill(handle.pid);

    let direct = World::start(Setup::new(Mode::Direct, Some(&living()))).await;
    let handle = direct.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
    assert_eq!(handle.slot, None);
    let layout = Layout { root: direct.root.clone(), ferrobase_bin: direct.bin.clone(), has_cgroup: false };
    let form = direct.shards.sent_forms()[0].clone();
    assert_eq!(form.slot(), None);
    let spec = child_spec(&form, &layout, &direct_ids()).unwrap();
    assert_eq!(spec.uid, None);
    assert!(!args_of(&spec).contains(&"--supervisor-uid".to_string()));
    kill(handle.pid);
}

// ---------------------------------------------------------------------------------------------------------------------
// U12 the answers of a shard, U13 the open files, U14 the control op.

/// A fake shard in a private directory, and its client.
fn fake_shard() -> (tempfile::TempDir, FakeShard, ShardClient) {
    let dir = private_dir();
    let timer: Arc<dyn Timer> = Arc::new(TestClock::at(1_000_000));
    let fake = FakeShard::start(dir.path(), Arc::clone(&timer)).unwrap();
    let client = ShardClient::new(fake.config().to_path_buf(), timer);
    (dir, fake, client)
}

/// An open body of the org `org`.
fn open_body(org: &str) -> OpenBody {
    OpenBody {
        org: org.into(),
        app_dir: "/srv/apps/one".into(),
        data: format!("/srv/router/orgs/{org}/data").into(),
        prebuilt: "/srv/router/builds/x".into(),
        set: Default::default(),
        env_file: format!("/srv/router/orgs/{org}/runtime/operator.env").into(),
    }
}

/// U12: an answer of a shard over 1 MiB is an error; at the limit it is read (and is then not a report).
#[tokio::test]
async fn u12_an_answer_over_1_mib_is_an_error() {
    let (_dir, fake, client) = fake_shard();
    client.stats().await.unwrap();
    fake.state().answer_bytes = Some(MAX_ANSWER + 1);
    assert_eq!(client.stats().await.unwrap_err(), ShardRefusal::TooLarge);
    fake.state().answer_bytes = Some(MAX_ANSWER);
    assert!(matches!(client.stats().await.unwrap_err(), ShardRefusal::BadAnswer(_)), "at the limit the answer is read");
}

/// U12 (C1, checklist 18): `GET /shard/orgs` keeps only the orgs that the router has this shard hold: a text that is
/// not an org name and a valid name of another org are each ignored with one log line (the twin: a known org stays).
#[tokio::test]
async fn u12_an_unknown_org_in_orgs_is_ignored_with_one_line() {
    let capture = ferrobase_testlog::Capturing::start();
    let (_dir, fake, client) = fake_shard();
    client.open(&open_body("a")).await.unwrap();
    let report = |org: &str| OrgReport {
        org: org.into(),
        state: OrgState::Open,
        requests: 0,
        request_nanos: 0,
        sockets: 0,
        listener_conns: 0,
        last_activity_ms: 0,
        kept_runtimes: 0,
        memory_mb: 0,
    };
    fake.state().extra_reports = vec![report("Not An Org"), report("b")];
    let answer = client.orgs(|org| org == "a").await.unwrap();
    let names: Vec<&str> = answer.orgs.iter().map(|report| report.org.as_str()).collect();
    assert_eq!(names, ["a"], "only the org that the router has the shard hold stays");
    let lines = capture.named("a shard reports an org that the router does not know; the report is ignored");
    let logged: Vec<Option<&str>> = lines.iter().map(|line| line.field("org")).collect();
    assert_eq!(logged, [Some("<not an org name>"), Some("b")], "one line for each ignored report");
    let all = client.orgs(|_| true).await.unwrap();
    let names: Vec<&str> = all.orgs.iter().map(|report| report.org.as_str()).collect();
    assert_eq!(names, ["a", "Not An Org", "b"], "the twin: a caller that knows each name keeps each report");
    assert_eq!(keep_known(all, |org| org == "b").orgs.len(), 1);
}

/// U13 (checklist 42): a `RLIMIT_NOFILE` below 3 for each permitted connection gives one `warn` (the twin: at the
/// need, none). The permitted connections are the connections of the front (`router.http.maxConnections`) and the
/// pooled connections to the shards (`shards.max` × `shards.poolPerShard`).
#[test]
fn u13_a_low_nofile_limit_warns_once() {
    let text = "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"/bin/f\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\
maxConnections = 20\nmaxConnectionsPerAddress = 5\n\n[shards]\ncap = 3\nmax = 4\npoolPerShard = 10\n";
    let settings = RouterSettings::parse(PathBuf::from("/srv/router"), text).unwrap();
    // (20 + 4 × 10) × 3 = 180.
    let (captured, low) = ferrobase_testlog::capture(|| check_nofile(179, &settings));
    assert!(low);
    assert_eq!(captured.events_named("nofile_low").len(), 1);
    let (captured, low) = ferrobase_testlog::capture(|| check_nofile(180, &settings));
    assert!(!low, "the twin: exactly at the budget");
    assert!(captured.events_named("nofile_low").is_empty());
    let defaults =
        RouterSettings::parse(PathBuf::from("/srv/router"), &settings_text(Path::new("/bin/f"), "", "max = 4\npoolPerShard = 10")).unwrap();
    // The default cap of the front: (10 000 + 40) × 3.
    assert!(ferrobase_testlog::capture(|| check_nofile(30_119, &defaults)).1);
    assert!(!ferrobase_testlog::capture(|| check_nofile(30_120, &defaults)).1);
}

/// The `LimitNOFILE=` value of the unit text `unit`: the last such line, as systemd takes it.
fn limit_nofile(unit: &str) -> Option<u64> {
    unit.lines().filter_map(|line| line.trim().strip_prefix("LimitNOFILE=")).next_back().and_then(|value| value.trim().parse().ok())
}

/// The part of `text` from the first line that holds `from` to the next line that starts with `to`.
fn section<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let start = text.find(from).unwrap_or_else(|| panic!("no {from:?}"));
    let rest = &text[start..];
    let end = rest.find(&format!("\n{to}")).unwrap_or(rest.len());
    &rest[..end]
}

/// U13b (the root run of the cgroup check, the coordinator's ruling): the router unit of the README, and the one of
/// `tests/root-cgroup-check.sh`, give a `LimitNOFILE` that covers the need of the default caps, as `check_nofile`
/// (the start check of U13) computes it. Under the default of systemd (1024 soft) the router logs `nofile_low`.
#[test]
fn u13b_the_router_units_give_room_for_the_default_caps() {
    let defaults = RouterSettings::parse(PathBuf::from("/srv/router"), &settings_text(Path::new("/bin/f"), "", "")).unwrap();
    assert!(ferrobase_testlog::capture(|| check_nofile(1024, &defaults)).1, "the default of systemd is low");
    let readme = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md")).unwrap();
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/root-cgroup-check.sh")).unwrap();
    let units = [
        ("the README", section(&readme, "# /etc/systemd/system/ferrobase-router.service", "```")),
        ("the cgroup check script", section(&script, "router_unit_text() {", "EOF")),
    ];
    for (place, unit) in units {
        assert!(unit.contains("ExecStart=") && unit.contains(" serve --root "), "{place}: the router unit: {unit}");
        let limit = limit_nofile(unit);
        assert!(limit.is_some(), "{place}: the router unit has no LimitNOFILE: {unit}");
        let (captured, low) = ferrobase_testlog::capture(|| check_nofile(limit.unwrap_or_default(), &defaults));
        assert!(!low, "{place}: LimitNOFILE={limit:?} is low ({} nofile_low lines)", captured.events_named("nofile_low").len());
    }
}

/// U14: `control` sends a `ControlBody` to `POST /org/control` and gives its answer; a refusal comes back with its
/// code; `Debug` of the answer hides its values.
#[tokio::test]
async fn u14_control_reaches_post_org_control() {
    let (_dir, fake, client) = fake_shard();
    client.open(&open_body("a")).await.unwrap();
    fake.state().control_answer = json!({"token": "secret-token-14", "link": "https://a.example.test/reset"});
    let answer = client.control("a", "user.password_reset_link", json!({"user": "u1"})).await.unwrap();
    assert_eq!(answer.0["token"], "secret-token-14");
    assert!(!format!("{answer:?}").contains("secret-token-14"));
    let controls = fake.state().controls.clone();
    assert_eq!(controls.len(), 1);
    assert_eq!(
        (controls[0].org.as_str(), controls[0].op.as_str(), &controls[0].args),
        ("a", "user.password_reset_link", &json!({"user": "u1"}))
    );
    let refused = client.control("a", "user.delete", json!({})).await.unwrap_err();
    assert_eq!(refused.code(), Some("op_not_allowed"));
    assert!(matches!(refused, ShardRefusal::Refused { status: 403, .. }));
    let refused = client.control("b", "backup.list", json!({})).await.unwrap_err();
    assert_eq!(refused.code(), Some("unknown_org"));
}

/// The other calls of the client against a `FakeShard`: read-only, snapshot, events and close.
#[tokio::test]
async fn the_other_calls_of_the_client() {
    let (dir, fake, client) = fake_shard();
    client.open(&open_body("a")).await.unwrap();
    assert_eq!(client.read_only("a", true).await.unwrap(), Some(42));
    assert_eq!(client.read_only("a", false).await.unwrap(), None);
    // The fake checks the directory of a snapshot as the shard does: an empty 0700 directory; another is refused.
    assert_eq!(client.snapshot("a", Path::new("/srv/x")).await.unwrap_err().code(), Some("invalid_request"));
    let snap = dir.path().join("snap");
    std::fs::create_dir(&snap).unwrap();
    std::fs::set_permissions(&snap, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(client.snapshot("a", &snap).await.unwrap().files, ["data.sqlite"]);
    assert_eq!(std::fs::read(snap.join("data.sqlite")).unwrap(), ferrobase_router::test_support::FAKE_SNAPSHOT);
    // `GET /org/events` is a long poll: the fake answers when the queue of the org has an event.
    let claim = ferrobase_shard_protocol::OrgEvent::Claim { kind: "hostname".into(), value: "shop.example".into() };
    fake.push_events("a", vec![claim.clone()]);
    assert_eq!(client.events("a").await.unwrap().events, [claim]);
    client.close("a", Duration::from_secs(10)).await.unwrap();
    assert_eq!(fake.state().closes[0].drain_ms, Some(10_000));
    assert_eq!(client.close("a", Duration::from_secs(10)).await.unwrap_err().code(), Some("not_open"));
}

/// A call to a socket that no shard serves is `Unreachable`.
#[tokio::test]
async fn a_call_with_no_shard_is_unreachable() {
    let dir = private_dir();
    let client = ShardClient::new(dir.path().join("config.sock"), Arc::new(TestClock::at(0)));
    assert!(matches!(client.stats().await.unwrap_err(), ShardRefusal::Unreachable(_)));
    let _ = Sig::Term;
}

/// U15 (D3, ruling 57, checklist 76): the end of the runtime with the router objects (a test that ends before
/// `stop_all`, or a router that ends with no stop) kills each live shard, in both modes: the task of the child owns it.
/// The `Shards` and the `Privileged` drop first, while the runtime runs; the fake shard would live for 300 s.
#[test]
fn u15_the_end_of_the_runtime_kills_a_live_shard() {
    for mode in [Mode::Direct, Mode::Helper] {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let body = living();
        let pid = runtime.block_on(async {
            let world = World::start(Setup::new(mode, Some(&body))).await;
            let handle = world.shards.start(&key("/srv/apps/one"), 1).await.unwrap();
            handle.pid
        });
        drop(runtime);
        #[cfg(target_os = "linux")]
        crate::common::assert_killed(pid);
        wait_child_gone(pid);
    }
}
