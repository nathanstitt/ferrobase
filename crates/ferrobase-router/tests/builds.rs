//! The builds of each package set (plan 9-2, Task 5: B1-B9; fix round 1: B10-B13).
//!
//! The tests run `Builds` in the test's process over `Privileged::Direct` or over the in-process helper of ruling 41
//! (`HelperConfig::for_test`), on a `TestClock`. B1, B2 and B5 run the real `ferrobase build` on a copy of the `ops`
//! fixture of the core; the other tests run a fake `ferrobase` (a shell script) that writes a small build and can wait on
//! a gate (a FIFO) of the test. The steps that need root are in `tests/root_uid.rs` (RU4).
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes. Sets are compared as sets.
use std::{
    collections::BTreeSet,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ferrobase_data::Clock as _;
use ferrobase_router::{
    build_key::{BUILD_OUT, BuildKey, BuildName, MAX_SEAL_ENTRIES, MAX_SEAL_MB},
    builds::{BUILD_FAILED, BuildError, BuildEvent, Builds, KILL_GRACE},
    cgroup::Limits,
    child::RunEvent,
    forms::SpawnForm,
    fsat,
    helper::{self, HelperConfig, checks::HelloFields, wire::Request},
    org_files::runtime_dir,
    privileged::{Code, Direct, Expect, HelperClient, PrivError, Privileged, open_root, sha256_file},
    root::Root,
    settings::{PrivMode, RouterSettings},
    store::{NewOrg, Store},
    supervise::{Shards, client::ShardClient},
    uids::{self, GiveTarget, Owner, UidMap},
};
use ferrobase_shard_protocol::OpenBody;
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _},
    net::unix::pipe,
    sync::{broadcast, mpsc},
};

use crate::common::{fake_bin, ferrobase_bin, group_gone, mode_of, private_dir, real_shard, unlock_tree, wait_child_gone};

/// The first uid of the range of the in-process helper (`HelperConfig::for_test`).
const UID_BASE: u32 = 3_999_100;

/// The count of uids of the range of the in-process helper.
const UID_RANGE: u32 = 8;

/// The build id that the fake `ferrobase` writes into each `build.json`.
const FAKE_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The `ops` fixture of the core: the smallest app with a package (`demo`) that can get a grant.
pub(crate) const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ferrobase/tests/fixtures/ops");

/// The fake `ferrobase build`: it reads `--out` and `--data`, takes the slug from the data directory, and then, with
/// the files of the directory of gates `GATES`: writes a line into the FIFO `started-<slug>` when it exists, waits until
/// the FIFO `<slug>` closes when it exists, fails with a code when `fail-<slug>` exists, and writes the inputs of
/// `inputs-<slug>` (else `{"app":"one"}`) into its `build.json`. It ignores SIGTERM when `ignore-term-<slug>` exists.
/// Its line into `started-<slug>` holds its pid.
const FAKE_BUILD: &str = r#"out=; data=
while [ $# -gt 0 ]; do
    case "$1" in --out) out=$2; shift ;; --data) data=$2; shift ;; esac
    shift
done
org=${data%/data}; slug=${org##*/}
gates=GATES
if [ -f "$gates/ignore-term-$slug" ]; then trap '' TERM; fi
if [ -p "$gates/started-$slug" ]; then echo "started $$" > "$gates/started-$slug"; fi
if [ -p "$gates/$slug" ]; then read line < "$gates/$slug"; fi
if [ -f "$gates/fail-$slug" ]; then echo '{"ok":false,"error":{"code":"compile_error"}}'; exit 1; fi
inputs='{"app":"one"}'
if [ -f "$gates/inputs-$slug" ]; then read inputs < "$gates/inputs-$slug"; fi
mkdir "$out"
printf '{"buildId":"FAKE_ID","formatVersion":1,"inputs":%s}' "$inputs" > "$out/build.json"
echo client > "$out/app.js"
echo '{"ok":true}'"#;

/// The wrapper of the real `ferrobase` of [`Setup::builds_read_only`]: `builds/` (0711 of the test's uid, made by the
/// in-process helper) is 0555 while the job runs, and 0711 again after it, before the seal.
const READ_ONLY_BUILDS: &str = r#"chmod 0555 "BUILDS"
REAL "$@"
code=$?
chmod 0711 "BUILDS"
exit $code"#;

/// The mode of the privileged steps of a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Direct,
    Helper,
}

/// What a [`World`] takes.
struct Setup<'a> {
    mode: Mode,
    /// True: the real `ferrobase` and a copy of the `ops` fixture as the app; false: the fake build.
    real: bool,
    /// With `real`: the real `ferrobase` runs in a wrapper that makes `builds/` read-only for the job while it runs, so
    /// that a write of the job outside its `builds/tmp-<n>/` fails, as it does for a slot uid under the root helper.
    builds_read_only: bool,
    /// The keys of `[builds]`.
    builds: &'a str,
    /// A fake cgroup root (a plain directory), with the limits of the shards.
    cgroup_root: Option<&'a Path>,
    /// True: a recorder of the requests of the helper.
    record: bool,
}

impl<'a> Setup<'a> {
    fn new(mode: Mode) -> Setup<'a> {
        Setup { mode, real: false, builds_read_only: false, builds: "", cgroup_root: None, record: false }
    }
}

