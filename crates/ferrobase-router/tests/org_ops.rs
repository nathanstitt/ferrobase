//! The create of an org, its package operations, its purge and its backup before a park (plan 9-2, Task 9: G1-G12).
//!
//! The tests run the router's parts (`Shards`, `Builds`, `Placement`, `Lifecycle`, `Idle`, `OrgOps`, `Admin`) in the
//! test's process over `Privileged::Direct` or over the in-process helper of ruling 41, on a `TestClock`. The children
//! are the real `ferrobase` behind a wrapper script: it writes each command line into the file `args` of its gates
//! directory, and it can fail a build or a package command, hold a build, or run a package command that ignores
//! SIGTERM. The app is a copy of the `ops` fixture of the core; the package specs are copies of its `extra` packages,
//! outside the root.
//!
//! A stop of the router is the drop of the runtime that ran it (G6, G9): the drop kills each child (ruling 57).
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes.
use std::{
    collections::BTreeSet,
    os::unix::fs::{FileTypeExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ferrobase_router::{
    admin::{Admin, AdminError, AdminHooks as _, AdminOp, PackageCommand},
    builds::{Builds, KILL_GRACE},
    forms::{SpawnForm, check_package},
    front::Front,
    helper::{self, GiveFault, HelperConfig, checks::HelloFields, wire::Request},
    idle::Idle,
    lifecycle::{Lifecycle, RouteState},
    packages::{OPERATION_DONE, OPERATION_RESTORED, OrgOps, copy_bound, copy_data, pre_op_dir},
    place::Placement,
    privileged::{Code, Direct, Expect, HelperClient, PrivError, Privileged, sha256_file},
    root::Root,
    settings::{COPY_MAX_MB_FACTOR, PrivMode, RouterSettings},
    store::{NewOrg, OrgChange, OrgStatus, Store},
    supervise::Shards,
    uids::{GiveTarget, Owner},
};
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _},
    net::unix::pipe,
    sync::mpsc,
};

use crate::common::{fake_bin, ferrobase_bin, private_dir, unlock_tree};

/// The first uid of the range of the in-process helper (`HelperConfig::for_test`).
const UID_BASE: u32 = 3_999_100;

/// The count of uids of the range of the in-process helper.
const UID_RANGE: u32 = 8;

/// The `ops` fixture of the core.
const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ferrobase/tests/fixtures/ops");

/// `builds.seconds` of the tests.
const SECONDS: u64 = 60;

/// The address of the first superuser.
const OWNER: &str = "owner@example.test";

/// The wrapper of the real `ferrobase` (see the module text). `GATES` and `REAL` are replaced.
const WRAPPER: &str = r#"gates=GATES
echo "$*" >> "$gates/args"
case "$1" in
build)
    if [ -f "$gates/fail-build" ]; then echo '{"ok":false,"error":{"code":"compile_error"}}'; exit 1; fi
    if [ -p "$gates/hold-build" ]; then echo started > "$gates/build-started"; read line < "$gates/hold-build"; fi ;;
package)
    if [ -f "$gates/fail-package" ]; then echo '{"ok":false,"error":{"code":"package_failed"}}'; exit 1; fi
    if [ -f "$gates/hang-package" ]; then
        trap '' TERM
        if [ -p "$gates/package-started" ]; then echo started > "$gates/package-started"; fi
        exec sleep 300
    fi ;;
esac
exec REAL "$@""#;

/// The mode of the privileged steps of a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Direct,
    Helper,
}

