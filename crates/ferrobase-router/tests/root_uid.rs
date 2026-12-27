//! The tests that need root (plan 9-2, Global Constraints, "Tests that need root"). Each test of this file has
//! `#[ignore = "needs root: see the header of tests/root_uid.rs"]`: an agent never runs them with sudo, and CI does not
//! run ignored tests. Each has a twin of its logic that runs without root in another file.
//!
//! The owner runs them on brokkr with these two commands:
//!
//! ```sh
//! /Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-shards-9-3 -- env CARGO_BUILD_JOBS=16 sh -c 'cargo build -p ferrobase --features test-support && cargo test -p ferrobase-router --test integration --no-run 2>&1 | tee /dev/stderr | sed -n "s|.*Executable tests/main.rs (\(.*\))|\1|p" > target/router-root-tests.path'
//! ssh -t nas@brokkr 'cd /srv/ferrobase/wt/ferrobase-shards-9-3 && sudo "$(cat target/router-root-tests.path)" --ignored root_uid::'
//! ```
//!
//! One test only (for example RU9 of plan 9-3): the same first command, then
//! `ssh -t nas@brokkr 'cd /srv/ferrobase/wt/ferrobase-shards-9-3 && sudo "$(cat target/router-root-tests.path)" --ignored --exact root_uid::ru9_helper_refuses_a_bad_binary_as_root'`.
//! RU9 puts its root below the exec-permitted directory of the shared copies, because its binaries of `bin/` run.
//!
//! A login as root runs them the same way, with no `sudo`: the tests need no `SUDO_*` variable, `HOME` or cwd (each
//! child starts in `/`). The root of each test is below `/run` (short socket paths). The binaries are shared copies
//! (`tests/common/root_bins.rs`) in `ferrobase-router-root-bins/` below the first of `/run`, `/srv`, `/var/lib`, `/opt`
//! and `/usr/local/lib` that is of root, permits exec and has room for them (`/run` is `noexec` on brokkr). The copies
//! stay between runs; delete that directory to free their space. A child that fails shows its stderr in the panic; RU2
//! and RU3 also show the logs of their fake shards.
//!
//! The tests come with the tasks that need them (RU1-RU6, RH1-RH5). Their client child is the harness of
//! `tests/root_harness.rs`, which the filter `root_uid::` does not run.
use std::{
    collections::BTreeMap,
    os::unix::{
        fs::{MetadataExt as _, PermissionsExt as _},
        process::CommandExt as _,
    },
    path::{Path, PathBuf},
    sync::Arc,
};

use ferrobase_router::{
    admin::{self, ADMIN_SOCKET, Admin, NoAdminHooks},
    binaries::BinaryHash,
    cgroup::Limits,
    child::RunEvent,
    forms::SpawnForm,
    helper::{self, HelperArgs, HelperConfig},
    root::Root,
    settings::{PrivMode, RouterSettings},
    store::Store,
    uids::{GiveTarget, Owner},
};
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::SystemTimer,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _},
    net::UnixStream,
    sync::broadcast,
};

use crate::{
    common::{MINIMAL, copy_bin, fake_bin, ferrobase_bin, private_dir, private_dir_in, root_bins},
    helper::{Conn, code},
    rollout::{put_binary, staged},
    root_harness::{
        FAKE_SHARD_ENV, FAKE_SHARD_TEST, HarnessChild, LIFECYCLE_ENV, LIFECYCLE_TEST, PROXY_ENV, PROXY_READY, PROXY_TEST, SHARDS_ENV,
        SHARDS_TEST,
    },
};

/// The uid that the router of RU5 compares its peers with: no passwd entry is needed.
const ROUTER_UID: u32 = 3_999_000;

/// A uid of the range of the shards of RU5, and the first uid of the range of the helper of RH1-RH4 and RU6 (slot 0).
const RANGE_UID: u32 = 3_999_100;

/// The router's gid of RH1-RH4 and RU6: no group entry is needed, and the helper checks that it has no member.
const ROUTER_GID: u32 = 3_999_001;

/// The count of uids of the range of the helper of RH1-RH4 and RU6.
const RANGE_COUNT: u32 = 8;

/// The shard name of RH1, RH4 and RU6.
const SHARD: &str = "shard-0123456789ab-1";

/// The generation of the shard of RH1, RH4 and RU6.
const GENERATION: u64 = 1;

/// Runs `ferrobase-router --root <root> org list` as a child with the uid and gid `uid` (`None`: as the test, root).
async fn list_as(root: &Path, uid: Option<u32>) -> std::process::Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"));
    command.arg("--root").arg(root).args(["org", "list"]);
    if let Some(uid) = uid {
        command.uid(uid).gid(uid);
    }
    let output = tokio::process::Command::from(command).kill_on_drop(true).output();
    tokio::time::timeout(HANG_GUARD, output).await.expect("the CLI ended").unwrap()
}

/// RU5 (checklist 24 and 54; the twin is A2 of `tests/admin.rs`): a child with a uid of the shard range is refused by
/// `admin.sock` (the router closes the connection with no answer); root and the router's own uid are accepted. The
/// test opens the directories and the socket to each uid, so that the connect of the range uid reaches the peer check
/// and is not stopped by a mode.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn ru5_admin_sock_refuses_a_range_uid() {
    assert_eq!(nix::unistd::geteuid().as_raw(), 0, "RU5 runs as root");
    let parent = private_dir();
    let root_path = parent.path().join("root");
    std::fs::create_dir(&root_path).unwrap();
    std::fs::set_permissions(&root_path, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root_path.join("router.toml"), MINIMAL).unwrap();
    std::fs::set_permissions(root_path.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
    let root = Root::check(&root_path, PrivMode::Direct).unwrap();
    let store = Store::open(&root).unwrap();
    let settings = RouterSettings::load(root.path()).unwrap();
    let admin = Admin::start(store, &settings, Arc::new(NoAdminHooks), Arc::new(SystemTimer)).await.unwrap();
    let listener = admin::bind(&root).unwrap();
    for dir in [parent.path(), root.path(), &root.path().join("control")] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o711)).unwrap();
    }
    std::fs::set_permissions(root.path().join(ADMIN_SOCKET), std::fs::Permissions::from_mode(0o666)).unwrap();
    let server = ferrobase_spawn::spawn(admin::serve_as(listener, Arc::new(admin), ROUTER_UID));

    let range = list_as(root.path(), Some(RANGE_UID)).await;
    assert!(!range.status.success() && range.stdout.is_empty(), "{range:?}");
    assert!(String::from_utf8_lossy(&range.stderr).contains("closed"), "{range:?}");
    for uid in [None, Some(ROUTER_UID)] {
        let accepted = list_as(root.path(), uid).await;
        assert!(accepted.status.success(), "{uid:?}: {accepted:?}");
    }
    server.abort();
}