/// The builds of a test, with their root, clock and privileged steps.
struct World {
    parent: tempfile::TempDir,
    root: PathBuf,
    gates: PathBuf,
    app: PathBuf,
    clock: TestClock,
    timer: Arc<dyn Timer>,
    settings: Arc<RouterSettings>,
    privileged: Arc<Privileged>,
    shards: Shards,
    store: Store,
    builds: Builds,
    events: broadcast::Receiver<BuildEvent>,
    requests: Option<mpsc::UnboundedReceiver<Request>>,
    helper: Option<tokio::task::JoinHandle<Result<(), helper::HelperError>>>,
    /// The events of the children (of `Direct`, or of the in-process helper).
    run_events: broadcast::Receiver<RunEvent>,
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

/// Copies the tree `from` into `to` (files and directories only).
pub(crate) fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

impl World {
    async fn start(setup: Setup<'_>) -> World {
        let parent = private_dir();
        let root = parent.path().join("root");
        let gates = parent.path().join("gates");
        std::fs::create_dir(&gates).unwrap();
        let (bin, app) = if setup.real {
            let fixture = parent.path().join("fixture");
            copy_tree(Path::new(FIXTURE), &fixture);
            let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
            std::os::unix::fs::symlink(modules, fixture.join("app/node_modules")).unwrap();
            let bin = if setup.builds_read_only {
                let body = READ_ONLY_BUILDS
                    .replace("BUILDS", &root.join("builds").display().to_string())
                    .replace("REAL", &ferrobase_bin().display().to_string());
                fake_bin(parent.path(), "ferrobase", &body)
            } else {
                ferrobase_bin()
            };
            (bin, fixture.join("app"))
        } else {
            let body = FAKE_BUILD.replace("GATES", &gates.display().to_string()).replace("FAKE_ID", FAKE_ID);
            let app = parent.path().join("app");
            std::fs::create_dir(&app).unwrap();
            (fake_bin(parent.path(), "ferrobase", &body), app)
        };
        let clock = TestClock::at(1_000_000);
        let timer: Arc<dyn Timer> = Arc::new(clock.clone());
        let mut shards = String::from("cap = 3\n");
        if setup.mode == Mode::Helper {
            shards.push_str(&format!("uidBase = {UID_BASE}\nuidRange = {UID_RANGE}\n"));
        }
        if let Some(cgroup) = setup.cgroup_root {
            // 90% of 1500 MiB is 1350 MiB: 3 orgs of 360 MiB, the `cap = 3` above.
            shards.push_str(&format!("cgroupRoot = \"{}\"\nmemoryMb = 1500\npids = 256\ncpu = 50\n", cgroup.display()));
        }
        let text = format!(
            "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"{}\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n[apps]\none = \"{}\"\n\n[plans.basic]\n\n[shards]\n{shards}\n[builds]\n{}\n",
            bin.display(),
            app.display(),
            setup.builds
        );
        let settings = Arc::new(RouterSettings::parse(root.clone(), &text).unwrap());
        let (privileged, helper, requests, run_events) = match setup.mode {
            Mode::Direct => {
                std::fs::create_dir(&root).unwrap();
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
                private_file(&root.join("router.toml"), &text);
                Root::check(&root, PrivMode::Direct).unwrap();
                let direct = Direct::with(&root, &bin, setup.cgroup_root, Arc::clone(&timer)).unwrap();
                let run_events = direct.events();
                (Privileged::Direct(direct), None, None, run_events)
            }
            Mode::Helper => {
                let mut config = HelperConfig::for_test(&root, &bin);
                if let Some(cgroup) = setup.cgroup_root {
                    config = config.with_cgroup_root(cgroup);
                }
                let mut requests = None;
                if setup.record {
                    let (sender, receiver) = mpsc::unbounded_channel();
                    config = config.with_requests(sender);
                    requests = Some(receiver);
                }
                let mut events = config.events();
                let run_events = config.events();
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
                    cgroup_root: setup.cgroup_root.map(|path| path.to_string_lossy().into_owned()),
                };
                let client = HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
                (Privileged::Helper(client), Some(task), requests, run_events)
            }
        };
        private_file(&root.join("operator.env"), "FERROBASE_TEST_VALUE=1\n");
        let privileged = Arc::new(privileged);
        let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer)).unwrap();
        let store = Store::open_file(&parent.path().join("router.sqlite")).unwrap();
        let builds =
            Builds::start(Arc::clone(&settings), Arc::clone(&privileged), shards.clone(), store.clone(), Arc::clone(&timer)).await.unwrap();
        let events = builds.events();
        World { parent, root, gates, app, clock, timer, settings, privileged, shards, store, builds, events, requests, helper, run_events }
    }

    /// Ends when the child `pid` exited and what it left is gone ([`RunEvent::Exited`]).
    async fn exited(&mut self, pid: u32) {
        tokio::time::timeout(HANG_GUARD, async {
            loop {
                match self.run_events.recv().await {
                    Ok(RunEvent::Exited { pid: exited }) if exited == pid => return,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => panic!("the events of the children closed"),
                }
            }
        })
        .await
        .expect("the child exited");
    }

    /// Makes the org `slug` of the plan `basic`.
    async fn org(&self, slug: &str) {
        let new = NewOrg { slug: slug.into(), plan: "basic".into(), app: "one".into(), hidden: false };
        self.store.create_org(new, self.clock.now_ms()).await.unwrap();
    }

    /// The build of the org `slug`, with the row of the store as it is now.
    async fn build(&self, slug: &str) -> Result<BuildKey, BuildError> {
        build_of(&self.builds, &self.store, &self.app, slug).await
    }

    /// The names in `builds/`.
    fn build_dirs(&self) -> BTreeSet<String> {
        names(&self.root.join("builds"))
    }

    /// The next build event that `pick` takes; the events before it are dropped.
    async fn event(&mut self, pick: impl Fn(&BuildEvent) -> bool) -> BuildEvent {
        tokio::time::timeout(HANG_GUARD, async {
            loop {
                let event = self.events.recv().await.unwrap();
                if pick(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("the build event came")
    }

    /// Makes the FIFO gate of the org `slug`: the fake build of the org waits until [`Gate::open`].
    fn gate(&self, slug: &str) -> Gate {
        Gate(pipe::Sender::from_file(fifo(&self.gates.join(slug))).unwrap())
    }

    /// Makes the FIFO `started-<slug>`: the fake build of the org writes a line into it when it runs.
    fn started(&self, slug: &str) -> Started {
        Started(tokio::io::BufReader::new(pipe::Receiver::from_file(fifo(&self.gates.join(format!("started-{slug}")))).unwrap()))
    }

    /// The inputs that the fake build of `slug` writes.
    fn inputs(&self, slug: &str, inputs: &Value) {
        std::fs::write(self.gates.join(format!("inputs-{slug}")), inputs.to_string()).unwrap();
    }
}

/// The build of the org `slug` of `store` with `builds`.
async fn build_of(builds: &Builds, store: &Store, app: &Path, slug: &str) -> Result<BuildKey, BuildError> {
    let row = store.org_by_slug(slug).await.unwrap().unwrap();
    builds.build_for(&row, app).await
}

/// The names in the directory `dir`.
fn names(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

/// Makes the FIFO `path` and opens it for read and write: the open does not wait for a peer, and the FIFO keeps what
/// is written into it while the test holds it.
fn fifo(path: &Path) -> std::fs::File {
    nix::unistd::mkfifo(path, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap()
}

/// The gate of a fake build: the build reads a line from it. The test holds it to the end, so the line stays in the
/// FIFO until the build reads it.
struct Gate(pipe::Sender);

impl Gate {
    /// Lets the build go on.
    async fn open(&mut self) {
        tokio::time::timeout(HANG_GUARD, self.0.write_all(b"go\n")).await.expect("the gate takes the line").unwrap();
    }
}

/// The FIFO into which a fake build writes a line when it runs.
struct Started(tokio::io::BufReader<pipe::Receiver>);

impl Started {
    /// Ends when the fake build wrote its line: its child runs. Gives its pid.
    async fn wait(&mut self) -> u32 {
        let mut line = String::new();
        tokio::time::timeout(HANG_GUARD, self.0.read_line(&mut line)).await.expect("the build started").unwrap();
        let pid = line.strip_prefix("started ").and_then(|rest| rest.trim_end().parse().ok());
        pid.unwrap_or_else(|| panic!("the line of a started build: {line:?}"))
    }
}

/// The modes of each entry of the tree `dir`, with paths below it.
fn tree_modes(dir: &Path, below: &str, out: &mut BTreeSet<(String, u32)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = format!("{below}{}", entry.file_name().to_string_lossy());
        out.insert((path.clone(), mode_of(&entry.path())));
        if entry.file_type().unwrap().is_dir() {
            tree_modes(&entry.path(), &format!("{path}/"), out);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// B1, B2, B5: the real `ferrobase build`.

/// B1 (rulings 10, 28; checklist 36): a build of the real `ferrobase` lands in `builds/<key>/`, read-only, and the store
/// names it with the hash of the org files; a `tmp-<n>` that a crash left is removed at the start (a sealed build
/// stays). B2 (ruling 10): a second org with the same packages and files reuses the build: one directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b1_b2_a_real_build_lands_read_only_and_a_second_org_reuses_it() {
    let world = World::start(Setup { real: true, ..Setup::new(Mode::Direct) }).await;
    world.org("acme").await;
    world.org("beta").await;
    let key = world.build("acme").await.unwrap();
    assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect(), "one sealed build, no tmp-<n>");
    let dir = world.root.join("builds").join(key.as_str());
    let mut modes = BTreeSet::new();
    tree_modes(&dir, "", &mut modes);
    assert!(modes.iter().any(|(path, _)| path == "build.json"), "{modes:?}");
    for (path, mode) in &modes {
        assert!(mode & 0o222 == 0, "{path} is read-only: {mode:o}");
    }
    assert_eq!(mode_of(&dir), 0o555);
    let manifest: Value = serde_json::from_slice(&std::fs::read(dir.join("build.json")).unwrap()).unwrap();
    assert!(manifest["inputs"]["packages"].is_array(), "a build of --data records its inputs: {manifest}");
    let row = world.store.org_by_slug("acme").await.unwrap().unwrap();
    assert_eq!(row.build_key.as_deref(), Some(key.as_str()));
    let plan = world.settings.plans["basic"].clone();
    let hash = ferrobase_router::org_files::OrgFiles::hash(&row, &plan, &world.settings).unwrap();
    let stamp = ferrobase_router::builds::build_stamp(&hash, &sha256_file(&world.settings.ferrobase_bin).unwrap());
    assert_eq!(row.inputs_hash.as_deref(), Some(stamp.as_str()), "the store holds the stamp of the org files and the binary");

    // B2: the same packages and files: the same key, one directory.
    let again = world.build("beta").await.unwrap();
    assert_eq!(again, key, "beta reuses the build of acme");
    assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect());

    // B1: a `tmp-<n>` that a crash left goes at the start; the sealed build stays.
    let left = world.root.join("builds/tmp-7");
    std::fs::create_dir(&left).unwrap();
    std::fs::write(left.join("part.js"), "x").unwrap();
    Builds::start(
        Arc::clone(&world.settings),
        Arc::clone(&world.privileged),
        world.shards.clone(),
        world.store.clone(),
        Arc::clone(&world.timer),
    )
    .await
    .unwrap();
    assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect(), "tmp-7 was removed, the build stays");
}

/// The operator package of B5: it asks for the capability `sql` (the `grants` fixture of the core).
const SQLUSER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ferrobase/tests/fixtures/grants/sqluser-1.0.0");

/// Runs `ferrobase package <args> --data <data> --json` (with `--app <app>` when given) and checks that it passed.
fn package(app: Option<&Path>, data: &Path, args: &[&str]) {
    let mut command = std::process::Command::new(ferrobase_bin());
    command.arg("package").args(args);
    if let Some(app) = app {
        command.arg("--app").arg(app);
    }
    let output = command.arg("--data").arg(data).arg("--json").output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "package {args:?}: {stdout}\n{stderr}");
}

/// B5 (prep D3): two orgs with equal files (the same operator package) and other grants get two build directories,
/// and each opens in a real shard with its own build. The twin: with equal grants they share one build.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b5_other_grants_give_two_builds_and_both_open() {
    let world = World::start(Setup { real: true, ..Setup::new(Mode::Direct) }).await;
    let sqluser = world.parent.path().join("sqluser-1.0.0");
    copy_tree(Path::new(SQLUSER), &sqluser);
    let spec = sqluser.canonicalize().unwrap().to_string_lossy().into_owned();
    let shard_dir = private_dir();
    let (_shard, _) = real_shard(shard_dir.path()).await;
    let client = ShardClient::new(shard_dir.path().join("config.sock"), Arc::clone(&world.timer));
    let open = |slug: &str, key: &BuildKey| {
        let runtime = runtime_dir(&world.root, slug);
        let set = serde_json::from_slice(&std::fs::read(runtime.join("set.json")).unwrap()).unwrap();
        OpenBody {
            org: slug.into(),
            app_dir: world.app.clone(),
            data: world.root.join("orgs").join(slug).join("data"),
            prebuilt: world.root.join("builds").join(key.as_str()),
            set,
            env_file: runtime.join("operator.env"),
        }
    };
    // Each org opens once, so that its database exists, and closes; then the offline install of the same operator
    // package into both, with its grant. Then beta's grant is revoked.
    for slug in ["acme", "beta"] {
        world.org(slug).await;
        let base = world.build(slug).await.unwrap();
        client.open(&open(slug, &base)).await.unwrap();
        client.close(slug, Duration::ZERO).await.unwrap();
        package(Some(&world.app), &world.root.join("orgs").join(slug).join("data"), &["install", &spec, "--grant-all"]);
    }
    let first = world.build("acme").await.unwrap();
    assert_eq!(world.build("beta").await.unwrap(), first, "equal files and equal grants: one build");

    package(None, &world.root.join("orgs/beta/data"), &["revoke", "sqluser:sql"]);
    let second = world.build("beta").await.unwrap();
    assert_ne!(second, first, "the grants of beta are in its inputs: another build");
    let dirs = world.build_dirs();
    assert!(dirs.contains(first.as_str()) && dirs.contains(second.as_str()), "{dirs:?}");
    client.open(&open("acme", &first)).await.unwrap();
    client.open(&open("beta", &second)).await.unwrap();
    let orgs: BTreeSet<String> = client.orgs(|_| true).await.unwrap().orgs.into_iter().map(|report| report.org).collect();
    assert_eq!(orgs, ["acme".to_string(), "beta".to_string()].into_iter().collect(), "both orgs open");
}

// ---------------------------------------------------------------------------------------------------------------------
// B3, B4, B7: the fake build.

/// B3 (ruling 49, checklist 31): a build that runs past `builds.seconds` and the grace is killed by the router on its
/// clock, fails with `build_failed`, and leaves no directory. The twin: a build within the time passes.
#[tokio::test]
async fn b3_a_build_over_its_time_limit_is_killed() {
    let mut world = World::start(Setup { builds: "seconds = 60", ..Setup::new(Mode::Direct) }).await;
    world.org("acme").await;
    let _gate = world.gate("acme");
    let builds = world.builds.clone();
    let (store, app) = (world.store.clone(), world.app.clone());
    let task = ferrobase_spawn::spawn(async move { build_of(&builds, &store, &app, "acme").await });
    world.event(|event| *event == BuildEvent::Running { slug: "acme".into() }).await;
    world.clock.advance(Duration::from_secs(60) + KILL_GRACE);
    let result = tokio::time::timeout(HANG_GUARD, task).await.expect("the kill ends the build").unwrap();
    match result {
        Err(error) => assert_eq!(error.code(), BUILD_FAILED, "{error:?}"),
        Ok(key) => panic!("the build passed: {key}"),
    }
    assert_eq!(world.build_dirs(), BTreeSet::new(), "no directory is left");
    assert_eq!(world.store.org_by_slug("acme").await.unwrap().unwrap().build_key, None);

    // The twin: with no gate the build ends before its limit.
    std::fs::remove_file(world.gates.join("acme")).unwrap();
    let key = world.build("acme").await.unwrap();
    assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect());

    // A build that fails gives its own code, and no directory.
    std::fs::write(world.gates.join("fail-acme"), "").unwrap();
    let failed = world.build("acme").await.unwrap_err();
    assert_eq!(failed.code(), "compile_error");
    assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect());
}