/// The router of a test.
struct World {
    parent: Arc<tempfile::TempDir>,
    root: PathBuf,
    gates: PathBuf,
    clock: TestClock,
    timer: Arc<dyn Timer>,
    settings: Arc<RouterSettings>,
    store: Store,
    lifecycle: Lifecycle,
    front: Front,
    idle: Idle,
    ops: OrgOps,
    admin: Admin,
    privileged: Arc<Privileged>,
    requests: Option<mpsc::UnboundedReceiver<Request>>,
    fault: GiveFault,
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

/// Copies the tree `from` into `to` (files and directories only).
fn copy_tree(from: &Path, to: &Path) {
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

/// Makes the FIFO `path` and opens it for read and write: the open does not wait for a peer.
fn fifo(path: &Path) -> std::fs::File {
    nix::unistd::mkfifo(path, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap()
}

impl World {
    /// A new router in `mode`.
    async fn start(mode: Mode) -> World {
        World::start_in(mode, Arc::new(private_dir()), true).await
    }

    /// The router in `parent`; with `fresh` it makes the root, the app, the specs and the wrapper first, else it is
    /// the next start of the router of that directory.
    async fn start_in(mode: Mode, parent: Arc<tempfile::TempDir>, fresh: bool) -> World {
        World::start_full(mode, parent, fresh, "").await
    }

    /// As [`World::start_in`], with the more lines `builds` of the table `[builds]`.
    async fn start_full(mode: Mode, parent: Arc<tempfile::TempDir>, fresh: bool, builds: &str) -> World {
        let root = parent.path().join("root");
        let gates = parent.path().join("gates");
        let app = parent.path().join("fixture").join("app");
        let bin = parent.path().join("ferrobase");
        if fresh {
            std::fs::create_dir(&gates).unwrap();
            copy_tree(Path::new(FIXTURE), &parent.path().join("fixture"));
            let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
            std::os::unix::fs::symlink(modules, app.join("node_modules")).unwrap();
            let body = WRAPPER.replace("GATES", &gates.display().to_string()).replace("REAL", &ferrobase_bin().display().to_string());
            fake_bin(parent.path(), "ferrobase", &body);
        }
        // The real shard gives its times on the clock of the system: the test clock starts there, so that an idle
        // time and a backup set compare with it.
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        let clock = TestClock::at(i64::try_from(since.as_millis()).unwrap());
        let timer: Arc<dyn Timer> = Arc::new(clock.clone());
        let mut shards = String::from("cap = 3\n");
        if mode == Mode::Helper {
            shards.push_str(&format!("uidBase = {UID_BASE}\nuidRange = {UID_RANGE}\n"));
        }
        let text = format!(
            "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"{}\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n\
             [apps]\none = \"{}\"\n\n[plans.basic]\nshared = true\nidleMinutes = 5\n\n\
             [plans.backed]\nshared = true\nidleMinutes = 5\n[plans.backed.set]\n\"backup.schedule\" = \"0 3 * * *\"\n\n\
             [shards]\n{shards}\n[builds]\nseconds = {SECONDS}\n{builds}\n",
            bin.display(),
            app.display(),
        );
        let settings = Arc::new(RouterSettings::parse(root.clone(), &text).unwrap());
        let fault = GiveFault::default();
        let (privileged, helper, requests) = match mode {
            Mode::Direct => {
                if fresh {
                    std::fs::create_dir(&root).unwrap();
                    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
                    private_file(&root.join("router.toml"), &text);
                }
                Root::check(&root, PrivMode::Direct).unwrap();
                (Privileged::Direct(Direct::with(&root, &bin, None, Arc::clone(&timer)).unwrap()), None, None)
            }
            Mode::Helper => {
                let (sender, receiver) = mpsc::unbounded_channel();
                let config = HelperConfig::for_test(&root, &bin).with_requests(sender).with_give_fault(fault.clone());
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
                (Privileged::Helper(client), Some(task), Some(receiver))
            }
        };
        if fresh {
            private_file(&root.join("operator.env"), "FERROBASE_TEST_VALUE=1\n");
        }
        let privileged = Arc::new(privileged);
        let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer)).unwrap();
        let store = Store::open_file(&parent.path().join("router.sqlite")).unwrap();
        let builds =
            Builds::start(Arc::clone(&settings), Arc::clone(&privileged), shards.clone(), store.clone(), Arc::clone(&timer)).await.unwrap();
        let placement = Placement::new(&settings, shards.clone(), [7; 32], Arc::clone(&timer));
        let lifecycle = Lifecycle::new(
            Arc::clone(&settings),
            store.clone(),
            placement.clone(),
            builds.clone(),
            Arc::clone(&privileged),
            shards.clone(),
            Arc::clone(&timer),
        );
        lifecycle.give_back_all().await.unwrap();
        let idle = Idle::new(lifecycle.clone(), placement, shards, store.clone(), Arc::clone(&settings), Arc::clone(&timer));
        let ops = OrgOps::new(lifecycle.clone(), store.clone(), builds, Arc::clone(&privileged), Arc::clone(&settings), Arc::clone(&timer));
        let admin = Admin::start(store.clone(), &settings, Arc::new(ops.clone()), Arc::clone(&timer)).await.unwrap();
        tokio::time::timeout(HANG_GUARD, ops.resume(admin.resume_purges())).await.expect("the resume ended");
        let front = Front::new(lifecycle.clone(), Arc::clone(&settings), Arc::clone(&timer));
        World {
            parent,
            root,
            gates,
            clock,
            timer,
            settings,
            store,
            lifecycle,
            front,
            idle,
            ops,
            admin,
            privileged,
            requests,
            fault,
            helper,
        }
    }

    /// The spec of the fixture package `name`: a copy outside the root.
    fn spec(&self, name: &str) -> String {
        let to = self.parent.path().join("specs").join(name);
        if !to.exists() {
            copy_tree(&Path::new(FIXTURE).join(name), &to);
        }
        to.canonicalize().unwrap().to_string_lossy().into_owned()
    }

    /// An admin op with the hang guard.
    async fn run(&self, op: AdminOp) -> Result<Value, AdminError> {
        tokio::time::timeout(HANG_GUARD, self.admin.run(op)).await.expect("the admin op ended")
    }

    /// `org create <slug> --plan <plan> --app one --owner-email OWNER`, which must pass.
    async fn create(&self, slug: &str, plan: &str) -> Value {
        self.run(create_op(slug, plan)).await.unwrap()
    }

    /// The HTTP status and body of `method path` (with the JSON `body`) of the org `slug`, through the router's front:
    /// the path of a client. The client is an in-memory stream with a loopback peer (no port).
    async fn http(&self, slug: &str, method: &str, path: &str, body: Option<&Value>) -> (u16, String) {
        let body = body.map(Value::to_string).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {slug}.example.test\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let (mut client, server) = tokio::io::duplex(1 << 16);
        ferrobase_spawn::spawn(self.front.clone().connection(server, "127.0.0.1:40000".parse().unwrap()));
        let exchange = async {
            client.write_all(head.as_bytes()).await.unwrap();
            client.write_all(body.as_bytes()).await.unwrap();
            let mut answer = Vec::new();
            client.read_to_end(&mut answer).await.unwrap();
            answer
        };
        let answer = String::from_utf8(tokio::time::timeout(HANG_GUARD, exchange).await.expect("the answer came")).unwrap();
        let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap();
        let body = answer.split_once("\r\n\r\n").map(|(_, body)| body.to_string()).unwrap_or_default();
        (status, body)
    }

    /// The body of `GET /api/extra/hello` of `slug`, or its status when it is not 200.
    async fn hello(&self, slug: &str) -> String {
        match self.http(slug, "GET", "/api/extra/hello", None).await {
            (200, body) => dechunk(&body),
            (status, _) => status.to_string(),
        }
    }

    /// The requests that the helper got since the last call.
    fn requests(&mut self) -> Vec<Request> {
        let receiver = self.requests.as_mut().unwrap();
        let mut taken = Vec::new();
        while let Ok(request) = receiver.try_recv() {
            taken.push(request);
        }
        taken
    }

    /// The operations of `slug`: (kind, state), in order.
    async fn operations(&self, slug: &str) -> Vec<(String, String)> {
        let id = self.store.org_by_slug(slug).await.unwrap().unwrap().id;
        self.store.operations(&id).await.unwrap().into_iter().map(|row| (row.kind, row.state)).collect()
    }

    /// The build key of `slug`.
    async fn build_key(&self, slug: &str) -> Option<String> {
        self.store.org_by_slug(slug).await.unwrap().unwrap().build_key
    }

    /// Makes the gate file `name`.
    fn gate(&self, name: &str) {
        std::fs::write(self.gates.join(name), "").unwrap();
    }
}

/// The body of a chunked answer, or `body` when it is not chunked.
fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let Some((size, after)) = rest.split_once("\r\n") else { return body.to_string() };
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else { return body.to_string() };
        if size == 0 {
            return out;
        }
        out.push_str(&after[..size]);
        rest = &after[size + 2..];
    }
}