// ---------------------------------------------------------------------------------------------------------------------
// The root helper (Task 3b: RH1-RH4) and the sockets of a shard with a slot uid (RU6).

/// A root test's world: a private directory below `/run` for the root, a private directory below the base of the
/// binaries for small files (each parent of the root and of the binary is of root and not writable by others, as the
/// start checks of the helper need), the shared copy of `ferrobase`, and a real helper as root in this process, on a
/// test clock.
struct RootHelper {
    parent: tempfile::TempDir,
    root: PathBuf,
    events: broadcast::Receiver<RunEvent>,
    task: tokio::task::JoinHandle<Result<(), helper::HelperError>>,
    proxies: Vec<HarnessChild>,
    cgroup: PathBuf,
    /// The `ferrobase` binary of the helper.
    bin: PathBuf,
    /// The private directory of the test below the base of the binaries (`bin/` and the logs of the fake shards).
    bin_parent: tempfile::TempDir,
    /// The clock of the helper: it moves only when a test moves it (the rate windows of the helper are on it).
    clock: TestClock,
}

impl Drop for RootHelper {
    fn drop(&mut self) {
        self.task.abort();
        // The cgroups of the children, then the cgroup of the test: a cgroup that still holds a process stays (the
        // kill ends it soon; the owner can remove it).
        if let Ok(entries) = std::fs::read_dir(&self.cgroup) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    let _ = std::fs::write(entry.path().join("cgroup.kill"), "1");
                    let _ = std::fs::remove_dir(entry.path());
                }
            }
        }
        let _ = std::fs::remove_dir(&self.cgroup);
    }
}

/// A delegated cgroup of the test below `/sys/fs/cgroup` (ruling R-3b-1: the helper needs `--cgroup-root`), with the
/// controllers `cpu memory pids` for its children.
fn test_cgroup(parent: &Path) -> PathBuf {
    let name = parent.file_name().unwrap().to_string_lossy().into_owned();
    let cgroup = Path::new("/sys/fs/cgroup").join(format!("ferrobase-{name}"));
    std::fs::create_dir(&cgroup).unwrap();
    std::fs::write(cgroup.join("cgroup.subtree_control"), "+cpu +memory +pids").unwrap();
    cgroup
}

/// The base of the binaries of the root tests (`tests/common/root_bins.rs`): it must hold one shared copy of the
/// workspace's `ferrobase` and one of the test binary.
fn bin_base() -> PathBuf {
    let size = |path: &Path| std::fs::metadata(path).unwrap().len();
    root_bins::exec_base(size(&ferrobase_bin()) + size(&std::env::current_exe().unwrap()))
}

/// The limits of the children of the root tests.
fn limits() -> Option<Limits> {
    Some(Limits { memory_mb: 512, pids: 256, cpu: 100 })
}

impl RootHelper {
    /// Starts the helper with the shared copy of the workspace's `ferrobase` and waits until it serves.
    async fn start() -> RootHelper {
        RootHelper::start_with(|_, shared| root_bins::shared_copy(&ferrobase_bin(), shared, "ferrobase")).await
    }

    /// Starts the helper with the binary that `install` gives, and waits until it serves. `install` gets the directory
    /// of root `bin/` of the test (mode 0755, for small files) and the directory of the shared copies (for a large
    /// binary: [`root_bins::shared_copy`]).
    async fn start_with(install: impl FnOnce(&Path, &Path) -> PathBuf) -> RootHelper {
        RootHelper::start_in(Path::new("/run"), install).await
    }