/// B4 (ruling 10, checklist 5): the sweep deletes a build that no org names after `builds.keepDays` on the clock, and
/// only when no open org uses it. The twins: a named build stays, and an unnamed build stays before its time.
#[tokio::test]
async fn b4_the_sweep_deletes_an_unnamed_build_after_keep_days() {
    let world = World::start(Setup { builds: "keepDays = 2", ..Setup::new(Mode::Direct) }).await;
    world.org("acme").await;
    world.org("beta").await;
    world.inputs("acme", &json!({"v": 1}));
    let old = world.build("acme").await.unwrap();
    world.inputs("acme", &json!({"v": 2}));
    let unnamed_at = world.clock.now_ms();
    let new = world.build("acme").await.unwrap();
    let named = world.build("beta").await.unwrap();
    assert_eq!(world.build_dirs(), [&old, &new, &named].into_iter().map(ToString::to_string).collect());

    let keep = Duration::from_secs(2 * 24 * 60 * 60);
    world.clock.set(unnamed_at + i64::try_from(keep.as_millis()).unwrap() - 1);
    assert_eq!(world.builds.sweep(world.clock.now_ms()).await.unwrap(), Vec::<BuildKey>::new(), "not before keepDays");
    world.clock.advance(Duration::from_millis(1));
    let used = world.builds.in_use(&old).unwrap();
    assert_eq!(world.builds.sweep(world.clock.now_ms()).await.unwrap(), Vec::<BuildKey>::new(), "a build in use stays");
    drop(used);
    assert_eq!(world.builds.sweep(world.clock.now_ms()).await.unwrap(), vec![old.clone()]);
    assert_eq!(world.build_dirs(), [&new, &named].into_iter().map(ToString::to_string).collect(), "no tmp-<n> is left");

    // The twin: named builds stay at any time.
    world.clock.advance(keep * 10);
    assert_eq!(world.builds.sweep(world.clock.now_ms()).await.unwrap(), Vec::<BuildKey>::new());
    assert_eq!(world.build_dirs(), [&new, &named].into_iter().map(ToString::to_string).collect());
}