/// `org create <slug>` of `plan`, the app `one` and the owner [`OWNER`].
fn create_op(slug: &str, plan: &str) -> AdminOp {
    AdminOp::OrgCreate { slug: slug.into(), plan: plan.into(), app: "one".into(), owner_email: OWNER.into() }
}

/// `org package <slug> <command> <specs>`.
fn package_op(slug: &str, command: PackageCommand, specs: &[&str]) -> AdminOp {
    AdminOp::OrgPackage {
        slug: slug.into(),
        command,
        specs: specs.iter().map(|spec| (*spec).to_string()).collect(),
        grants: vec![],
        grant_all: false,
        dry_run: false,
        allow_data_loss: false,
        files_gone: false,
    }
}

/// The token of the owner's answer: its own field, or the `token` of its link.
fn token_of(owner: &Value) -> String {
    if let Some(token) = owner["token"].as_str() {
        return token.to_string();
    }
    let link = owner["link"].as_str().expect("a link or a token");
    let (_, query) = link.split_once("token=").expect("the link holds its token");
    query.split('&').next().unwrap().to_string()
}

/// Each text of a captured log event: its message, its fields and the fields of its spans.
fn log_texts(capture: &ferrobase_testlog::Capturing) -> Vec<String> {
    let mut texts = Vec::new();
    for event in capture.all() {
        texts.push(event.message.clone());
        texts.extend(event.fields.values().cloned());
        texts.extend(event.spans.iter().flat_map(|(_, fields)| fields.values().cloned()));
    }
    texts
}

// ---------------------------------------------------------------------------------------------------------------------