    /// [`RootHelper::start_with`] with the root below `base` (RU9: `<root>/bin/` must permit exec, and `/run` is
    /// `noexec` on brokkr).
    async fn start_in(base: &Path, install: impl FnOnce(&Path, &Path) -> PathBuf) -> RootHelper {
        assert_eq!(nix::unistd::geteuid().as_raw(), 0, "the root tests run as root");
        let parent = private_dir_in(base);
        // The uids of the range and the router's uid go through this directory to the root.
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o711)).unwrap();
        // The binaries are not below `/run`: it is `noexec` on many hosts (brokkr), and then each spawn fails.
        let base = bin_base();
        let bin_parent = private_dir_in(&base);
        std::fs::set_permissions(bin_parent.path(), std::fs::Permissions::from_mode(0o711)).unwrap();
        let bin_dir = bin_parent.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bin = install(&bin_dir, &base.join(root_bins::SHARED_DIR));
        let root = parent.path().join("root");
        let cgroup = test_cgroup(parent.path());
        let args = HelperArgs {
            router_uid: ROUTER_UID,
            router_gid: ROUTER_GID,
            uid_base: RANGE_UID,
            uid_range: RANGE_COUNT,
            ferrobase_bin: bin.clone(),
            cgroup_root: Some(cgroup.clone()),
        };
        let config = HelperConfig::from_args(root.clone(), args);
        let mut events = config.events();
        let clock = TestClock::at(1_000_000);
        let task = ferrobase_spawn::spawn(helper::serve(config, Arc::new(clock.clone())));
        tokio::time::timeout(HANG_GUARD, async { while events.recv().await.unwrap() != RunEvent::Serving {} })
            .await
            .expect("the helper serves");
        RootHelper { parent, root, events, task, proxies: Vec::new(), cgroup, bin, bin_parent, clock }
    }

    /// A connection to `target` from a child with the uid `uid` and the gid `gid` (a proxy of bytes).
    async fn connect_as(&mut self, uid: u32, gid: u32, target: &Path) -> Conn {
        let dir = self.parent.path().join(format!("proxy-{}", self.proxies.len()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        chown(&dir, uid, gid);
        let listen = dir.join("proxy.sock");
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", PROXY_TEST, "--ignored", "--nocapture", "--test-threads", "1"])
            .env(PROXY_ENV, format!("{}\n{}", listen.display(), target.display()))
            .uid(uid)
            .gid(gid)
            .stdin(std::process::Stdio::null());
        let mut child = HarnessChild::spawn(command);
        assert_eq!(child.line("the proxy listens").await, PROXY_READY);
        self.proxies.push(child);
        Conn(UnixStream::connect(&listen).await.unwrap())
    }

    /// A connection to the helper from the router's uid.
    async fn router(&mut self) -> Conn {
        let socket = self.root.join(helper::HELPER_SOCKET);
        self.connect_as(ROUTER_UID, ROUTER_GID, &socket).await
    }

    /// A control connection with a live session, and the session id.
    async fn session(&mut self) -> (Conn, u64) {
        let mut conn = self.router().await;
        let answer = conn.ask(json!({"op": "hello"})).await;
        assert_eq!(answer["answer"], "hello", "{answer}");
        (conn, answer["session"].as_u64().unwrap())
    }

    /// Waits for the first event that `pick` takes.
    async fn event(&mut self, pick: impl Fn(&RunEvent) -> bool) -> RunEvent {
        tokio::time::timeout(HANG_GUARD, async {
            loop {
                let event = self.events.recv().await.unwrap();
                if pick(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("the event came")
    }

    /// Makes `path` below the root as a directory of the router's uid (the router makes these in production).
    fn router_dir(&self, path: &str) -> PathBuf {
        let dir = self.root.join(path);
        std::fs::create_dir_all(&dir).unwrap();
        let mut at = dir.as_path();
        while at != self.root {
            chown(at, ROUTER_UID, ROUTER_GID);
            std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o711)).unwrap();
            at = at.parent().unwrap();
        }
        dir
    }

    /// Makes `orgs/<slug>/` with `runtime/`, `tmp/` and `data/`, each 0700 of the router's uid, as `OrgFiles::write`
    /// makes them in production (`orgs/` is 0711), and gives the path of `runtime/`.
    fn org_dirs(&self, slug: &str) -> PathBuf {
        self.router_dir("orgs");
        let org = self.root.join("orgs").join(slug);
        for dir in [org.clone(), org.join("runtime"), org.join("tmp"), org.join("data")] {
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            chown(&dir, ROUTER_UID, ROUTER_GID);
        }
        org.join("runtime")
    }

    /// Makes the directories of the shard [`SHARD`] and gives them to `slot` (Task 4 does these steps in production);
    /// then spawns the shard on a child connection and waits for its ready line: the connection and the pid.
    async fn shard(&mut self, control: &mut Conn, session: u64, slot: u32) -> (Conn, u32) {
        self.router_dir(&format!("shards/{SHARD}/home"));
        self.router_dir(&format!("shards/{SHARD}/tmp"));
        self.router_dir(&format!("run/{SHARD}/{GENERATION}"));
        let target = GiveTarget::ShardDirs(SHARD.into());
        let given = control.ask(json!({"op": "give", "target": target, "to": Owner::Slot(slot)})).await;
        assert_eq!(given["answer"], "given", "{given}");
        let target = GiveTarget::RunDir(SHARD.into(), GENERATION);
        let given = control.ask(json!({"op": "give", "target": target, "to": Owner::Slot(slot)})).await;
        assert_eq!(given["answer"], "given", "{given}");
        let form = SpawnForm::Shard {
            name: SHARD.into(),
            generation: GENERATION,
            slot: Some(slot),
            set: BTreeMap::new(),
            sentry_dsn: None,
            limits: limits(),
            binary: None,
        };
        let mut conn = self.router().await;
        let spawned = conn.ask(json!({"op": "spawn", "session": session, "form": form})).await;
        assert_eq!(spawned["answer"], "spawned", "{spawned}");
        let pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
        loop {
            let frame = conn.recv().await;
            assert_ne!(frame["answer"], "exited", "the shard ended before its ready line: {frame}");
            let ready = frame["text"].as_str().and_then(|text| serde_json::from_str::<Value>(text).ok());
            if ready.is_some_and(|line| line["event"] == "ready") {
                return (conn, pid);
            }
        }
    }

    /// The path of a socket of the shard.
    fn shard_socket(&self, name: &str) -> PathBuf {
        self.root.join(format!("run/{SHARD}/{GENERATION}/{name}"))
    }
}

/// Changes the owner of `path` with no follow.
fn chown(path: &Path, uid: u32, gid: u32) {
    nix::unistd::fchownat(
        nix::fcntl::AT_FDCWD,
        path,
        Some(nix::unistd::Uid::from_raw(uid)),
        Some(nix::unistd::Gid::from_raw(gid)),
        nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
    )
    .unwrap();
}

/// The uid and gid of each entry below `dir` (with no follow), and of `dir`.
fn owners(dir: &Path) -> Vec<(PathBuf, u32, u32)> {
    let meta = std::fs::symlink_metadata(dir).unwrap();
    let mut out = vec![(dir.to_path_buf(), meta.uid(), meta.gid())];
    if meta.is_dir() {
        for entry in std::fs::read_dir(dir).unwrap() {
            out.extend(owners(&entry.unwrap().path()));
        }
    }
    out
}

/// The values of the line `name:` of `/proc/<pid>/status`.
fn status_line(pid: u32, name: &str) -> Vec<String> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let prefix = format!("{name}:");
    let line = status.lines().find_map(|line| line.strip_prefix(prefix.as_str())).unwrap();
    line.split_whitespace().map(str::to_string).collect()
}

/// RH1 (the twins: H6 and H5 with the test's uid): a real helper as root gives each entry of `orgs/a` to slot 2, with no
/// follow of a link; a shard spawned for slot 3 runs with that slot's uid and gid and no supplementary group.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn rh1_the_helper_gives_a_tree_and_starts_a_shard_with_the_slot_uid() {
    let mut world = RootHelper::start().await;
    let org = world.router_dir("orgs/a");
    std::fs::create_dir(org.join("data")).unwrap();
    std::fs::write(org.join("data/x"), "x").unwrap();
    std::os::unix::fs::symlink("/etc/hostname", org.join("data/link")).unwrap();
    for (path, _, _) in owners(&org) {
        chown(&path, ROUTER_UID, ROUTER_GID);
    }
    let (mut control, session) = world.session().await;
    let given = control.ask(json!({"op": "give", "target": GiveTarget::Org("a".into()), "to": Owner::Slot(2)})).await;
    assert_eq!(given["answer"], "given", "{given}");
    let slot = RANGE_UID + 2;
    let found = owners(&org);
    assert_eq!(found.len(), 4);
    for (path, uid, gid) in found {
        assert_eq!((uid, gid), (slot, slot), "{}", path.display());
    }
    assert_eq!(std::fs::metadata("/etc/hostname").unwrap().uid(), 0, "the target of the link keeps its owner");

    let (_shard, pid) = world.shard(&mut control, session, 3).await;
    let uid = (RANGE_UID + 3).to_string();
    assert_eq!(status_line(pid, "Uid"), vec![uid.clone(); 4]);
    assert_eq!(status_line(pid, "Gid"), vec![uid; 4]);
    assert_eq!(status_line(pid, "Groups"), Vec::<String>::new(), "no supplementary group");
}

/// RH2 (the twin: H4): a client with a uid of the range and a client of root are closed at accept; the router's uid is
/// served.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn rh2_the_helper_serves_only_the_routers_uid() {
    let mut world = RootHelper::start().await;
    let socket = world.root.join(helper::HELPER_SOCKET);
    // The helper closes these at accept, so the write of the `hello` may come after the close (EPIPE).
    let mut range = world.connect_as(RANGE_UID + 1, RANGE_UID + 1, &socket).await;
    range.send_or_closed(&json!({"op": "hello"})).await;
    assert!(range.closed().await, "a uid of the range is closed");
    let mut root = Conn(UnixStream::connect(&socket).await.unwrap());
    root.send_or_closed(&json!({"op": "hello"})).await;
    assert!(root.closed().await, "root is closed");
    let (_router, session) = world.session().await;
    assert!(session > 0, "the router's uid is served");
}