/// B7 (ruling 55, checklist 27): with `builds.concurrency = 2` two builds run at once (the twin), and a third build or
/// a package job waits until one of them ends.
#[tokio::test]
async fn b7_builds_and_package_jobs_share_the_pool() {
    let mut world = World::start(Setup { builds: "concurrency = 2", ..Setup::new(Mode::Direct) }).await;
    let mut tasks = Vec::new();
    let mut gates = Vec::new();
    for slug in ["a1", "a2", "a3"] {
        world.org(slug).await;
        gates.push(world.gate(slug));
    }
    for slug in ["a1", "a2"] {
        let (builds, store, app) = (world.builds.clone(), world.store.clone(), world.app.clone());
        tasks.push(ferrobase_spawn::spawn(async move { build_of(&builds, &store, &app, slug).await }));
    }
    let mut running = BTreeSet::new();
    while running.len() < 2 {
        if let BuildEvent::Running { slug } = world.event(|event| matches!(event, BuildEvent::Running { .. })).await {
            running.insert(slug);
        }
    }
    assert_eq!(running, ["a1".to_string(), "a2".to_string()].into_iter().collect(), "two builds run at once");
    tokio::select! {
        biased;
        _ = world.builds.job_permit() => panic!("a package job got a place while two builds run"),
        () = std::future::ready(()) => {}
    }
    let (builds, store, app) = (world.builds.clone(), world.store.clone(), world.app.clone());
    tasks.push(ferrobase_spawn::spawn(async move { build_of(&builds, &store, &app, "a3").await }));
    world.event(|event| *event == BuildEvent::Waiting { slug: "a3".into() }).await;
    gates[0].open().await;
    let next = world.event(|event| matches!(event, BuildEvent::Ended { .. } | BuildEvent::Running { .. })).await;
    assert_eq!(next, BuildEvent::Ended { slug: "a1".into() }, "the third build runs only after one ends");
    world.event(|event| *event == BuildEvent::Running { slug: "a3".into() }).await;
    gates[1].open().await;
    gates[2].open().await;
    for task in tasks {
        tokio::time::timeout(HANG_GUARD, task).await.unwrap().unwrap().unwrap();
    }
    let permit = tokio::time::timeout(HANG_GUARD, world.builds.job_permit()).await.expect("a place is free after the builds");
    drop(permit);
}

// ---------------------------------------------------------------------------------------------------------------------
// B6: the change of owner of an org tree.