/// G1 (ruling 21): create makes the row, the directories and the first build, opens the org, makes the first
/// superuser, and gives the one-time link in the answer only. The router's log (with the shard's output), the
/// `events` table and the command lines of the children hold no link, no token and no password. The link signs in
/// once.
#[tokio::test]
async fn g1_create_gives_the_link_only_in_the_answer() {
    let capture = ferrobase_testlog::Capturing::start();
    let world = World::start(Mode::Direct).await;
    let (tap, mut passwords) = mpsc::unbounded_channel();
    world.ops.tap_passwords(tap);
    let answer = world.create("acme", "basic").await;
    assert_eq!(answer["org"]["status"], "active", "{}", answer["org"]);
    assert!(answer["org"]["buildKey"].is_string());
    assert!(world.root.join("orgs/acme/data/db").is_dir(), "the open ran the migrations");
    assert!(matches!(world.lifecycle.route_state("acme"), RouteState::Open(_)));
    let owner = &answer["owner"];
    assert_eq!(owner["email"], OWNER);
    let token = token_of(owner);
    let password = passwords.try_recv().expect("the tap got the password");

    let mut secrets = vec![token.clone(), password];
    secrets.extend(owner["link"].as_str().map(str::to_string));
    let id = world.store.org_by_slug("acme").await.unwrap().unwrap().id;
    let mut texts = log_texts(&capture);
    texts.extend(world.store.events(&id).await.unwrap().into_iter().filter_map(|event| event.detail));
    texts.push(std::fs::read_to_string(world.gates.join("args")).unwrap());
    for text in &texts {
        for secret in &secrets {
            assert!(!text.contains(secret.as_str()), "a secret is in: {text}");
        }
    }

    // The link signs in once: its token sets a password once.
    let body = json!({ "token": token, "password": "a long new passphrase for the owner 42" });
    let first = world.http("acme", "POST", "/api/auth/password/reset/confirm", Some(&body)).await;
    assert_eq!(first.0, 204, "{first:?}");
    let again = world.http("acme", "POST", "/api/auth/password/reset/confirm", Some(&body)).await;
    assert_ne!(again.0, 204, "the token is used: {again:?}");
}

/// G2 (ruling 20): a package install closes the org, builds it, opens it, and the new route answers.
#[tokio::test]
async fn g2_a_package_install_opens_the_org_with_the_new_route() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    assert_eq!(world.hello("acme").await, "404", "no route before the install");
    let before = world.build_key("acme").await;
    let answer = world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
    assert_eq!(answer["operation"]["state"], OPERATION_DONE);
    assert_eq!(world.hello("acme").await, "extra 1.0.0");
    assert_ne!(world.build_key("acme").await, before, "a new build");
    assert_eq!(world.operations("acme").await, [("install".to_string(), OPERATION_DONE.to_string())]);
    assert!(!world.root.join("control/deploy/acme").read_dir().unwrap().any(|_| true), "the copy of a done operation goes");
}

/// G3 (ruling 20): an upgrade whose build fails restores the copy and opens the org with its old build: the old
/// route answers, the new one does not, and the answer gives the error.
#[tokio::test]
async fn g3_a_failed_build_restores_the_org() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
    let before = world.build_key("acme").await;
    world.gate("fail-build");
    let error = world.run(package_op("acme", PackageCommand::Upgrade, &[&world.spec("extra-1.1.0")])).await.unwrap_err();
    assert_eq!(error.code, "operation_failed", "{error}");
    assert!(error.message.contains("compile_error"), "{error}");
    assert_eq!(world.hello("acme").await, "extra 1.0.0", "the old route, not the new one");
    assert_eq!(world.build_key("acme").await, before, "the old build");
    assert_eq!(world.operations("acme").await.last().unwrap().1, OPERATION_RESTORED);
}

/// G4 and G10 (ruling 20, checklist 31): a package command over its time limit on the test clock is killed through
/// `Privileged::signal` (it ignores SIGTERM), the copy is restored, and the org opens with its old build. While it
/// runs, a second operation of the org is `busy`.
#[tokio::test]
async fn g4_g10_a_command_over_its_time_is_killed_and_a_second_operation_is_busy() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    let before = world.build_key("acme").await;
    world.gate("hang-package");
    let started = fifo(&world.gates.join("package-started"));
    let mut started = tokio::io::BufReader::new(pipe::Receiver::from_file(started).unwrap());
    let spec = world.spec("extra-1.0.0");
    let world = Arc::new(world);
    let first = {
        let (world, spec) = (Arc::clone(&world), spec.clone());
        ferrobase_spawn::spawn(async move { world.run(package_op("acme", PackageCommand::Install, &[&spec])).await })
    };
    let mut line = String::new();
    tokio::time::timeout(HANG_GUARD, started.read_line(&mut line)).await.expect("the command started").unwrap();

    // G4: busy, and the twin below (after the end) passes.
    let busy = world.run(package_op("acme", PackageCommand::Install, &[&spec])).await.unwrap_err();
    assert_eq!(busy.code, "busy");

    world.clock.advance(Duration::from_secs(SECONDS) + KILL_GRACE);
    let failed = tokio::time::timeout(HANG_GUARD, first).await.expect("the operation ended").unwrap().unwrap_err();
    assert!(failed.message.contains("command"), "{failed}");
    assert_eq!(world.build_key("acme").await, before);
    assert!(matches!(world.lifecycle.route_state("acme"), RouteState::Open(_)), "the org opens with its old build");
    assert_eq!(world.hello("acme").await, "404");

    std::fs::remove_file(world.gates.join("hang-package")).unwrap();
    world.run(package_op("acme", PackageCommand::Install, &[&spec])).await.unwrap();
    assert_eq!(world.hello("acme").await, "extra 1.0.0", "the twin: no other operation runs, so it passes");
}