/// RH3 (the twin: H6, an owner check): `orgs/<slug>` of uid 0 (not the router's, not of the range) is `bad_path` and
/// keeps its owner; an org of the router's uid is given.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn rh3_an_org_of_root_is_bad_path() {
    let mut world = RootHelper::start().await;
    world.router_dir("orgs/a");
    let of_root = world.root.join("orgs/b");
    std::fs::create_dir(&of_root).unwrap();
    let (mut control, _) = world.session().await;
    let refused = control.ask(json!({"op": "give", "target": GiveTarget::Org("b".into()), "to": "router"})).await;
    assert_eq!(code(&refused), "bad_path");
    assert_eq!(std::fs::metadata(&of_root).unwrap().uid(), 0);
    let given = control.ask(json!({"op": "give", "target": GiveTarget::Org("a".into()), "to": Owner::Slot(1)})).await;
    assert_eq!(given["answer"], "given", "{given}");
}

/// RH6 (Task 2 of plan 9-3; the twin: P1 of `tests/helper.rs`, and each `RootHelper::start`): a real helper as root
/// whose `--root` is below a symbolic link (`<parent>/via` is a link to `<parent>`) does not start, and its error names
/// the link. Each other root test is the twin: its root has no link, and the helper binds `helper.sock` through the
/// descriptor of `helper/`.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn rh6_a_root_below_a_link_is_refused_with_the_name_of_the_link() {
    assert_eq!(nix::unistd::geteuid().as_raw(), 0, "the root tests run as root");
    let parent = private_dir_in(Path::new("/run"));
    std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o711)).unwrap();
    let via = parent.path().join("via");
    std::os::unix::fs::symlink(parent.path(), &via).unwrap();
    let bin = root_bins::shared_copy(&ferrobase_bin(), &bin_base().join(root_bins::SHARED_DIR), "ferrobase");
    let args = HelperArgs {
        router_uid: ROUTER_UID,
        router_gid: ROUTER_GID,
        uid_base: RANGE_UID,
        uid_range: RANGE_COUNT,
        ferrobase_bin: bin,
        cgroup_root: None,
    };
    let config = HelperConfig::from_args(via.join("root"), args);
    let served = tokio::time::timeout(HANG_GUARD, helper::serve(config, Arc::new(TestClock::at(0)))).await.expect("the start ends");
    let text = served.map_err(|error| error.to_string()).unwrap_err();
    assert!(text.contains(&via.display().to_string()), "{text}");
    assert!(!parent.path().join("root").exists(), "no root was made through the link");
}

/// RH4 (the twin: H8): a SIGKILL of the client that holds the session and one shard ends the shard (the test waits on
/// the helper's exit event), and the next `Hello` is answered after that exit.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn rh4_the_death_of_the_router_stops_its_shard() {
    let mut world = RootHelper::start().await;
    let (mut control, session) = world.session().await;
    let (_shard, pid) = world.shard(&mut control, session, 0).await;
    world.proxies[0].child.start_kill().unwrap();
    world.event(|event| *event == RunEvent::SessionEnded { session }).await;
    let mut next = world.router().await;
    next.send(&json!({"op": "hello"})).await;
    let first = tokio::select! {
        biased;
        event = world.event(|event| *event == RunEvent::Exited { pid }) => format!("{event:?}"),
        answer = next.recv() => format!("answer {answer}"),
    };
    assert_eq!(first, format!("{:?}", RunEvent::Exited { pid }), "the exit comes before the answer of the next Hello");
    assert_eq!(next.recv().await["answer"], "hello");
}