/// B6 (ruling 27; checklist 9, 46, 53): `Privileged::give` of an org tree in both modes: the plan lists each entry once;
/// a planted link is changed with no follow (its target keeps its mode and its change time); a hard-linked file and a
/// special file stop the walk with `bad_path` and change nothing (the twin: the walk passes once they go). An owner
/// outside the router's uid and the range needs root: RU4.
#[tokio::test]
async fn b6_give_of_an_org_tree() {
    for mode in [Mode::Direct, Mode::Helper] {
        let world = World::start(Setup::new(mode)).await;
        let org = world.root.join("orgs/acme");
        std::fs::create_dir_all(org.join("data/d")).unwrap();
        std::fs::write(org.join("data/f"), "f").unwrap();
        std::fs::write(org.join("data/d/g"), "g").unwrap();
        let outside = world.parent.path().join("outside.txt");
        std::fs::write(&outside, "x").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&outside, org.join("data/l")).unwrap();
        let before = std::fs::metadata(&outside).unwrap();

        let (uid, gid) = (nix::unistd::geteuid().as_raw(), nix::unistd::getegid().as_raw());
        let ids = UidMap { root_uid: uid, router_uid: uid, router_gid: gid, range: None, own: Some((uid, gid)) };
        let paths: Vec<String> = uids::plan(&open_root(&world.root).unwrap(), &GiveTarget::Org("acme".into()), &ids)
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        let unique: BTreeSet<String> = paths.iter().cloned().collect();
        assert_eq!(paths.len(), unique.len(), "{mode:?}: each entry once: {paths:?}");
        let want: BTreeSet<String> = ["data", "data/d", "data/d/g", "data/f", "data/l"].into_iter().map(String::from).collect();
        assert_eq!(unique.into_iter().filter(|path| !path.is_empty()).collect::<BTreeSet<_>>(), want, "{mode:?}");

        let to = if mode == Mode::Helper { Owner::Slot(0) } else { Owner::Router };
        let plan = world.privileged.give(GiveTarget::Org("acme".into()), to).await.unwrap();
        assert_eq!(plan.target, "orgs/acme");
        let after = std::fs::metadata(&outside).unwrap();
        assert_eq!(mode_of(&outside), 0o644, "{mode:?}: the target of the link keeps its mode");
        assert_eq!((after.ctime(), after.ctime_nsec()), (before.ctime(), before.ctime_nsec()), "{mode:?}: no change of the link target");
        world.privileged.give(GiveTarget::Org("acme".into()), Owner::Router).await.unwrap();

        // A hard-linked file stops the walk; nothing changes. The twin: the walk passes once the second name goes.
        std::fs::hard_link(org.join("data/f"), org.join("data/twice")).unwrap();
        std::fs::set_permissions(&org, std::fs::Permissions::from_mode(0o750)).unwrap();
        let refused = world.privileged.give(GiveTarget::Org("acme".into()), to).await;
        assert!(matches!(refused, Err(PrivError::Code(Code::BadPath))), "{mode:?}: {refused:?}");
        assert_eq!(mode_of(&org), 0o750, "{mode:?}: a refused walk changes nothing");
        std::fs::remove_file(org.join("data/twice")).unwrap();
        world.privileged.give(GiveTarget::Org("acme".into()), Owner::Router).await.unwrap();

        // A special file (a FIFO) stops the walk; the twin passes once it goes.
        nix::unistd::mkfifo(&org.join("data/pipe"), nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
        let refused = world.privileged.give(GiveTarget::Org("acme".into()), to).await;
        assert!(matches!(refused, Err(PrivError::Code(Code::BadPath))), "{mode:?}: {refused:?}");
        std::fs::remove_file(org.join("data/pipe")).unwrap();
        world.privileged.give(GiveTarget::Org("acme".into()), Owner::Router).await.unwrap();
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// B8: the order of the privileged steps.

/// The name of a request of a build, with its fields that the order check reads.
fn step(request: &Request) -> Option<String> {
    match request {
        Request::MakeBuildDir { n, slot } => Some(format!("makeBuildDir {n} slot {slot}")),
        Request::Give { target, to } => Some(format!("give {target:?} to {to:?}")),
        Request::Spawn { form: SpawnForm::Build { n, slot, limits, .. }, .. } => {
            Some(format!("spawn build {n} slot {slot:?} limits {limits:?}"))
        }
        Request::SealBuild { n, max_mb } => Some(format!("sealBuild {n} maxMb {max_mb}")),
        Request::DeleteBuild { name } => Some(format!("deleteBuild {}", name.dir_name())),
        _ => None,
    }
}

/// B8 (rulings 43, 49; checklist 73, C2): with the in-process helper the requests of a build come in the order
/// `MakeBuildDir`, `Give(Org, Slot(job))`, `Spawn(Build)`, `SealBuild`, `Give(Org, Router)`, all on one slot, and the
/// `Spawn` carries the limits of `[builds]` when a cgroup root is set. The twin: a `Give` that fails gives no `Spawn`.
#[tokio::test]
async fn b8_the_steps_of_a_build_in_order() {
    let cgroups = private_dir();
    let mut world = World::start(Setup {
        builds: "memoryMb = 64\npids = 100\ncpu = 40",
        cgroup_root: Some(cgroups.path()),
        record: true,
        ..Setup::new(Mode::Helper)
    })
    .await;
    let mut requests = world.requests.take().unwrap();
    while requests.try_recv().is_ok() {}
    world.org("acme").await;
    let mut gate = world.gate("acme");
    let mut start = world.started("acme");
    let (builds, store, app) = (world.builds.clone(), world.store.clone(), world.app.clone());
    let task = ferrobase_spawn::spawn(async move { build_of(&builds, &store, &app, "acme").await });
    start.wait().await;
    let made: Vec<PathBuf> = std::fs::read_dir(cgroups.path()).unwrap().map(|entry| entry.unwrap().path()).collect();
    let [cgroup] = made.as_slice() else { panic!("one cgroup: {made:?}") };
    std::fs::write(cgroup.join("cgroup.events"), "populated 0\nfrozen 0\n").unwrap();
    gate.open().await;
    let key = tokio::time::timeout(HANG_GUARD, task).await.unwrap().unwrap().unwrap();
    assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect());
    let mut steps = Vec::new();
    while let Ok(request) = requests.try_recv() {
        steps.extend(step(&request));
    }
    let limits = Limits { memory_mb: 64, pids: 100, cpu: 40 };
    let org = GiveTarget::Org("acme".into());
    assert_eq!(
        steps,
        vec![
            "makeBuildDir 1 slot 0".to_string(),
            format!("give {org:?} to {:?}", Owner::Slot(0)),
            format!("spawn build 1 slot Some(0) limits {:?}", Some(limits)),
            "sealBuild 1 maxMb 2048".to_string(),
            format!("give {org:?} to {:?}", Owner::Router),
        ]
    );

    // The twin: a hard-linked file in the org tree: the `Give` fails, no `Spawn` goes out, and no directory stays.
    world.org("beta").await;
    std::fs::create_dir_all(world.root.join("orgs/beta/data")).unwrap();
    std::fs::write(world.root.join("orgs/beta/data/x"), "x").unwrap();
    std::fs::hard_link(world.root.join("orgs/beta/data/x"), world.root.join("orgs/beta/data/y")).unwrap();
    let failed = tokio::time::timeout(HANG_GUARD, world.build("beta")).await.expect("the failed build ends").unwrap_err();
    assert!(matches!(failed, BuildError::Privileged(PrivError::Code(Code::BadPath))), "{failed:?}");
    let mut steps = Vec::new();
    while let Ok(request) = requests.try_recv() {
        steps.extend(step(&request));
    }
    assert!(steps.iter().all(|step| !step.starts_with("spawn")), "no spawn after a failed give: {steps:?}");
    assert!(steps.iter().any(|step| step.starts_with("give") && step.contains("Org(\"beta\")")), "the give was tried: {steps:?}");
    assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect(), "the tmp directory of the failed build went");
}

// ---------------------------------------------------------------------------------------------------------------------
// B9: the seal does not trust `build.json`.

/// Makes the output `builds/tmp-<n>/out/` of a build that the test writes by hand, and gives its path.
fn out_dir(root: &Path, n: u32) -> PathBuf {
    let dir = root.join("builds").join(format!("tmp-{n}")).join(BUILD_OUT);
    std::fs::create_dir(&dir).unwrap();
    dir
}