/// G6 (ruling 20): a router that stops between the command and the build restores the org at its next start.
#[test]
fn g6_a_stop_between_the_command_and_the_build_restores_at_the_start() {
    let parent = Arc::new(private_dir());
    let first = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    // The hold of the build stays open until after the stop: its close would let the build go on.
    let hold = first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
        world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
        let hold = fifo(&world.gates.join("hold-build"));
        let started = fifo(&world.gates.join("build-started"));
        let mut started = tokio::io::BufReader::new(pipe::Receiver::from_file(started).unwrap());
        let spec = world.spec("extra-1.1.0");
        let world = Arc::new(world);
        let op = Arc::clone(&world);
        ferrobase_spawn::spawn(async move { op.run(package_op("acme", PackageCommand::Upgrade, &[&spec])).await });
        let mut line = String::new();
        tokio::time::timeout(HANG_GUARD, started.read_line(&mut line)).await.expect("the build started").unwrap();
        hold
    });
    // The stop: the drop of the runtime kills each child.
    drop(first);
    drop(hold);
    std::fs::remove_file(parent.path().join("gates/hold-build")).unwrap();
    let second = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        let operations = world.operations("acme").await;
        assert_eq!(operations.last().unwrap(), &("upgrade".to_string(), OPERATION_RESTORED.to_string()), "{operations:?}");
        assert!(world.store.open_operations().await.unwrap().is_empty());
        assert_eq!(world.hello("acme").await, "extra 1.0.0");
    });
}

/// G7 (ruling 20): an open that fails after a good build restores too.
#[tokio::test]
async fn g7_a_failed_open_after_a_good_build_restores() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
    let before = world.build_key("acme").await;
    world.ops.fail_next_open();
    let error = world.run(package_op("acme", PackageCommand::Upgrade, &[&world.spec("extra-1.1.0")])).await.unwrap_err();
    assert!(error.message.contains("open"), "{error}");
    assert_eq!(world.build_key("acme").await, before);
    assert_eq!(world.hello("acme").await, "extra 1.0.0");
}

/// G8 (ruling 20): a spec path inside the root and an argument that is not one of ruling 20 are refused by the router,
/// and in `Helper` mode again by the helper. The twin: a path outside passes. The copy does not follow a planted link,
/// and it lands below `control/deploy/<slug>/`.
#[tokio::test]
async fn g8_the_router_and_the_helper_refuse_a_spec_inside_the_root() {
    let mut world = World::start(Mode::Helper).await;
    world.create("acme", "basic").await;
    let inside = world.root.join("orgs/acme/data");
    let refused = world.run(package_op("acme", PackageCommand::Install, &[inside.to_str().unwrap()])).await.unwrap_err();
    assert_eq!(refused.code, "bad_path");
    let flag = world.run(package_op("acme", PackageCommand::Install, &["--all"])).await.unwrap_err();
    assert_eq!(flag.code, "bad_request");
    assert!(world.operations("acme").await.is_empty(), "no operation started");

    // The helper refuses the same form.
    let app = world.parent.path().join("fixture/app");
    let form = |spec: &str| SpawnForm::Package {
        slug: "acme".into(),
        // The last slot of the range: no shard and no job uses it now.
        slot: Some(UID_RANGE - 1),
        app: app.clone(),
        command: PackageCommand::Install,
        specs: vec![spec.to_string()],
        grants: vec![],
        grant_all: false,
        dry_run: false,
        allow_data_loss: false,
        files_gone: false,
        env: std::collections::BTreeMap::new(),
        limits: None,
    };
    world.requests();
    let spawned = world.privileged.spawn(form(inside.to_str().unwrap())).await;
    assert_eq!(spawned.map(|child| child.pid).unwrap_err(), PrivError::Code(Code::BadPath));
    assert!(world.requests().iter().any(|request| matches!(request, Request::Spawn { .. })), "the helper got the form");
    let outside = world.spec("extra-1.0.0");
    assert_eq!(check_package(&form(&outside), &world.root), Ok(()), "the twin: a path outside passes");

    // The copy: a planted link stays a link, and its target is not copied.
    let data = world.parent.path().join("plant/data");
    std::fs::create_dir_all(data.join("sub")).unwrap();
    std::fs::write(data.join("sub/file"), "kept").unwrap();
    let secret = world.parent.path().join("secret");
    std::fs::write(&secret, "secret").unwrap();
    std::os::unix::fs::symlink(&secret, data.join("sub/link")).unwrap();
    let copy = pre_op_dir(&world.root, "acme", 7);
    copy_data(&data, &copy, 4).unwrap();
    assert!(copy.starts_with(world.root.join("control/deploy/acme")));
    assert_eq!(std::fs::read_to_string(copy.join("sub/file")).unwrap(), "kept");
    let link = copy.join("sub/link");
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "a link stays a link");
    assert_eq!(std::fs::read_link(&link).unwrap(), secret);
    assert!(!world.root.join("orgs/acme/deploy").exists());

    // B5: the copy has a bound (the 4 bytes of "kept" above are its twin at the bound): one byte more is refused.
    let over = copy_data(&data, &copy, 3).unwrap_err();
    assert_eq!(over.kind(), std::io::ErrorKind::FileTooLarge);
    assert_eq!(world.settings.builds.copy_max_mb, world.settings.builds.max_mb * COPY_MAX_MB_FACTOR, "the default");
    assert_eq!(copy_bound(&world.settings), world.settings.builds.copy_max_mb * 1024 * 1024);
}