/// RH5 (fix 1 of the security review; the twins: H14 and `h14_only_a_uid_of_the_range_may_be_killed`): a shard of root
/// whose generation directory and `config.sock` were given to a uid of the range, with a pid file that names it. The
/// peer uid of its socket is 0, so the reap of the next `Hello` kills nothing.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn rh5_the_reap_never_kills_a_process_of_another_uid() {
    let mut world = RootHelper::start().await;
    world.router_dir(&format!("run/{SHARD}"));
    let generation = world.root.join(format!("run/{SHARD}/{GENERATION}"));
    std::fs::create_dir(&generation).unwrap();
    std::fs::set_permissions(&generation, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = |name: &str| generation.join(name);
    let mut shard = tokio::process::Command::new(ferrobase_bin())
        .arg("shard")
        .arg("--config-socket")
        .arg(socket("config.sock"))
        .arg("--http-socket")
        .arg(socket("http.sock"))
        .arg("--listen-socket")
        .arg(socket("listen.sock"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = tokio::io::BufReader::new(shard.stdout.take().unwrap()).lines();
    let line = tokio::time::timeout(HANG_GUARD, lines.next_line()).await.expect("the ready line").unwrap().unwrap();
    assert!(line.contains("\"ready\""), "{line}");
    let pid = shard.id().unwrap();
    let slot = RANGE_UID + 6;
    chown(&generation, slot, slot);
    chown(&socket("config.sock"), slot, slot);
    std::fs::write(world.root.join(format!("run/{SHARD}/{GENERATION}.pid")), pid.to_string()).unwrap();
    let mut conn = world.router().await;
    let hello = conn.ask(json!({"op": "hello"})).await;
    assert_eq!(hello["reaped"], json!([]), "{hello}");
    assert!(shard.try_wait().unwrap().is_none(), "the process of root lives");
    shard.kill().await.unwrap();
}

/// Sends the HTTP/1.1 request `head` (with no end of the head) and `body` on `conn`, and gives the bytes that came
/// back until the end of the connection. A connection that the other side closed gives the bytes before the close (an
/// error of the write or the read is that close; the callers assert on the bytes).
async fn http(conn: &mut Conn, head: &str, body: &str) -> String {
    let length = body.len();
    let request =
        format!("{head}\r\nHost: shard\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}");
    let _ = conn.0.write_all(request.as_bytes()).await;
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(HANG_GUARD, conn.0.read_to_end(&mut answer)).await.expect("the connection ends");
    String::from_utf8_lossy(&answer).into_owned()
}

/// RU6 (Task 3a with the real helper; its twin is the socket test of Task 3a with the test's own uid and gid): a shard
/// spawned with a slot uid. A client with the router's uid and gid reaches the config socket and the HTTP socket, and
/// `POST /org/control` with `backup.list` reaches the op path of the shard (no org is open in this test, so the answer
/// is `unknown_org`); a client with another uid of the range gets no answer at the config socket.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn ru6_the_router_reaches_the_sockets_of_a_shard_with_a_slot_uid() {
    let mut world = RootHelper::start().await;
    let (mut control, session) = world.session().await;
    let (_shard, _) = world.shard(&mut control, session, 4).await;
    let config = world.shard_socket("config.sock");
    let body = json!({"org": "nothere", "op": "backup.list"}).to_string();
    let mut router = world.connect_as(ROUTER_UID, ROUTER_GID, &config).await;
    let answer = http(&mut router, "POST /org/control HTTP/1.1", &body).await;
    assert!(answer.starts_with("HTTP/1.1 "), "{answer}");
    assert!(answer.contains("unknown_org"), "{answer}");
    let http_socket = world.shard_socket("http.sock");
    let mut router = world.connect_as(ROUTER_UID, ROUTER_GID, &http_socket).await;
    let answer = http(&mut router, "GET / HTTP/1.1\r\nFerrobase-Org: nothere", "").await;
    assert!(answer.starts_with("HTTP/1.1 "), "{answer}");
    let mut other = world.connect_as(RANGE_UID + 5, RANGE_UID + 5, &config).await;
    let answer = http(&mut other, "POST /org/control HTTP/1.1", &body).await;
    assert_eq!(answer, "", "a uid of the range gets no answer");
}

// ---------------------------------------------------------------------------------------------------------------------
// The shards of the router (Task 4: RU1).

/// RU1 (the twins: U1, U10 and U11 of `tests/supervise.rs` with the test's uid): `Shards` in a child with the router's
/// uid and gid starts a shard through a real helper as root. The shard runs with the uid and gid of its slot and no
/// supplementary group, and its generation directory and `shards/<name>/` belong to the slot's uid.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn ru1_shards_starts_a_shard_with_the_slot_uid() {
    let world = RootHelper::start().await;
    world.router_dir("run");
    world.router_dir("shards");
    let bin = &world.bin;
    let text = format!(
        "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"{}\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n[shards]\ncap = 3\nuidBase = {RANGE_UID}\nuidRange = {RANGE_COUNT}\ncgroupRoot = \"{}\"\nmemoryMb = 1500\npids = 256\ncpu = 100\n",
        bin.display(),
        world.cgroup.display()
    );
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", SHARDS_TEST, "--ignored", "--nocapture", "--test-threads", "1"])
        .env(SHARDS_ENV, format!("{}\n{text}", world.root.display()))
        .uid(ROUTER_UID)
        .gid(ROUTER_GID)
        .stdin(std::process::Stdio::null());
    let mut child = HarnessChild::spawn(command);
    let started: Value = serde_json::from_str(&child.line("the shards child writes the started shard").await).unwrap();
    let pid = u32::try_from(started["pid"].as_u64().unwrap()).unwrap();
    let slot_uid = RANGE_UID + u32::try_from(started["slot"].as_u64().unwrap()).unwrap();
    let name = started["name"].as_str().unwrap();
    let generation = started["generation"].as_u64().unwrap();
    let uid = slot_uid.to_string();
    assert_eq!(status_line(pid, "Uid"), vec![uid.clone(); 4]);
    assert_eq!(status_line(pid, "Gid"), vec![uid; 4]);
    assert_eq!(status_line(pid, "Groups"), Vec::<String>::new(), "no supplementary group");
    // Ruling 42: the generation directory is 02710 with the router's group, and the sockets get that group by setgid.
    let run = world.root.join(format!("run/{name}/{generation}"));
    assert_eq!(std::fs::metadata(&run).unwrap().mode() & 0o7777, 0o2710);
    let found = owners(&run);
    assert!(found.len() >= 4, "the directory and its three sockets: {found:?}");
    for (path, uid, gid) in found {
        assert_eq!((uid, gid), (slot_uid, ROUTER_GID), "{}", path.display());
    }
    let found = owners(&world.root.join(format!("shards/{name}")));
    assert!(found.len() >= 3, "shards/<name>, home and tmp: {found:?}");
    for (path, uid, gid) in found {
        assert_eq!((uid, gid), (slot_uid, slot_uid), "{}", path.display());
    }
    child.child.kill().await.unwrap();
}

/// The count of gives of RU4 while the child swaps a directory for a link.
const RU4_GIVES: usize = 300;