/// Seals a tree with the files `files` (path, text) and a `build.json` that claims [`FAKE_ID`] and `inputs`, as the
/// build number `n`.
async fn seal_tree(world: &World, n: u32, files: &[(&str, &str)], inputs: &Value) -> Result<BuildKey, PrivError> {
    world.privileged.make_build_dir(n, 0).await?;
    let dir = out_dir(&world.root, n);
    std::fs::write(dir.join("build.json"), json!({"buildId": FAKE_ID, "formatVersion": 1, "inputs": inputs}).to_string()).unwrap();
    for (path, text) in files {
        std::fs::write(dir.join(path), text).unwrap();
    }
    world.privileged.seal_build(n, world.settings.builds.max_mb).await.map(|sealed| sealed.key)
}

/// B9 (the carried finding of the Task 3b review): a job that writes a `build.json` with the build id and the inputs
/// of another build, and other files, cannot take the key of that build: the seal names a build by the hash of its
/// sealed tree, so the honest build keeps its files. The twin: an equal tree gets the same key, and the new copy goes.
#[tokio::test]
async fn b9_a_forged_build_json_cannot_claim_the_key_of_another_build() {
    let world = World::start(Setup::new(Mode::Direct)).await;
    let inputs = json!({"packages": [{"name": "demo"}]});
    let honest = seal_tree(&world, 1, &[("app.js", "honest")], &inputs).await.unwrap();
    assert_ne!(honest.as_str().get(..64), Some(FAKE_ID), "the key does not take the claimed build id");
    let claimed = BuildKey::of(FAKE_ID, &inputs).unwrap();
    assert_eq!(honest.as_str().get(65..), claimed.as_str().get(65..), "the key keeps the hash of the inputs");

    let forged = seal_tree(&world, 2, &[("app.js", "forged")], &inputs).await.unwrap();
    assert_ne!(forged, honest, "a forged build.json gets the key of its own tree");
    let honest_dir = world.root.join("builds").join(honest.as_str());
    assert_eq!(std::fs::read_to_string(honest_dir.join("app.js")).unwrap(), "honest", "the honest build keeps its files");

    // The twin: an equal tree has the same key; the new copy is dropped.
    let again = seal_tree(&world, 3, &[("app.js", "honest")], &inputs).await.unwrap();
    assert_eq!(again, honest);
    assert_eq!(world.build_dirs(), [honest.to_string(), forged.to_string()].into_iter().collect());

    // The delete of a sealed build leaves nothing.
    world.privileged.delete_build(BuildName::Key(forged)).await.unwrap();
    assert_eq!(world.build_dirs(), [honest.to_string()].into_iter().collect());
}

// ---------------------------------------------------------------------------------------------------------------------
// B10-B13: the bounds of the seal and of the sweep (fix round 1).

/// Makes `builds/tmp-<n>/` with a `build.json` and a sparse file `big.bin` of `size` bytes, and seals it with the
/// `builds.maxMb` of the settings.
async fn seal_sparse(world: &World, n: u32, size: u64) -> Result<BuildKey, PrivError> {
    world.privileged.make_build_dir(n, 0).await?;
    let dir = out_dir(&world.root, n);
    std::fs::write(dir.join("build.json"), json!({"buildId": FAKE_ID, "inputs": {"app": "one"}}).to_string()).unwrap();
    std::fs::File::create(dir.join("big.bin")).unwrap().set_len(size).unwrap();
    world.privileged.seal_build(n, world.settings.builds.max_mb).await.map(|sealed| sealed.key)
}

/// B10 (fix round 1, I1): the seal bounds the sum of the file sizes of a tree by `builds.maxMb`, with the sizes of the
/// lock: a sparse file over the bound is `limit`, in both modes. The twin: a file under the bound seals. With the
/// default bound (2048 MiB) a sparse file of 3 GiB is `limit` too.
#[tokio::test]
async fn b10_the_seal_bounds_the_size_of_a_tree() {
    for mode in [Mode::Direct, Mode::Helper] {
        let world = World::start(Setup { builds: "maxMb = 1", ..Setup::new(mode) }).await;
        assert_eq!(world.settings.builds.max_mb, 1);
        let over = seal_sparse(&world, 1, 2 << 20).await;
        assert!(matches!(over, Err(PrivError::Code(Code::Limit))), "{mode:?}: {over:?}");
        world.privileged.delete_build(BuildName::Tmp(1)).await.unwrap();
        assert_eq!(world.build_dirs(), BTreeSet::new(), "{mode:?}");

        // The twin: under the bound the tree seals.
        let key = seal_sparse(&world, 2, 512 << 10).await.unwrap();
        assert_eq!(std::fs::metadata(world.root.join("builds").join(key.as_str()).join("big.bin")).unwrap().len(), 512 << 10);
        assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect(), "{mode:?}");
    }
    let world = World::start(Setup::new(Mode::Direct)).await;
    assert_eq!(world.settings.builds.max_mb, 2048);
    let over = seal_sparse(&world, 1, 3 << 30).await;
    assert!(matches!(over, Err(PrivError::Code(Code::Limit))), "{over:?}");
}

/// B10 (fix round 1, I1): a tree with more than `MAX_SEAL_ENTRIES` entries is `limit`. The twin is B10's tree under
/// the bound.
#[tokio::test]
async fn b10_the_seal_bounds_the_entries_of_a_tree() {
    let world = World::start(Setup::new(Mode::Direct)).await;
    world.privileged.make_build_dir(1, 0).await.unwrap();
    let dir = out_dir(&world.root, 1);
    std::fs::write(dir.join("build.json"), json!({"buildId": FAKE_ID, "inputs": {}}).to_string()).unwrap();
    for i in 0..MAX_SEAL_ENTRIES {
        std::fs::File::create(dir.join(format!("f{i}"))).unwrap();
    }
    let over = world.privileged.seal_build(1, world.settings.builds.max_mb).await;
    assert!(matches!(over, Err(PrivError::Code(Code::Limit))), "{over:?}");
}

/// B14 (fix round 2): the helper does not take a `maxMb` above `MAX_SEAL_MB` from the router: `limit`, and the tree is
/// not read (it stays `tmp-<n>`). The twin: `MAX_SEAL_MB` itself seals. `builds.maxMb` above it does not parse.
#[tokio::test]
async fn b14_the_helper_caps_the_max_mb_of_a_seal() {
    let world = World::start(Setup::new(Mode::Helper)).await;
    world.privileged.make_build_dir(1, 0).await.unwrap();
    let dir = world.root.join("builds/tmp-1");
    std::fs::write(out_dir(&world.root, 1).join("build.json"), json!({"buildId": FAKE_ID, "inputs": {}}).to_string()).unwrap();
    let over = world.privileged.seal_build(1, MAX_SEAL_MB + 1).await;
    assert!(matches!(over, Err(PrivError::Code(Code::Limit))), "{over:?}");
    assert_eq!(world.build_dirs(), ["tmp-1".to_string()].into_iter().collect());
    assert_eq!(mode_of(&dir), 0o700, "a refused request locks nothing");
    let key = world.privileged.seal_build(1, MAX_SEAL_MB).await.unwrap().key;
    assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect());

    let text = |max: u64| {
        format!(
            "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"/usr/local/bin/ferrobase\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n[builds]\nmaxMb = {max}\n"
        )
    };
    assert!(RouterSettings::parse(world.root.clone(), &text(MAX_SEAL_MB + 1)).is_err());
    assert_eq!(RouterSettings::parse(world.root.clone(), &text(MAX_SEAL_MB)).unwrap().builds.max_mb, MAX_SEAL_MB);
}