/// The sum of the sizes of the files below `dir` (with no follow of a link), as the copy of B5 counts them.
fn data_size(dir: &Path) -> u64 {
    let mut sum = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let meta = std::fs::symlink_metadata(entry.path()).unwrap();
        if meta.is_dir() {
            sum += data_size(&entry.path());
        } else if meta.is_file() {
            sum += meta.len();
        }
    }
    sum
}

/// B5: a data directory above `builds.copyMaxMb` refuses the package operation with 409 `data_too_large`. No package
/// command and no build start, no partial copy stays, the operation ends `restored`, and the org opens again with its
/// old build. The bound comes from the measured size of two fresh orgs (whole MiB, plus 1 MiB), so the refusal comes
/// from the 2 MiB of `big.bin` alone. The twin: the other org, with no `big.bin`, passes the copy under the same bound.
#[test]
fn g13_a_data_directory_above_the_copy_bound_refuses_the_operation() {
    const MIB: u64 = 1024 * 1024;
    let parent = Arc::new(private_dir());
    // The first router (default bound) makes the two orgs; its stop leaves their data directories as a close does
    // not, and the second router copies them as they are.
    let first = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
        world.create("beta", "basic").await;
    });
    drop(first);
    let root = parent.path().join("root");
    let measured = data_size(&root.join("orgs/acme/data")).max(data_size(&root.join("orgs/beta/data")));
    let bound_mb = measured.div_ceil(MIB) + 1;
    assert!(measured < bound_mb * MIB, "the fresh orgs are below the bound");
    assert!(measured + 2 * MIB > bound_mb * MIB, "big.bin alone takes beta above the bound");

    let second = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    second.block_on(async {
        let world = World::start_full(Mode::Direct, Arc::clone(&parent), false, &format!("copyMaxMb = {bound_mb}")).await;
        assert_eq!(world.settings.builds.copy_max_mb, bound_mb);

        // The twin: acme, with no big.bin, passes the copy step and the whole operation.
        let done = world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
        assert_eq!(done["operation"]["state"], OPERATION_DONE);
        assert_eq!(world.hello("acme").await, "extra 1.0.0");

        let before = world.build_key("beta").await;
        std::fs::write(world.root.join("orgs/beta/data/big.bin"), vec![7_u8; usize::try_from(2 * MIB).unwrap()]).unwrap();
        let lines = |text: String| text.lines().map(str::to_string).collect::<Vec<_>>();
        let args = lines(std::fs::read_to_string(world.gates.join("args")).unwrap());

        let error = world.run(package_op("beta", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap_err();
        assert_eq!((error.code, error.status), ("data_too_large", 409), "{error}");
        assert!(error.message.contains("builds.copyMaxMb"), "{error}");
        let after = lines(std::fs::read_to_string(world.gates.join("args")).unwrap());
        let started = &after[args.len()..];
        assert!(!started.iter().any(|line| line.starts_with("build") || line.starts_with("package")), "a child started: {started:?}");
        assert!(!world.root.join("control/deploy/beta").read_dir().unwrap().any(|_| true), "no partial copy stays");
        assert_eq!(world.operations("beta").await, [("install".to_string(), OPERATION_RESTORED.to_string())]);
        assert_eq!(world.build_key("beta").await, before, "the old build");
        assert!(matches!(world.lifecycle.route_state("beta"), RouteState::Open(_)), "the org opens again");
        assert_eq!(world.hello("beta").await, "404", "the old build has no route of the package");
        assert!(world.root.join("orgs/beta/data/big.bin").is_file(), "the data directory has no change");
    });
}

/// `builds.copyMaxMb` must be positive.
#[test]
fn g13_a_copy_bound_of_zero_is_refused() {
    let text = "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"/bin/f\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n[builds]\ncopyMaxMb = 0\n";
    let refused = RouterSettings::parse(PathBuf::from("/nowhere"), text).unwrap_err();
    assert!(refused.to_string().contains("builds.copyMaxMb"), "{refused}");
    let twin = text.replace("copyMaxMb = 0", "copyMaxMb = 1");
    assert_eq!(RouterSettings::parse(PathBuf::from("/nowhere"), &twin).unwrap().builds.copy_max_mb, 1);
}

/// G9 (ruling 21): a create that stopped after the open and before `active` runs again with the same slug.
#[test]
fn g9_a_cut_create_runs_again() {
    let parent = Arc::new(private_dir());
    let first = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        let new = NewOrg { slug: "acme".into(), plan: "basic".into(), app: "one".into(), hidden: false };
        let row = world.store.create_org(new, world.timer.now_ms()).await.unwrap();
        // The hook of the create runs to its end, and the op stops before it sets `active`.
        tokio::time::timeout(HANG_GUARD, world.ops.on_create(&row, OWNER)).await.expect("the create ended").unwrap();
        assert_eq!(world.store.org_by_slug("acme").await.unwrap().unwrap().status, OrgStatus::Provisioning);
    });
    drop(first);
    let second = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    second.block_on(async {
        // The stop killed the shard with the org open: the control socket of the core stays, and the give back of the
        // next start removes it (a socket is no data).
        let socket = parent.path().join("root/orgs/acme/data/control.sock");
        assert!(std::fs::symlink_metadata(&socket).unwrap().file_type().is_socket(), "the killed shard left its socket");
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        let answer = world.create("acme", "basic").await;
        assert_eq!(answer["org"]["status"], "active");
        assert!(!token_of(&answer["owner"]).is_empty());
        let other = world.run(create_op("acme", "backed")).await.unwrap_err();
        assert_eq!(other.code, "slug_taken", "the twin: an active org is not created again");
    });
}