/// RU4 (checklist 9; the twins: B6 and H6): a `Give` of a real helper as root while a child of the slot's uid swaps a
/// directory of the org for a link to another org: the walk never follows the link, so no file outside the tree
/// changes owner. An entry whose owner is neither the router's uid nor of the range stops the walk (B6 needs root
/// for it); the twin, the same entry of the router's uid, passes.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn ru4_a_give_during_a_swap_changes_no_file_outside_the_tree() {
    let mut world = RootHelper::start().await;
    let org = world.router_dir("orgs/a");
    let other = world.router_dir("orgs/b");
    std::fs::create_dir_all(org.join("data/d")).unwrap();
    std::fs::write(org.join("data/d/x"), "x").unwrap();
    std::fs::create_dir_all(other.join("data")).unwrap();
    std::fs::write(other.join("data/y"), "y").unwrap();
    for dir in [&org, &other] {
        for (path, _, _) in owners(dir) {
            chown(&path, ROUTER_UID, ROUTER_GID);
        }
    }
    let before = owners(&other);
    let (mut control, _) = world.session().await;
    let given = control.ask(json!({"op": "give", "target": GiveTarget::Org("a".into()), "to": Owner::Slot(0)})).await;
    assert_eq!(given["answer"], "given", "{given}");

    // The child of slot 0 swaps `data/d` for a link to `orgs/b/data` and back, again and again.
    let script = format!(
        "cd {} || exit 1; while :; do mv d d.real; ln -s {} d; rm d; mv d.real d; done",
        org.join("data").display(),
        other.join("data").display()
    );
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", &script]).uid(RANGE_UID).gid(RANGE_UID).stdin(std::process::Stdio::null());
    let mut swapper = tokio::process::Command::from(command).kill_on_drop(true).spawn().unwrap();
    let mut answers = BTreeMap::<String, usize>::new();
    let mut unexpected = Vec::new();
    let budget = usize::try_from(helper::REQUESTS_PER_SECOND).unwrap();
    for give in 0..RU4_GIVES {
        // The helper admits REQUESTS_PER_SECOND requests in each window of 1 s of its clock, which moves only here: a
        // new window before each block keeps every give of the race in the budget (the last block also holds the two
        // requests after the loop).
        if give % budget == 0 {
            world.clock.advance(std::time::Duration::from_secs(1));
        }
        let answer = control.ask(json!({"op": "give", "target": GiveTarget::Org("a".into()), "to": Owner::Slot(0)})).await;
        let kind = if answer["answer"] == "given" { "given".to_string() } else { code(&answer).to_string() };
        if kind != "given" && kind != "bad_path" {
            // The whole answer, with the `cause` (step and errno) of an `io`, for the panic below.
            unexpected.push(answer.clone());
        }
        *answers.entry(kind).or_default() += 1;
    }
    // The swapper ran through all the gives: a child that died at once (a bad path, no rights) would make the race empty.
    assert!(swapper.try_wait().unwrap().is_none(), "the swapper still runs after the gives: {answers:?}");
    swapper.kill().await.unwrap();
    assert_eq!(owners(&other), before, "no file of orgs/b changed owner: {answers:?}");
    // No `limit` may appear: the clock steps keep each window under REQUESTS_PER_SECOND, so a `limit` here would point
    // to a change in the window and could hide a give that did not run.
    assert!(answers.keys().all(|kind| kind == "given" || kind == "bad_path"), "{answers:?}; the unexpected answers: {unexpected:?}");

    // An owner outside the router's uid and the range stops the walk; nothing changes. The twin passes.
    let outside = world.router_dir("orgs/c");
    std::fs::write(outside.join("f"), "f").unwrap();
    chown(&outside.join("f"), 3_999_500, 3_999_500);
    let refused = control.ask(json!({"op": "give", "target": GiveTarget::Org("c".into()), "to": Owner::Slot(1)})).await;
    assert_eq!(code(&refused), "bad_path");
    assert_eq!(std::fs::metadata(&outside).unwrap().uid(), ROUTER_UID, "a refused walk changes nothing");
    chown(&outside.join("f"), ROUTER_UID, ROUTER_GID);
    let given = control.ask(json!({"op": "give", "target": GiveTarget::Org("c".into()), "to": Owner::Slot(1)})).await;
    assert_eq!(given["answer"], "given", "{given}");
}

// ---------------------------------------------------------------------------------------------------------------------
// The open and the close of `Lifecycle` with a real helper (Task 6: RU2, RU3).

/// The fake `ferrobase` of RU2 and RU3 (`shard` only): it starts the fake shard child of `tests/root_harness.rs` (the
/// test binary `EXE`) with the slot's uid, waits until it bound the three sockets, then writes the ready line and waits
/// for the child. The helper starts it with no `PATH`, so each program has its full path. The output of the child goes
/// to a log of its pid in `LOGS`, which a failed `ask` shows.
const FAKE_SHARD: &str = r#"fifo="$3.bound"
/usr/bin/mkfifo -m 600 "$fifo" || exit 1
FAKE_ENV="$3
$5
$7
$fifo" "EXE" --exact FAKE_TEST --ignored --nocapture --test-threads 1 >"LOGS/fake-shard-$$.log" 2>&1 </dev/null &
read line < "$fifo"
/usr/bin/rm -f "$fifo"
printf '{"event":"ready","configSocket":"%s","httpSocket":"%s","listenSocket":"%s"}\n' "$3" "$5" "$7"
wait"#;

/// The directory of the logs of the fake shards, beside `bin/`.
const FAKE_LOGS: &str = "logs";

/// The lifecycle child of RU2 and RU3 with the router's uid, and the lines of its stdout.
struct LifecycleChild {
    child: HarnessChild,
    stdin: tokio::process::ChildStdin,
    /// The directory of the logs of the fake shards.
    logs: PathBuf,
}

impl LifecycleChild {
    /// Starts the helper with the fake `ferrobase` of [`FAKE_SHARD`], writes `router.toml` and `operator.env` (files of
    /// the router's uid, 0600), makes `orgs/<slug>/data/x` of the router's uid for each slug of `orgs`, and starts the
    /// lifecycle child.
    async fn start(orgs: &[&str]) -> (RootHelper, LifecycleChild) {
        let world = RootHelper::start_with(|bin_dir, shared| {
            let exe = root_bins::shared_copy(&std::env::current_exe().unwrap(), shared, "tests");
            // Each slot uid writes the log of its fake shard here (sticky, so no uid removes the log of another).
            let logs = bin_dir.parent().unwrap().join(FAKE_LOGS);
            std::fs::create_dir(&logs).unwrap();
            std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o1777)).unwrap();
            let body = FAKE_SHARD
                .replace("FAKE_ENV", FAKE_SHARD_ENV)
                .replace("FAKE_TEST", FAKE_SHARD_TEST)
                .replace("LOGS", &logs.display().to_string())
                .replace("EXE", &exe.display().to_string());
            let bin = fake_bin(bin_dir, "ferrobase", &body);
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            bin
        })
        .await;
        let app = world.parent.path().join("app");
        std::fs::create_dir(&app).unwrap();
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
        let text = format!(
            "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"{}\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n[apps]\none = \"{}\"\n\n[plans.solo]\nshared = false\n\n[shards]\ncap = 3\nuidBase = {RANGE_UID}\nuidRange = {RANGE_COUNT}\ncgroupRoot = \"{}\"\nmemoryMb = 1500\npids = 256\ncpu = 100\n",
            world.bin.display(),
            app.display(),
            world.cgroup.display()
        );
        for (name, content) in [("router.toml", text.as_str()), ("operator.env", "FERROBASE_TEST_VALUE=1\n")] {
            let path = world.root.join(name);
            std::fs::write(&path, content).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            chown(&path, ROUTER_UID, ROUTER_GID);
        }
        for slug in orgs {
            let data = world.root.join(format!("orgs/{slug}/data"));
            std::fs::create_dir_all(&data).unwrap();
            std::fs::write(data.join("x"), "x").unwrap();
            for (path, _, _) in owners(&world.root.join(format!("orgs/{slug}"))) {
                chown(&path, ROUTER_UID, ROUTER_GID);
                let mode = if path.is_dir() { 0o700 } else { 0o600 };
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            }
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", LIFECYCLE_TEST, "--ignored", "--nocapture", "--test-threads", "1"])
            .env(LIFECYCLE_ENV, format!("{}\n{text}", world.root.display()))
            .uid(ROUTER_UID)
            .gid(ROUTER_GID)
            .stdin(std::process::Stdio::piped());
        let mut child = HarnessChild::spawn(command);
        let stdin = child.child.stdin.take().unwrap();
        let logs = world.bin_parent.path().join(FAKE_LOGS);
        (world, LifecycleChild { child, stdin, logs })
    }

    /// Sends the command `line` and reads its JSON answer. A failure shows the stderr of the lifecycle child and the
    /// logs of the fake shards.
    async fn ask(&mut self, line: &str) -> Value {
        self.stdin.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        let answer = tokio::time::timeout(HANG_GUARD, self.child.try_line()).await;
        match answer {
            Ok(Ok(text)) => serde_json::from_str(&text).unwrap_or_else(|error| panic!("{line}: the answer {text:?}: {error}")),
            other => {
                let mut logs = String::new();
                for entry in std::fs::read_dir(&self.logs).into_iter().flatten().flatten() {
                    let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
                    logs.push_str(&format!("--- {}\n{text}", entry.path().display()));
                }
                panic!(
                    "the lifecycle child answered {line:?}: {other:?}\nits stderr:\n{}\nthe logs of the fake shards:\n{logs}",
                    self.child.stderr_text()
                );
            }
        }
    }

    /// Opens the org `slug`: the uid of the slot of its shard.
    async fn open(&mut self, slug: &str) -> u32 {
        let opened = self.ask(&format!("get {slug}")).await;
        RANGE_UID + u32::try_from(opened["slot"].as_u64().unwrap_or_else(|| panic!("a slot: {opened}"))).unwrap()
    }
}