/// B18 (the root run of the cgroup check): a real first build writes only inside the `builds/tmp-<n>/` that the helper
/// made for its slot. The root twin is RU8 in `tests/root_uid.rs`, where the job runs as a slot uid and cannot write in
/// `builds/` (of root, 0711).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b18_a_real_build_writes_only_inside_its_tmp_dir() {
    let world = World::start(Setup { real: true, builds_read_only: true, ..Setup::new(Mode::Helper) }).await;
    world.org("acme").await;
    let key = world.build("acme").await.unwrap();
    assert_eq!(world.build_dirs(), [key.to_string()].into_iter().collect(), "one sealed build, no tmp-<n>");
    let dir = world.root.join("builds").join(key.as_str());
    assert_eq!(mode_of(&dir), 0o555);
    assert!(dir.join("build.json").is_file(), "the build is at the top of builds/<key>/");
}

/// B15 (fix round 2): the seal stops the read of a directory at the entry bound (lowered to 10 through the test seam,
/// so that no test makes millions of files): 11 entries are `limit`. The twin: 10 entries seal.
#[tokio::test]
async fn b15_the_seal_stops_at_the_entry_bound() {
    let world = World::start(Setup::new(Mode::Direct)).await;
    let direct = Direct::with(&world.root, &world.settings.ferrobase_bin, None, Arc::clone(&world.timer)).unwrap().with_seal_entries(10);
    let direct = Privileged::Direct(direct);
    // (n, files at the top, files in the directory `d`, sealed): the bound counts the entries of the whole tree, so 11
    // entries on two levels are refused too (fix round 3), and exactly 10 seal.
    for (n, top, below, sealed) in
        [(1, 10, 0, false), (2, 9, 0, true), (3, 0, 9, false), (4, 0, 8, true), (5, 4, 5, false), (6, 4, 4, true)]
    {
        direct.make_build_dir(n, 0).await.unwrap();
        let dir = out_dir(&world.root, n);
        std::fs::write(dir.join("build.json"), json!({"buildId": FAKE_ID, "inputs": {"n": n}}).to_string()).unwrap();
        for i in 0..top {
            std::fs::write(dir.join(format!("f{i}")), format!("{i}")).unwrap();
        }
        let mut entries = 1 + top;
        if below > 0 {
            std::fs::create_dir(dir.join("d")).unwrap();
            for i in 0..below {
                std::fs::write(dir.join("d").join(format!("g{i}")), format!("{i}")).unwrap();
            }
            entries += 1 + below;
        }
        let result = direct.seal_build(n, world.settings.builds.max_mb).await;
        if sealed {
            assert_eq!(entries, 10);
            result.unwrap();
        } else {
            assert_eq!(entries, 11);
            assert!(matches!(result, Err(PrivError::Code(Code::Limit))), "tmp-{n}, {entries} entries: {result:?}");
            direct.delete_build(BuildName::Tmp(n)).await.unwrap();
        }
    }
}

/// B16 (fix round 3): a build that another org still names is not marked unnamed when one org leaves it, so its
/// `keepDays` run from the time that the last org leaves it. The twin: it goes `keepDays` after that time.
#[tokio::test]
async fn b16_a_build_that_another_org_names_is_not_unnamed() {
    let world = World::start(Setup { builds: "keepDays = 2", ..Setup::new(Mode::Direct) }).await;
    world.org("acme").await;
    world.org("beta").await;
    let shared = world.build("acme").await.unwrap();
    assert_eq!(world.build("beta").await.unwrap(), shared, "equal builds share a key");
    world.inputs("acme", &json!({"v": "acme"}));
    let acme = world.build("acme").await.unwrap();
    assert_eq!(world.store.unnamed_builds().await.unwrap(), std::collections::BTreeMap::new(), "beta still names it");

    let day = i64::try_from(Duration::from_secs(24 * 60 * 60).as_millis()).unwrap();
    world.clock.set(world.clock.now_ms() + day);
    let left_at = world.clock.now_ms();
    world.inputs("beta", &json!({"v": "beta"}));
    let beta = world.build("beta").await.unwrap();
    let marked: Vec<(String, i64)> = world.store.unnamed_builds().await.unwrap().into_iter().collect();
    assert_eq!(marked, vec![(shared.to_string(), left_at)], "unnamed from the time the last org left it");

    world.clock.set(left_at + 2 * day - 1);
    assert_eq!(world.builds.sweep(world.clock.now_ms()).await.unwrap(), Vec::<BuildKey>::new(), "not before keepDays");
    world.clock.set(left_at + 2 * day);
    assert_eq!(world.builds.sweep(world.clock.now_ms()).await.unwrap(), vec![shared]);
    assert_eq!(world.build_dirs(), [acme.to_string(), beta.to_string()].into_iter().collect());
}

/// B6 (A8): the remove of a tree reads a directory in batches of at most `REMOVE_BATCH` names, so a directory with very
/// many entries takes no more memory than one batch; a directory with more entries than one batch is still removed
/// whole, with a directory below it.
#[test]
fn b6_the_remove_of_a_large_directory_reads_it_in_batches() {
    let dir = private_dir();
    let big = dir.path().join("big");
    std::fs::create_dir(&big).unwrap();
    for n in 0..fsat::REMOVE_BATCH + 5 {
        std::fs::write(big.join(format!("f{n}")), b"x").unwrap();
    }
    std::fs::create_dir(big.join("sub")).unwrap();
    std::fs::write(big.join("sub/inner"), b"y").unwrap();
    let parent = std::os::fd::OwnedFd::from(std::fs::File::open(dir.path()).unwrap());
    // Each read has its own descriptor: a descriptor that a read used is not at the start of the directory.
    let open = || fsat::open_dir(&parent, std::ffi::OsStr::new("big")).unwrap();
    assert_eq!(fsat::names_first(&open(), fsat::REMOVE_BATCH).unwrap().len(), fsat::REMOVE_BATCH, "one batch at most");
    assert_eq!(fsat::names_first(&open(), usize::MAX).unwrap().len(), fsat::REMOVE_BATCH + 6, "the twin: each name");
    let largest = fsat::remove_tree_largest_batch(&parent, std::ffi::OsStr::new("big")).unwrap();
    assert!(largest <= fsat::REMOVE_BATCH, "the remove read at most one batch at a time: {largest}");
    assert!(!big.exists(), "the whole tree is gone");
}