/// G5 (ruling 22): the park of an idle org sends `backup.now` when `backup.schedule` is due or there is no set; a
/// fresh set gives no backup. A failed backup keeps the org open with one `error` line, and the next try is after 30
/// minutes on the test clock.
#[tokio::test]
async fn g5_a_park_backs_up_a_due_org_and_a_failed_backup_keeps_it_open() {
    let capture = ferrobase_testlog::Capturing::start();
    let world = World::start(Mode::Direct).await;
    world.create("acme", "backed").await;
    let backups = || world.root.join("orgs/acme/data/backups/local");
    let sets = || std::fs::read_dir(backups()).map_or(0, Iterator::count);
    world.clock.advance(Duration::from_secs(6 * 60));
    let swept = tokio::time::timeout(HANG_GUARD, world.idle.sweep(world.timer.now_ms())).await.unwrap();
    assert_eq!(swept.parked, BTreeSet::from(["acme".to_string()]));
    let after_first = sets();
    assert!(after_first > 0, "no set: a backup ran before the park");

    // A fresh set: no backup.
    world.http("acme", "GET", "/api/extra/hello", None).await;
    world.clock.advance(Duration::from_secs(6 * 60));
    let swept = tokio::time::timeout(HANG_GUARD, world.idle.sweep(world.timer.now_ms())).await.unwrap();
    assert_eq!(swept.parked, BTreeSet::from(["acme".to_string()]));
    assert_eq!(sets(), after_first, "the set is fresh: no backup");

    // A broken target (the directory of the sets cannot be written): the org stays open, one error line, and no try
    // for 30 minutes. (The core refuses to start an org with a schedule and an S3 target with no keys, so a target
    // that breaks after the open is the case of a park.)
    let errors = || {
        capture
            .all()
            .into_iter()
            .filter(|event| event.level == tracing::Level::ERROR && event.message.contains("the backup before the park"))
            .count()
    };
    assert_eq!(errors(), 0);
    world.http("acme", "GET", "/api/extra/hello", None).await;
    std::fs::set_permissions(backups(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let sweep = |minutes: u64| {
        world.clock.advance(Duration::from_secs(minutes * 60));
        tokio::time::timeout(HANG_GUARD, world.idle.sweep(world.timer.now_ms()))
    };
    // A day later the set is due again.
    assert_eq!(sweep(24 * 60).await.unwrap().parked, BTreeSet::new(), "a failed backup: no park");
    assert!(matches!(world.lifecycle.route_state("acme"), RouteState::Open(_)));
    assert_eq!(errors(), 1);
    assert_eq!(sweep(6).await.unwrap().parked, BTreeSet::new());
    assert_eq!(errors(), 1, "no try before 30 minutes");
    assert_eq!(sweep(30).await.unwrap().parked, BTreeSet::new());
    assert_eq!(errors(), 2, "the next try after 30 minutes");
    std::fs::set_permissions(backups(), std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// G11 (rulings 20, 42 and 43): in `Helper` mode the package operation gives the org directory to a job slot, runs
/// the command, and gives the directory back, in that order. The twin: a give that fails gives no `Spawn` and restores
/// the org. Create and backups go only through the shard's `POST /org/control`.
#[tokio::test]
async fn g11_the_gives_and_the_spawn_come_in_order() {
    let mut world = World::start(Mode::Helper).await;
    world.create("acme", "basic").await;
    // The backup before a park goes through the shard: with no control socket of the org it still runs.
    world.create("bk", "backed").await;
    let socket = world.root.join("orgs/bk/data/control.sock");
    if std::fs::symlink_metadata(&socket).is_ok() {
        std::fs::remove_file(&socket).unwrap();
    }
    world.http("acme", "GET", "/api/extra/hello", None).await;
    world.clock.advance(Duration::from_secs(6 * 60));
    world.http("acme", "GET", "/api/extra/hello", None).await;
    let swept = tokio::time::timeout(HANG_GUARD, world.idle.sweep(world.timer.now_ms())).await.unwrap();
    assert_eq!(swept.parked, BTreeSet::from(["bk".to_string()]), "the backup of bk ran through the shard");
    assert!(world.root.join("orgs/bk/data/backups/local").read_dir().unwrap().next().is_some());

    world.requests();
    world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
    let steps: Vec<String> = world
        .requests()
        .into_iter()
        .filter_map(|request| match request {
            Request::Give { target: GiveTarget::Org(org), to } if org == "acme" => Some(format!("give {to:?}")),
            Request::Spawn { form: SpawnForm::Package { .. }, .. } => Some("spawn package".to_string()),
            Request::Spawn { form: SpawnForm::Build { .. }, .. } => Some("spawn build".to_string()),
            _ => None,
        })
        .collect();
    let at = |step: &str| steps.iter().position(|one| one == step).unwrap_or_else(|| panic!("{step} is not in {steps:?}"));
    let spawn = at("spawn package");
    assert!(steps[spawn - 1].starts_with("give Slot"), "{steps:?}");
    assert_eq!(steps[spawn + 1], format!("give {:?}", Owner::Router), "{steps:?}");
    assert!(at("spawn build") > spawn + 1, "the build after the give back: {steps:?}");
    assert_eq!(world.hello("acme").await, "extra 1.0.0");

    // The twin: the give to the job slot fails.
    world.fault.arm(GiveTarget::Org("acme".into()), None);
    world.requests();
    let error = world.run(package_op("acme", PackageCommand::Upgrade, &[&world.spec("extra-1.1.0")])).await.unwrap_err();
    assert!(error.message.contains("command"), "{error}");
    assert!(
        !world.requests().iter().any(|request| matches!(request, Request::Spawn { form: SpawnForm::Package { .. }, .. })),
        "no Spawn after a failed give"
    );
    assert_eq!(world.hello("acme").await, "extra 1.0.0", "restored and open");
}

/// G12 (ruling 51): a purge deletes the directory of an archived org and sets `purged`; a purge that a stop cut
/// after `purging` ends at the next start.
#[test]
fn g12_a_purge_deletes_the_directory_and_a_cut_purge_ends_at_the_start() {
    let parent = Arc::new(private_dir());
    let first = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
        world.create("beta", "basic").await;
        for slug in ["acme", "beta"] {
            world.run(AdminOp::OrgDelete { slug: slug.into() }).await.unwrap();
        }
        world.run(AdminOp::OrgPurge { slug: "acme".into(), confirm: "acme".into() }).await.unwrap();
        let row = world.store.org_by_slug("acme").await.unwrap().unwrap();
        assert!(row.purged);
        assert!(!world.root.join("orgs/acme").exists(), "the directory is gone");
        // The cut purge of beta: the row says `purging`, and the hook did not run.
        world.store.change_org("beta", OrgChange::Status(OrgStatus::Purging), "purging", world.timer.now_ms(), None).await.unwrap();
        assert!(world.root.join("orgs/beta").exists());
    });
    drop(first);
    let second = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        assert!(world.store.org_by_slug("beta").await.unwrap().unwrap().purged);
        assert!(!world.root.join("orgs/beta").exists(), "the start ended the cut purge");
    });
}