/// Runs `/bin/sh -c script` with the uid and gid `uid`: the output.
async fn shell_as(uid: u32, script: &str) -> std::process::Output {
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", script]).uid(uid).gid(uid).stdin(std::process::Stdio::null());
    let output = tokio::process::Command::from(command).kill_on_drop(true).output();
    tokio::time::timeout(HANG_GUARD, output).await.expect("the shell ended").unwrap()
}

/// RU2 (ruling 26, checklist 23; the twin: P10 of `tests/open.rs`): `Lifecycle` with the router's uid and a real
/// helper as root gives the org directory to the shard's uid for the open, and back to the router's uid at the close.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn ru2_the_org_directory_belongs_to_the_shard_uid_while_open() {
    let (world, mut child) = LifecycleChild::start(&["a"]).await;
    let org = world.root.join("orgs/a");
    assert_eq!(child.ask("make a solo 1").await["made"], "a");
    let slot_uid = child.open("a").await;
    let found = owners(&org);
    assert!(found.len() >= 3, "orgs/a, data and data/x: {found:?}");
    for (path, uid, gid) in found {
        assert_eq!((uid, gid), (slot_uid, slot_uid), "{}", path.display());
    }
    assert_eq!(child.ask("close a").await["closed"], true);
    for (path, uid, gid) in owners(&org) {
        assert_eq!((uid, gid), (ROUTER_UID, ROUTER_GID), "{}", path.display());
    }
    child.child.child.kill().await.unwrap();
}

/// RU3 (checklist 24; the twin: Z4 of `tests/settings.rs` for the modes): with orgs `a` and `b` open in two shards (a
/// plan that does not share), the uid of the shard of `a` cannot read the data of `b`, and cannot list `builds/`,
/// `orgs/` or `run/`. The twin: it reads and lists the data of its own org.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn ru3_a_shard_uid_cannot_read_another_org() {
    let (world, mut child) = LifecycleChild::start(&["a", "b"]).await;
    assert_eq!(child.ask("make a solo 1").await["made"], "a");
    assert_eq!(child.ask("make b solo 2").await["made"], "b");
    let uid_a = child.open("a").await;
    let uid_b = child.open("b").await;
    assert_ne!(uid_a, uid_b, "two shards, two slots");
    let root = world.root.display().to_string();
    for script in [format!("cat {root}/orgs/b/data/x"), format!("ls {root}/builds"), format!("ls {root}/orgs"), format!("ls {root}/run")] {
        let refused = shell_as(uid_a, &script).await;
        assert!(!refused.status.success(), "{script}: {refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("Permission denied"), "{script}: {refused:?}");
    }
    let own = shell_as(uid_a, &format!("cat {root}/orgs/a/data/x && ls {root}/orgs/a/data")).await;
    assert!(own.status.success(), "{own:?}");
    assert_eq!(String::from_utf8_lossy(&own.stdout), "xx\n");
    child.child.child.kill().await.unwrap();
}

/// Gives each directory of the tree `dir` (of root) the mode 0755 and each file the bits `go+r` (and `go+x` where the
/// owner has `x`), with no write bit for the group or others, as `tests/root-cgroup-check.sh` does for its app. The
/// helper of a root test sets the umask of the test's process to 077 (`helper::serve`), so a copy made after its start
/// is 0700 and a slot uid cannot reach the app (`data_dir_invalid: … Permission denied`).
fn readable_by_all(dir: &Path) {
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            readable_by_all(&entry.path());
        } else if kind.is_file() {
            let mode = entry.metadata().unwrap().mode() & 0o777;
            let exec = if mode & 0o100 == 0 { 0 } else { 0o011 };
            std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode((mode & 0o755) | 0o044 | exec)).unwrap();
        }
    }
}