/// B11 (fix round 1, I1): the hash of a file of a seal reads exactly the size of the lock: a file that gives more bytes
/// (a process that still appends) or fewer is refused. The twin: the size of the file passes.
#[test]
fn b11_the_hash_of_a_file_reads_exactly_its_size() {
    use sha2::Digest as _;
    let dir = private_dir();
    let path = dir.path().join("f");
    std::fs::write(&path, b"0123456789").unwrap();
    let open = || std::os::fd::OwnedFd::from(std::fs::File::open(&path).unwrap());
    let want: [u8; 32] = sha2::Sha256::digest(b"0123456789").into();
    assert_eq!(fsat::sha256_exact(open(), 10).unwrap(), want);
    for size in [0, 5, 9, 11, 20] {
        let refused = fsat::sha256_exact(open(), size);
        assert!(matches!(&refused, Err(error) if error.kind() == std::io::ErrorKind::InvalidData), "size {size}: {refused:?}");
    }
}

/// Builds `old` and then `new` for the org `acme` (other inputs), so that `old` is unnamed from the time it gives.
async fn old_and_new(world: &World) -> (BuildKey, BuildKey, i64) {
    world.org("acme").await;
    world.inputs("acme", &json!({"v": 1}));
    let old = world.build("acme").await.unwrap();
    world.inputs("acme", &json!({"v": 2}));
    let unnamed_at = world.clock.now_ms();
    let new = world.build("acme").await.unwrap();
    (old, new, unnamed_at)
}

/// B12 (fix round 1, checklist 5): while the sweep deletes a build, `in_use` of that build is `deleting` (the sweep
/// marks it in the step that checks that it is not in use). The twin: another build is used at the same time, and the
/// mark goes when the delete ends.
#[tokio::test]
async fn b12_a_build_that_the_sweep_deletes_cannot_be_used() {
    let mut world = World::start(Setup { builds: "keepDays = 1", ..Setup::new(Mode::Direct) }).await;
    let (old, new, _) = old_and_new(&world).await;
    world.clock.advance(Duration::from_secs(24 * 60 * 60));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    world.builds.set_sweep_gate(Some(Arc::clone(&gate)));
    let (builds, now) = (world.builds.clone(), world.clock.now_ms());
    let sweep = ferrobase_spawn::spawn(async move { builds.sweep(now).await });
    world.event(|event| *event == BuildEvent::Deleting { key: old.clone() }).await;
    let refused = world.builds.in_use(&old);
    assert!(matches!(refused, Err(BuildError::Deleting)), "{refused:?}");
    // The order (round 2 of the macOS fix): the delete makes the top of the build writable for its owner before its
    // rename out of the store, so it must come after the mark. Here the mark is set and no use can begin, and the
    // build under its store name is still read-only.
    let store_dir = world.root.join("builds").join(old.as_str());
    assert_eq!(std::fs::symlink_metadata(&store_dir).unwrap().permissions().mode() & 0o7777, 0o555, "sealed until the delete");
    let used = world.builds.in_use(&new).unwrap();
    gate.add_permits(1);
    let deleted = tokio::time::timeout(HANG_GUARD, sweep).await.expect("the sweep ends").unwrap().unwrap();
    assert_eq!(deleted, vec![old.clone()]);
    assert_eq!(world.build_dirs(), [new.to_string()].into_iter().collect());
    drop(used);
    drop(world.builds.in_use(&old).expect("the mark goes after the delete"));
}

/// The builds of `world` after a restart of the router: the same settings, store and root.
async fn restarted(world: &World) -> Builds {
    Builds::start(
        Arc::clone(&world.settings),
        Arc::clone(&world.privileged),
        world.shards.clone(),
        world.store.clone(),
        Arc::clone(&world.timer),
    )
    .await
    .unwrap()
}

/// B13 (fix round 1): the time at which a build became unnamed is in the store, so a restart between that time and
/// `builds.keepDays` does not move the delete. The twin: the named build stays after the restarts.
#[tokio::test]
async fn b13_a_restart_keeps_the_time_since_a_build_is_unnamed() {
    let world = World::start(Setup { builds: "keepDays = 2", ..Setup::new(Mode::Direct) }).await;
    let (old, new, unnamed_at) = old_and_new(&world).await;
    let keep = i64::try_from(Duration::from_secs(2 * 24 * 60 * 60).as_millis()).unwrap();
    world.clock.set(unnamed_at + keep / 2);
    let builds = restarted(&world).await;
    assert_eq!(builds.sweep(world.clock.now_ms()).await.unwrap(), Vec::<BuildKey>::new(), "not before keepDays");
    world.clock.set(unnamed_at + keep);
    let builds = restarted(&world).await;
    assert_eq!(builds.sweep(world.clock.now_ms()).await.unwrap(), vec![old], "keepDays after the first time it was unnamed");
    assert_eq!(world.build_dirs(), [new.to_string()].into_iter().collect(), "the named build stays");
    assert_eq!(world.store.unnamed_builds().await.unwrap(), std::collections::BTreeMap::new(), "no record of a deleted build");
}

// ---------------------------------------------------------------------------------------------------------------------
// D3: no child outlives its owner (ruling 57, checklist 76).

/// B17: a build whose run is cancelled while it waits at its gate (its caller goes away) is killed at once, in both
/// modes. The fake build ignores SIGTERM, so the stop of the dropped handle alone (SIGTERM, then SIGKILL after 15 s on
/// the test clock, which does not move) does not end it: only the kill of the cancel does.
#[tokio::test]
async fn b17_a_cancelled_build_is_killed() {
    for mode in [Mode::Direct, Mode::Helper] {
        let mut world = World::start(Setup::new(mode)).await;
        world.org("acme").await;
        let _gate = world.gate("acme");
        let mut started = world.started("acme");
        std::fs::write(world.gates.join("ignore-term-acme"), "").unwrap();
        let (builds, store, app) = (world.builds.clone(), world.store.clone(), world.app.clone());
        let task = ferrobase_spawn::spawn(async move { build_of(&builds, &store, &app, "acme").await });
        let pid = started.wait().await;
        task.abort();
        world.exited(pid).await;
        assert!(group_gone(pid), "{mode:?}: the process group of the cancelled build is gone");
    }
}

/// B18: the end of the runtime with the router objects (a test that ends or panics while a build waits at its gate, or
/// a router that ends with no stop) kills the build, in both modes: the task of the child owns it. The test holds the
/// gate open (no line, no end of the FIFO), so the build never ends by itself. This is how B7 left a build of `a2`
/// behind when it failed while that build waited.
#[test]
fn b18_the_end_of_the_runtime_kills_a_live_build() {
    for mode in [Mode::Direct, Mode::Helper] {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let (pid, _gate) = runtime.block_on(async {
            let world = World::start(Setup::new(mode)).await;
            world.org("acme").await;
            let gate = fifo(&world.gates.join("acme"));
            let mut started = world.started("acme");
            let (builds, store, app) = (world.builds.clone(), world.store.clone(), world.app.clone());
            drop(ferrobase_spawn::spawn(async move { build_of(&builds, &store, &app, "acme").await }));
            (started.wait().await, gate)
        });
        drop(runtime);
        #[cfg(target_os = "linux")]
        crate::common::assert_killed(pid);
        wait_child_gone(pid);
    }
}