/// RU8 (the root run of the cgroup check; the twin: B18 of `tests/builds.rs`): a real first build through the helper as
/// root runs with the uid of its slot, writes only inside the `builds/tmp-<n>/` that `makeBuildDir` gave to the slot
/// (`builds/` is of root, 0711), and its output seals into `builds/<key>/` of root, read-only, with `build.json` at the
/// top.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn ru8_a_real_build_of_a_slot_uid_writes_only_its_tmp_dir_and_seals() {
    let mut world = RootHelper::start().await;
    // The app: a copy of the `ops` fixture that each uid can read, outside the root.
    let fixture = world.bin_parent.path().join("fixture");
    crate::builds::copy_tree(Path::new(crate::builds::FIXTURE), &fixture);
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, fixture.join("app/node_modules")).unwrap();
    readable_by_all(&fixture);
    let runtime = world.org_dirs("acme");
    let env_file = runtime.join("operator.env");
    std::fs::write(&env_file, "FERROBASE_TEST_VALUE=1\n").unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    chown(&env_file, ROUTER_UID, ROUTER_GID);
    let (mut control, session) = world.session().await;
    let made = control.ask(json!({"op": "makeBuildDir", "n": 1, "slot": 0})).await;
    assert_eq!(made["answer"], "done", "{made}");
    let given = control.ask(json!({"op": "give", "target": GiveTarget::Org("acme".into()), "to": Owner::Slot(0)})).await;
    assert_eq!(given["answer"], "given", "{given}");
    let form = SpawnForm::Build {
        slug: "acme".into(),
        n: 1,
        slot: Some(0),
        app: fixture.join("app"),
        set: BTreeMap::new(),
        memory_mb: 2048,
        seconds: 600,
        limits: Some(Limits { memory_mb: 2048, pids: 1024, cpu: 200 }),
        binary: None,
    };
    let mut conn = world.router().await;
    let spawned = conn.ask(json!({"op": "spawn", "session": session, "form": form})).await;
    assert_eq!(spawned["answer"], "spawned", "{spawned}");
    let mut lines = Vec::new();
    let exited = loop {
        let frame = conn.recv().await;
        if frame["answer"] == "exited" {
            break frame;
        }
        if let Some(text) = frame["text"].as_str() {
            lines.push(text.to_string());
        }
    };
    assert_eq!(exited["code"], 0, "the build of the slot uid passed: {exited}\n{}", lines.join("\n"));
    let sealed = control.ask(json!({"op": "sealBuild", "n": 1, "maxMb": 2048})).await;
    assert_eq!(sealed["answer"], "sealed", "{sealed}");
    let key = sealed["key"].as_str().unwrap();
    let builds = world.root.join("builds");
    let names: Vec<String> =
        std::fs::read_dir(&builds).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(names, [key.to_string()], "one sealed build, no tmp-1 and nothing beside it");
    let dir = builds.join(key);
    let meta = std::fs::metadata(&dir).unwrap();
    assert_eq!((meta.uid(), meta.gid(), meta.mode() & 0o7777), (0, 0, 0o555), "the sealed build is of root, read-only");
    assert!(dir.join("build.json").is_file(), "build.json is at the top of builds/<key>/");
}

// ---------------------------------------------------------------------------------------------------------------------
// The binaries of `bin/` as root (plan 9-3, Task 10: RU9).

/// A spawn of the shard form of the slot 3 with the binary `hash` on a new connection: the lines of the child, or the
/// code of the refusal.
async fn ru9_spawn(world: &mut RootHelper, session: u64, hash: &BinaryHash) -> Result<Vec<String>, String> {
    let form = SpawnForm::Shard {
        name: SHARD.into(),
        generation: GENERATION,
        slot: Some(3),
        set: BTreeMap::new(),
        sentry_dsn: None,
        limits: limits(),
        binary: Some(hash.clone()),
    };
    let mut conn = world.router().await;
    let spawned = conn.ask(json!({"op": "spawn", "session": session, "form": form})).await;
    if spawned["answer"] == "error" {
        return Err(code(&spawned).to_string());
    }
    assert_eq!(spawned["answer"], "spawned", "{spawned}");
    let (frames, exited) = conn.until_exit().await;
    assert_eq!(exited["code"], 0, "{exited}");
    Ok(frames.iter().filter_map(|frame| frame["text"].as_str().map(str::to_string)).collect())
}

/// RU9 (checklist 14, Review Focus 5; the twin: U1 of `tests/rollout.rs`): as root, the helper makes `bin/` of root
/// with the mode 0755, and starts a binary of it only when the file is a regular file of root with no group or other
/// write bit, one link, no link and a name that is its hash. A binary of the router's uid, the mode 0775, a second link,
/// a link, a wrong name and new bytes after the first hash are each `bad_path` and start nothing. The good binary runs
/// with the uid of its slot.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn ru9_helper_refuses_a_bad_binary_as_root() {
    let base = bin_base();
    let mut world = RootHelper::start_in(&base, |_, shared| root_bins::shared_copy(&ferrobase_bin(), shared, "ferrobase")).await;
    let bin = world.root.join("bin");
    let meta = std::fs::symlink_metadata(&bin).unwrap();
    assert_eq!((meta.uid(), meta.gid(), meta.mode() & 0o7777), (0, 0, 0o755), "the helper makes bin/ of root with 0755");
    let stage = world.bin_parent.path().join("stage");
    std::fs::create_dir(&stage).unwrap();
    std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o700)).unwrap();
    world.router_dir(&format!("shards/{SHARD}/home"));
    world.router_dir(&format!("shards/{SHARD}/tmp"));
    world.router_dir(&format!("run/{SHARD}/{GENERATION}"));
    let (mut control, session) = world.session().await;
    for target in [GiveTarget::ShardDirs(SHARD.into()), GiveTarget::RunDir(SHARD.into(), GENERATION)] {
        let given = control.ask(json!({"op": "give", "target": target, "to": Owner::Slot(3)})).await;
        assert_eq!(given["answer"], "given", "{given}");
    }
    let slot_uid = (RANGE_UID + 3).to_string();

    let good = put_binary(&bin, &stage, "id -u", "755");
    assert_eq!(ru9_spawn(&mut world, session, &good).await, Ok(vec![slot_uid.clone()]), "the good binary runs with the slot uid");

    let of_router = put_binary(&bin, &stage, "echo of-router; id -u", "755");
    chown(&bin.join(of_router.file_name()), ROUTER_UID, ROUTER_GID);
    assert_eq!(ru9_spawn(&mut world, session, &of_router).await, Err("bad_path".to_string()), "a binary of the router's uid");
    chown(&bin.join(of_router.file_name()), 0, 0);
    assert_eq!(ru9_spawn(&mut world, session, &of_router).await, Ok(vec!["of-router".to_string(), slot_uid.clone()]), "the twin: of root");

    let loose = put_binary(&bin, &stage, "echo loose", "775");
    assert_eq!(ru9_spawn(&mut world, session, &loose).await, Err("bad_path".to_string()), "the mode 0775");

    let linked = put_binary(&bin, &stage, "echo linked", "755");
    std::fs::hard_link(bin.join(linked.file_name()), stage.join("second")).unwrap();
    assert_eq!(ru9_spawn(&mut world, session, &linked).await, Err("bad_path".to_string()), "two links");

    let (target, via_link) = staged(&stage, "echo via-link");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&target, bin.join(via_link.file_name())).unwrap();
    assert_eq!(ru9_spawn(&mut world, session, &via_link).await, Err("bad_path".to_string()), "a link");

    let wrong = BinaryHash::parse(&"ab".repeat(32)).unwrap();
    copy_bin(&target, &bin.join(wrong.file_name()), "755");
    assert_eq!(ru9_spawn(&mut world, session, &wrong).await, Err("bad_path".to_string()), "a name that is not the hash");

    let (other, _) = staged(&stage, "id -g");
    copy_bin(&other, &bin.join(good.file_name()), "755");
    assert_eq!(ru9_spawn(&mut world, session, &good).await, Err("bad_path".to_string()), "new bytes after the first hash");
}
