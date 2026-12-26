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

#[cfg(target_os = "linux")]
use ferrobase_router::test_support::reap_counts_as_gone;
use ferrobase_router::{
    admin::{Admin, AdminError, AdminHooks as _, AdminOp, PackageCommand},
    builds::{Builds, KILL_GRACE},
    forms::{SpawnForm, check_package},
    front::Front,
    fsat::{LIST_BATCH, ReadStats},
    helper::{self, GiveFault, HelperConfig, checks::HelloFields, wire::Request},
    idle::Idle,
    lifecycle::{GetError, Lifecycle, RouteState},
    packages::{OPERATION_DONE, OPERATION_RESTORED, OrgOps, copy_bound, copy_data, copy_data_counted, pre_op_dir},
    place::{Placement, binary_key},
    privileged::{Code, Direct, Expect, HelperClient, PrivError, Privileged, sha256_file},
    root::Root,
    settings::{COPY_MAX_MB_FACTOR, PrivMode, RouterSettings},
    store::{NewOrg, OrgChange, OrgStatus, STORE_FILE, Store},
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
pub(crate) const OWNER: &str = "owner@example.test";

/// The wrapper of the real `ferrobase` (see the module text). `GATES` and `REAL` are replaced.
const WRAPPER: &str = r#"gates=GATES
echo "$*" >> "$gates/args"
case "$1" in
build)
    if [ -f "$gates/fail-build" ]; then echo '{"ok":false,"error":{"code":"compile_error"}}'; exit 1; fi
    if [ -p "$gates/hold-build" ]; then echo started > "$gates/build-started"; read line < "$gates/hold-build"; fi
    if [ -f "$gates/change-app-after-build" ]; then
        REAL "$@"; code=$?
        echo "// a change after the build" >> "$(cat "$gates/change-app-after-build")"
        exit $code
    fi ;;
package)
    if [ -f "$gates/fail-package" ]; then echo '{"ok":false,"error":{"code":"package_failed"}}'; exit 1; fi
    if [ -f "$gates/refuse-package" ]; then cat "$gates/refuse-package"; exit 1; fi
    if [ -f "$gates/loud-package" ]; then
        echo "marker: the package failed" >&2
        cat "$(cat "$gates/loud-package")" >&2
        echo "a token fb_reset_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA in the output" >&2
        exit 3
    fi
    if [ -f "$gates/hang-package" ]; then
        trap '' TERM
        if [ -p "$gates/package-started" ]; then echo $$ > "$gates/package-started"; fi
        exec sleep 300
    fi ;;
esac
exec REAL "$@""#;

/// The mode of the privileged steps of a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Direct,
    Helper,
}

/// The router of a test (also of `tests/end_to_end.rs`).
pub(crate) struct World {
    parent: Arc<tempfile::TempDir>,
    pub(crate) root: PathBuf,
    pub(crate) gates: PathBuf,
    pub(crate) clock: TestClock,
    pub(crate) timer: Arc<dyn Timer>,
    settings: Arc<RouterSettings>,
    pub(crate) store: Store,
    pub(crate) lifecycle: Lifecycle,
    pub(crate) shards: Shards,
    pub(crate) placement: Placement,
    pub(crate) front: Front,
    idle: Idle,
    ops: OrgOps,
    admin: Admin,
    pub(crate) privileged: Arc<Privileged>,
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
pub(crate) fn fifo(path: &Path) -> std::fs::File {
    nix::unistd::mkfifo(path, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap()
}

impl World {
    /// A new router in `mode`.
    pub(crate) async fn start(mode: Mode) -> World {
        World::start_in(mode, Arc::new(private_dir()), true).await
    }

    /// The router in `parent`; with `fresh` it makes the root, the app, the specs and the wrapper first, else it is
    /// the next start of the router of that directory.
    pub(crate) async fn start_in(mode: Mode, parent: Arc<tempfile::TempDir>, fresh: bool) -> World {
        World::start_full(mode, parent, fresh, "").await
    }

    /// As [`World::start_in`], with the more lines `builds` of the table `[builds]`.
    async fn start_full(mode: Mode, parent: Arc<tempfile::TempDir>, fresh: bool, builds: &str) -> World {
        World::start_with(mode, parent, fresh, builds, None).await
    }

    /// As [`World::start_full`], with `apps.one.resetPath` = `reset_path` when it is given.
    async fn start_with(mode: Mode, parent: Arc<tempfile::TempDir>, fresh: bool, builds: &str, reset_path: Option<&str>) -> World {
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
        let one = match reset_path {
            Some(path) => format!("{{ dir = \"{}\", resetPath = \"{path}\" }}", app.display()),
            None => format!("\"{}\"", app.display()),
        };
        let text = format!(
            "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"{}\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n\
             [apps]\none = {one}\n\n[plans.basic]\nshared = true\nidleMinutes = 5\n\n\
             [plans.backed]\nshared = true\nidleMinutes = 5\n[plans.backed.set]\n\"backup.schedule\" = \"0 3 * * *\"\n\n\
             [plans.bucketed]\nshared = true\nidleMinutes = 5\n[plans.bucketed.set]\n\"backup.s3.bucket\" = \"store-a\"\n\n\
             [plans.solo]\nshared = false\nidleMinutes = 5\n\n\
             [shards]\n{shards}\n[builds]\nseconds = {SECONDS}\n{builds}\n",
            bin.display(),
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
        // As the start of `serve`: the reap of leftover shards and jobs before the resume.
        privileged.reap().await.unwrap();
        let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer)).unwrap();
        // In `Direct` mode the store of `serve` (G6, the job twin, runs `ferrobase-router serve` on the same root).
        let store = match mode {
            Mode::Direct => Store::open_file(&root.join(STORE_FILE)).unwrap(),
            Mode::Helper => Store::open_file(&parent.path().join("router.sqlite")).unwrap(),
        };
        let builds =
            Builds::start(Arc::clone(&settings), Arc::clone(&privileged), shards.clone(), store.clone(), Arc::clone(&timer)).await.unwrap();
        // As `serve`: the shard key holds the hash of the binary at the start.
        let placement = Placement::new(&settings, shards.clone(), binary_key(&sha256_file(&bin).unwrap()).unwrap(), Arc::clone(&timer));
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
        let idle =
            Idle::new(lifecycle.clone(), placement.clone(), shards.clone(), store.clone(), Arc::clone(&settings), Arc::clone(&timer));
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
            shards,
            placement,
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
    pub(crate) fn spec(&self, name: &str) -> String {
        let to = self.parent.path().join("specs").join(name);
        if !to.exists() {
            copy_tree(&Path::new(FIXTURE).join(name), &to);
        }
        to.canonicalize().unwrap().to_string_lossy().into_owned()
    }

    /// Moves the test clock to `by` after the later of the test clock and the system clock. The real shard gives the
    /// last activity of an org on the system clock, and the router compares it with the test clock: the test clock
    /// starts at the system time of the start of the world and does not move by itself, so on a slow host the system
    /// clock passes it, and a fixed advance of the test clock would leave too little idle time.
    fn advance_past_now(&self, by: Duration) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        let now = i64::try_from(now.as_millis()).unwrap();
        if now > self.timer.now_ms() {
            self.clock.set(now);
        }
        self.clock.advance(by);
    }

    /// An admin op with the hang guard.
    pub(crate) async fn run(&self, op: AdminOp) -> Result<Value, AdminError> {
        tokio::time::timeout(HANG_GUARD, self.admin.run(op)).await.expect("the admin op ended")
    }

    /// `org create <slug> --plan <plan> --app one --owner-email OWNER`, which must pass.
    pub(crate) async fn create(&self, slug: &str, plan: &str) -> Value {
        self.run(create_op(slug, plan)).await.unwrap()
    }

    /// The HTTP status and body of `method path` (with the JSON `body`) of the org `slug`, through the router's front:
    /// the path of a client. The client is an in-memory stream with a loopback peer (no port).
    pub(crate) async fn http(&self, slug: &str, method: &str, path: &str, body: Option<&Value>) -> (u16, String) {
        let body = body.map_or_default(Value::to_string);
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
        let body = answer.split_once("\r\n\r\n").map_or_default(|(_, body)| body.to_string());
        (status, body)
    }

    /// The body of `GET /api/extra/hello` of `slug`, or its status when it is not 200.
    pub(crate) async fn hello(&self, slug: &str) -> String {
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
    pub(crate) async fn build_key(&self, slug: &str) -> Option<String> {
        self.store.org_by_slug(slug).await.unwrap().unwrap().build_key
    }

    /// Makes the gate file `name`.
    fn gate(&self, name: &str) {
        std::fs::write(self.gates.join(name), "").unwrap();
    }
}

/// The body of a chunked answer, or `body` when it is not chunked.
pub(crate) fn dechunk(body: &str) -> String {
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
pub(crate) fn package_op(slug: &str, command: PackageCommand, specs: &[&str]) -> AdminOp {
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
pub(crate) fn token_of(owner: &Value) -> String {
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
    sign_in_once_then_scan(&world, &capture, &token, &secrets).await;
}

/// The token of the owner's link sets a password once, the new password signs in, and then (after the stop of each
/// shard, so that each line of their output is in the log) no log, no `events` row of `acme` and no command line of a
/// child holds one of `secrets`.
async fn sign_in_once_then_scan(world: &World, capture: &ferrobase_testlog::Capturing, token: &str, secrets: &[String]) {
    let new_password = "a long new passphrase for the owner 42";
    let body = json!({ "token": token, "password": new_password });
    let first = world.http("acme", "POST", "/api/auth/password/reset/confirm", Some(&body)).await;
    assert_eq!(first.0, 204, "{first:?}");
    let again = world.http("acme", "POST", "/api/auth/password/reset/confirm", Some(&body)).await;
    assert_ne!(again.0, 204, "the token is used: {again:?}");
    let sign_in = json!({ "name": OWNER, "password": new_password });
    let signed = world.http("acme", "POST", "/api/auth/sign-in", Some(&sign_in)).await;
    assert_eq!(signed.0, 200, "the new password signs in: {signed:?}");

    // The output of a shard is in the log when its stop ends.
    tokio::time::timeout(HANG_GUARD, world.shards.stop_all(Duration::from_secs(30))).await.expect("the shards stopped");
    assert_eq!(world.shards.live(), 0);
    let id = world.store.org_by_slug("acme").await.unwrap().unwrap().id;
    let mut texts = log_texts(capture);
    assert!(texts.iter().any(|text| text == "shard output"), "the scan reads the output of the shard");
    texts.extend(world.store.events(&id).await.unwrap().into_iter().filter_map(|event| event.detail));
    texts.push(std::fs::read_to_string(world.gates.join("args")).unwrap());
    for text in &texts {
        for secret in secrets {
            assert!(!text.contains(secret.as_str()), "a secret is in: {text}");
        }
    }
}

/// G1, the link form (I4, ruling R-9-3): with `apps.one.resetPath`, the owner's answer has the one-time link on the
/// public origin of the org and its `expiresAt`, with no token and no note. The link sets a password once, and no log
/// holds the link or its token.
#[tokio::test]
async fn g1_with_a_reset_path_the_answer_has_the_link() {
    let capture = ferrobase_testlog::Capturing::start();
    let world = World::start_with(Mode::Direct, Arc::new(private_dir()), true, "", Some("/reset#token={token}")).await;
    let answer = world.create("acme", "basic").await;
    let owner = &answer["owner"];
    let link = owner["link"].as_str().unwrap_or_else(|| panic!("a link: {owner}"));
    assert!(!owner["expiresAt"].is_null(), "{owner}");
    assert!(owner.get("token").is_none() && owner.get("note").is_none(), "{owner}");
    let url = url::Url::parse(link).unwrap();
    assert_eq!(url.scheme(), "https");
    assert_eq!(url.host_str(), Some("acme.example.test"));
    assert_eq!(url.port(), None);
    assert_eq!(url.path(), "/reset");
    assert_eq!(url.query(), None);
    let fragment = url.fragment().unwrap_or_default();
    let token = fragment.strip_prefix("token=").unwrap_or_else(|| panic!("the fragment: {fragment}"));
    let body = token.strip_prefix("fb_reset_").unwrap_or_else(|| panic!("the token: {token}"));
    assert!(body.len() == 43 && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'), "the token: {token}");
    sign_in_once_then_scan(&world, &capture, token, &[link.to_string(), token.to_string()]).await;
}

/// G1, the env override (R-9-3): `FERROBASE_AUTH_URLS_RESET` in `control/orgs/<slug>.env` wins over the link of the
/// app's `resetPath`. (The twin, with no override, is `g1_with_a_reset_path_the_answer_has_the_link`.)
#[tokio::test]
async fn g1_the_env_file_of_the_org_wins_the_reset_link() {
    let world = World::start_with(Mode::Direct, Arc::new(private_dir()), true, "", Some("/reset#token={token}")).await;
    let env_dir = world.root.join("control/orgs");
    if !env_dir.exists() {
        std::fs::create_dir(&env_dir).unwrap();
        std::fs::set_permissions(&env_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    private_file(&env_dir.join("acme.env"), "FERROBASE_AUTH_URLS_RESET=https://acme.example.test/own#t={token}\n");
    let answer = world.create("acme", "basic").await;
    let link = answer["owner"]["link"].as_str().unwrap_or_else(|| panic!("a link: {answer}"));
    let url = url::Url::parse(link).unwrap();
    assert_eq!(url.path(), "/own", "{link}");
    assert!(url.fragment().unwrap_or_default().starts_with("t=fb_reset_"), "{link}");
}

/// G16 (fix round 3): a failed command logs the tail of its stderr at `error`, so a failure has its cause in the log.
/// The output can echo values of the org's env file and tokens: those are redacted. The command here prints a marker,
/// the whole `operator.env` of the org (with the reset link of R-9-3), and a `fb_` token, and ends 3 with no JSON.
#[tokio::test]
async fn g16_a_failed_command_logs_its_stderr_tail_with_no_secret() {
    let capture = ferrobase_testlog::Capturing::start();
    let world = World::start_with(Mode::Direct, Arc::new(private_dir()), true, "", Some("/reset#token={token}")).await;
    world.create("acme", "basic").await;
    let env_file = world.root.join("orgs/acme/runtime/operator.env");
    let env_text = std::fs::read_to_string(&env_file).unwrap();
    let secret = "https://acme.example.test/reset#token={token}";
    assert!(env_text.contains(secret), "the planted value is in the env file: {env_text}");
    private_file(&world.gates.join("loud-package"), &env_file.display().to_string());
    let error = world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap_err();
    assert!(error.message.contains("command"), "{error}");
    let texts = log_texts(&capture);
    assert!(texts.iter().any(|text| text.contains("marker: the package failed")), "the stderr tail is in the log: {texts:#?}");
    assert!(texts.iter().any(|text| text.contains("FERROBASE_AUTH_URLS_RESET=")), "the env lines are in the tail: {texts:#?}");
    for text in &texts {
        assert!(!text.contains(secret), "a value of the env file in the log: {text}");
        assert!(!text.contains("fb_reset_AAAA"), "a token in the log: {text}");
    }
}

/// G16 (A1; A2 as the coordinator overruled it): a value of an env source in double or single quotes is redacted as
/// the core reads it (with no quotes), and a short value of 4 characters of a name with the word `TOKEN` is redacted as
/// a whole word. The twins: a short value of a plain name (`7`) and an empty env value redact nothing (the marker line
/// stays whole), and the text around the values stays.
#[tokio::test]
async fn g16_quoted_and_short_secret_env_values_are_redacted() {
    let capture = ferrobase_testlog::Capturing::start();
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    org_env(
        &world,
        "acme",
        "FERROBASE_X_ONE=\"secret-val\"\nFERROBASE_X_TWO='other-val'\nFERROBASE_X_TOKEN=qzxw\nFERROBASE_X_PLAIN=7\nFERROBASE_X_EMPTY=\n",
    );
    let echo = world.parent.path().join("echo.txt");
    std::fs::write(&echo, "echo: [secret-val] [other-val] [qzxw] [7] end\n").unwrap();
    private_file(&world.gates.join("loud-package"), &echo.display().to_string());
    let error = world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap_err();
    assert!(error.message.contains("command"), "{error}");
    let texts = log_texts(&capture);
    assert!(texts.iter().any(|text| text.contains("marker: the package failed")), "the marker line stays whole: {texts:#?}");
    assert!(texts.iter().any(|text| text.contains("echo: [[redacted]] [[redacted]] [[redacted]] [7] end")), "{texts:#?}");
    for text in &texts {
        for value in ["secret-val", "other-val", "qzxw"] {
            assert!(!text.contains(value), "the value {value} is in the log: {text}");
        }
    }
}

/// G16, the code (fix round 3): `ferrobase package … --json` gives a failure as `{"status":"error","code":…}` or as
/// `{"status":"error","failures":[{"code":…},…]}` (crates/ferrobase/src/package_command.rs, `refusal_outcome` and
/// `failed`), not as the `{"error":{"code":…}}` of a build. The answer of the operation names that code.
#[tokio::test]
async fn g16_a_failed_package_command_gives_its_own_code() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    let cases = [
        (r#"{"status":"error","code":"data_dir_locked","message":"in use","details":[]}"#, "data_dir_locked"),
        (r#"{"status":"error","failures":[{"code":"manifest_invalid","package":"extra","message":"x"}]}"#, "manifest_invalid"),
        (r#"{"status":"error","message":"server_unreachable: a server holds the data directory"}"#, "server_unreachable"),
        (r#"{"status":"error","message":"the start failed: no code"}"#, "build_failed"),
    ];
    for (line, code) in cases {
        private_file(&world.gates.join("refuse-package"), &format!("{line}\n"));
        let error = world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap_err();
        assert!(error.message.contains(&format!("({code})")), "{code}: {error}");
    }
}

/// The twin of the link form: a `resetPath` with a host (or with no `{token}`) is a start error; a path passes.
#[test]
fn g1_a_reset_path_with_a_host_is_a_start_error() {
    let text = |path: &str| {
        format!(
            "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"/bin/true\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n\
             [apps]\none = {{ dir = \"/srv/app\", resetPath = \"{path}\" }}\n"
        )
    };
    let parse = |path: &str| RouterSettings::parse(PathBuf::from("/srv/root"), &text(path));
    for bad in
        ["https://evil.test/reset#token={token}", "//evil.test/reset#token={token}", "/reset", "/r#{token}{token}", "reset#token={token}"]
    {
        let error = parse(bad).expect_err(bad).to_string();
        assert!(error.contains("apps.one.resetPath"), "{bad}: {error}");
    }
    // R-9-3b: the token is in the fragment, so it never reaches the access log of a server.
    for bad in ["/reset?token={token}", "/reset/{token}", "/{token}#x"] {
        let error = parse(bad).expect_err(bad).to_string();
        assert!(error.contains("apps.one.resetPath"), "{bad}: {error}");
    }
    let good = parse("/reset#token={token}").unwrap();
    assert_eq!(good.app_reset_paths.get("one").map(String::as_str), Some("/reset#token={token}"));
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

/// G4, the gone client (M6): an admin client that goes away during a package operation does not free the org: the
/// operation goes on, and a second operation is `busy` until it ends. The twin: after the end an operation passes.
#[tokio::test]
async fn g4_a_client_that_goes_away_keeps_the_operation_busy() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    world.gate("hang-package");
    let started = fifo(&world.gates.join("package-started"));
    let mut started = tokio::io::BufReader::new(pipe::Receiver::from_file(started).unwrap());
    let spec = world.spec("extra-1.0.0");
    {
        let op = world.run(package_op("acme", PackageCommand::Install, &[&spec]));
        let mut line = String::new();
        tokio::select! {
            ended = op => panic!("the operation ended: {ended:?}"),
            read = tokio::time::timeout(HANG_GUARD, started.read_line(&mut line)) => read.expect("the command started").unwrap(),
        };
    }
    // The client went away (its future is dropped): the operation still holds the org.
    let busy = world.run(package_op("acme", PackageCommand::Install, &[&spec])).await.unwrap_err();
    assert_eq!(busy.code, "busy", "{busy}");

    // The kill at the time limit ends the operation; an op that waits for the lock of the slug comes after its end.
    world.clock.advance(Duration::from_secs(SECONDS) + KILL_GRACE);
    world.run(AdminOp::OrgHide { slug: "acme".into() }).await.unwrap();
    world.run(AdminOp::OrgUnhide { slug: "acme".into() }).await.unwrap();
    std::fs::remove_file(world.gates.join("hang-package")).unwrap();
    world.run(package_op("acme", PackageCommand::Install, &[&spec])).await.unwrap();
    assert_eq!(world.hello("acme").await, "extra 1.0.0");
}

/// The files and links below `dir` (no socket): the path, and the bytes of a file or the target of a link.
fn tree_of(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        for entry in std::fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let rel = path.strip_prefix(dir).unwrap().to_path_buf();
            if meta.is_dir() {
                out.insert(rel, Vec::new());
                stack.push(path);
            } else if meta.file_type().is_symlink() {
                out.insert(rel, std::fs::read_link(&path).unwrap().into_os_string().into_encoded_bytes());
            } else if meta.is_file() {
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

/// A runtime of one stop of the router.
pub(crate) fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

/// Ends when each child of the router of `parent` that the end of its runtime killed has ended: each pid of a pid file
/// below `root/run/` (the shards, and the jobs of R-9-2). The end of a runtime sends SIGKILL to each child, but a killed
/// process holds its data directory lock until it is gone, so the next start waits for that end, as a real stop does.
///
/// The wait is a poll of the process table that ends on an event (each process is gone), with `HANG_GUARD` as its only
/// bound: it is not a guess of how long an end takes, and a slow host only makes it poll more times.
pub(crate) fn wait_stopped_children(parent: &Path) {
    let mut stack = vec![parent.join("root/run")];
    let mut pids = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "pid") {
                let text = std::fs::read_to_string(&path).unwrap();
                let mut parts = text.split_whitespace();
                if let Some(pid) = parts.next().and_then(|pid| pid.parse::<u32>().ok()) {
                    pids.push((pid, parts.next().and_then(|start| start.parse::<u64>().ok())));
                }
            }
        }
    }
    // A poll of the process table (no waitpid), with HANG_GUARD as its only bound.
    let since = std::time::Instant::now();
    while pids.iter().any(|(pid, start)| !gone(*pid, *start)) {
        assert!(since.elapsed() < HANG_GUARD, "a killed child lives: {pids:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// True when the process `pid` (with the start time `start`, when it is known) is gone: `/proc/<pid>/stat` is absent,
/// it has another start time, or its state is `Z` or `X` with no thread left but the leader (the descriptors of a
/// process with threads close only with its last thread).
pub(crate) fn gone(pid: u32, start: Option<u64>) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return true };
    let Some((_, rest)) = stat.rsplit_once(')') else { return true };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let dead = matches!(fields.first(), Some(&("Z" | "X")));
    let threads = std::fs::read_dir(format!("/proc/{pid}/task")).map_or(0, Iterator::count);
    let other = start.is_some_and(|start| fields.get(19).and_then(|value| value.parse::<u64>().ok()) != Some(start));
    other || (dead && threads <= 1)
}

/// G15 (fix round 2, important 1): the reap at the start ends only when each process that it killed is gone, so an open
/// after it never meets the data directory lock of a dying process. The leftover job holds 256 MiB, so its end after
/// SIGKILL takes time.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn g15_the_reap_ends_when_each_killed_job_is_gone() {
    let world = World::start(Mode::Direct).await;
    // An orphan of a killed router: the shell starts the job in the background and ends, so init adopts it.
    let out = std::process::Command::new("sh")
        .args(["-c", "dd if=/dev/zero of=/dev/null bs=256M count=1000000 >/dev/null 2>&1 & echo $!"])
        .output()
        .unwrap();
    let job: u32 = String::from_utf8(out.stdout).unwrap().trim().parse().unwrap();
    let _clean_up = KillAtDrop(job, start_of(job));
    let stat = std::fs::read_to_string(format!("/proc/{job}/stat")).unwrap();
    let start = stat.rsplit_once(')').unwrap().1.split_whitespace().nth(19).unwrap().to_string();
    let jobs = world.root.join("run/jobs");
    if !jobs.exists() {
        std::fs::create_dir(&jobs).unwrap();
        std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    private_file(&jobs.join(format!("{job}.pid")), &format!("{job} {start}\n"));
    let reaped = tokio::time::timeout(HANG_GUARD, world.privileged.reap()).await.expect("the reap ended").unwrap();
    assert!(reaped.contains(&job), "{reaped:?}");
    assert!(gone(job, start.parse().ok()), "the reap ended before the end of the job it killed");
}

/// G15, the shard twin: a shard of a killed router that no longer answers on its config socket (it is hung, or it dies
/// slowly after the SIGKILL of the group) still holds the lock of its data directory. The reap knows it by the start time
/// of its pid file, kills it, and ends only when it is gone; with no wait in the test, the next open finds no lock.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn g15_the_reap_kills_and_waits_for_a_shard_that_does_not_answer() {
    use std::os::unix::process::CommandExt as _;
    let world = World::start(Mode::Direct).await;
    let mut shard = std::process::Command::new("dd")
        .args(["if=/dev/zero", "of=/dev/null", "bs=256M", "count=1000000"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = shard.id();
    let _clean_up = KillAtDrop(pid, start_of(pid));
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let start = stat.rsplit_once(')').unwrap().1.split_whitespace().nth(19).unwrap().to_string();
    let shard_run = world.root.join("run/shard-0123456789ab-1");
    std::fs::create_dir_all(shard_run.join("7")).unwrap();
    std::fs::set_permissions(&shard_run, std::fs::Permissions::from_mode(0o700)).unwrap();
    private_file(&shard_run.join("7.pid"), &format!("{pid} {start}"));
    let reaped = tokio::time::timeout(HANG_GUARD, world.privileged.reap()).await.expect("the reap ended").unwrap();
    assert!(reaped.contains(&pid), "{reaped:?}");
    assert!(gone(pid, start.parse().ok()), "the reap ended before the end of the shard it killed");
    assert!(!shard_run.join("7.pid").exists());
    shard.wait().unwrap();
}

/// The program of [`DyingHolder`]: it takes the data directory lock of a core server (`flock` with `LOCK_EX` on
/// `<data>/lock`, the lock that `lock_data_dir` of crates/ferrobase/src/lib.rs takes with `File::try_lock`), starts a
/// thread that holds it until the FIFO `release` ends, and ends its leader thread alone (`pthread_exit`): the leader is
/// then a zombie (`Z`) while the other thread, and its open file, live on.
#[cfg(target_os = "linux")]
const DYING_HOLDER: &str = r#"import ctypes, fcntl, sys, threading
lock = open(sys.argv[1], "a")
fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
def hold():
    with open(sys.argv[2]) as release:
        release.read()
threading.Thread(target=hold).start()
ctypes.CDLL(None).pthread_exit(None)
"#;

/// A process in the state of a shard that dies after SIGKILL, with no timing: its leader thread is a zombie, and a
/// second thread holds the data directory lock until [`DyingHolder::release`]. It leads its own process group, as a
/// shard does.
#[cfg(target_os = "linux")]
struct DyingHolder {
    child: std::process::Child,
    pid: u32,
    start: u64,
    release: PathBuf,
}

#[cfg(target_os = "linux")]
impl DyingHolder {
    /// Starts the holder of the lock of `data` (files in `dir`), and ends when its leader is a zombie with one other
    /// thread: the lock is held from then on.
    fn start(dir: &Path, data: &Path) -> DyingHolder {
        use std::os::unix::process::CommandExt as _;
        let script = dir.join("dying-holder.py");
        private_file(&script, DYING_HOLDER);
        let release = dir.join("dying-holder-release");
        nix::unistd::mkfifo(&release, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
        let child = std::process::Command::new("python3")
            .arg("-I")
            .arg(&script)
            .arg(data.join("lock"))
            .arg(&release)
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        // A poll that ends on the event (the zombie leader with one live thread), bounded by HANG_GUARD only.
        let since = std::time::Instant::now();
        let start = loop {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            let fields: Vec<String> = stat.rsplit_once(')').unwrap().1.split_whitespace().map(str::to_string).collect();
            let threads = std::fs::read_dir(format!("/proc/{pid}/task")).map_or(0, Iterator::count);
            if fields[0] == "Z" && threads == 2 {
                break fields[19].parse::<u64>().unwrap();
            }
            assert!(since.elapsed() < HANG_GUARD, "the holder did not come to its state: {stat}");
            std::thread::sleep(Duration::from_millis(10));
        };
        DyingHolder { child, pid, start, release }
    }

    /// Ends the thread that holds the lock: the process then ends (its last thread ends).
    fn release(&self) {
        drop(std::fs::OpenOptions::new().write(true).open(&self.release).unwrap());
    }
}

#[cfg(target_os = "linux")]
impl Drop for DyingHolder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// G17, the g13 lock race (fix round 4): a killed shard whose leader is already a zombie still holds the data
/// directory lock in its other threads. The reap must not count it as gone while a thread lives (a reap that did let
/// the next open meet the lock), and a package command that meets the lock must give its own code, never
/// `build_failed`. The twin: when the last thread ends, the process counts as gone, and the install passes.
#[cfg(target_os = "linux")]
#[test]
fn g17_a_dying_holder_of_the_data_lock_is_not_gone_and_gives_its_code() {
    let capture = ferrobase_testlog::Capturing::start();
    let parent = Arc::new(private_dir());
    let first = runtime();
    first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
    });
    drop(first);
    wait_stopped_children(parent.path());
    let holder = DyingHolder::start(parent.path(), &parent.path().join("root/orgs/acme/data"));
    let gone_while_held = reap_counts_as_gone(holder.pid, Some(holder.start));
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        let error = world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap_err();
        let job_lines: Vec<String> = capture
            .all()
            .into_iter()
            .filter(|event| event.message.starts_with("a job failed"))
            .map(|event| format!("{:?}", event.fields))
            .collect();
        // The package command finds the lock held and no server that answers on the control socket of the data
        // directory: the core gives `server_unreachable` (crates/ferrobase/src/package_command.rs).
        let code =
            ["server_unreachable", "data_dir_locked", "build_failed"].into_iter().find(|code| error.message.contains(&format!("({code})")));
        assert_eq!(
            (gone_while_held, code),
            (false, Some("server_unreachable")),
            "the reap's view of the holder, and the code of the answer: {error}\nthe log of the job: {job_lines:#?}"
        );

        // The twin: the last thread ends, the process counts as gone, and the install passes.
        holder.release();
        let since = std::time::Instant::now();
        while !reap_counts_as_gone(holder.pid, Some(holder.start)) {
            assert!(since.elapsed() < HANG_GUARD, "the holder did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
        let done = world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
        assert_eq!(done["operation"]["state"], OPERATION_DONE);
        assert_eq!(world.hello("acme").await, "extra 1.0.0");
    });
}

/// G17, the reap: the dying holder of G17 left as a shard of a killed router (its pid file has its pid and start
/// time). The next start kills it, waits for the end of its last thread, and the install passes: the start never meets
/// the lock.
#[cfg(target_os = "linux")]
#[test]
fn g17_the_reap_waits_for_a_dying_holder_and_the_install_passes() {
    let parent = Arc::new(private_dir());
    let first = runtime();
    first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
    });
    drop(first);
    wait_stopped_children(parent.path());
    let holder = DyingHolder::start(parent.path(), &parent.path().join("root/orgs/acme/data"));
    let shard_run = parent.path().join("root/run/shard-0123456789ab-1");
    std::fs::create_dir_all(shard_run.join("7")).unwrap();
    private_file(&shard_run.join("7.pid"), &format!("{} {}", holder.pid, holder.start));
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        assert!(reap_counts_as_gone(holder.pid, Some(holder.start)), "the start waited for the end of the holder");
        let done = world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
        assert_eq!(done["operation"]["state"], OPERATION_DONE);
        assert_eq!(world.hello("acme").await, "extra 1.0.0");
    });
}

/// The twin of the group check: a process with the start time of the pid file that does not lead its own process
/// group is no shard (each shard starts with `process_group(0)`), so the reap leaves it alone. (The twin of the uid
/// check needs a process of another uid, which a test with no root cannot start.)
#[cfg(target_os = "linux")]
#[tokio::test]
async fn g15_the_reap_leaves_a_process_that_leads_no_group() {
    let world = World::start(Mode::Direct).await;
    let mut other = std::process::Command::new("sleep").arg("600").spawn().unwrap();
    let pid = other.id();
    let clean_up = KillAtDrop(pid, start_of(pid));
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let start = stat.rsplit_once(')').unwrap().1.split_whitespace().nth(19).unwrap().to_string();
    let shard_run = world.root.join("run/shard-0123456789ab-1");
    std::fs::create_dir_all(shard_run.join("7")).unwrap();
    private_file(&shard_run.join("7.pid"), &format!("{pid} {start}"));
    let reaped = tokio::time::timeout(HANG_GUARD, world.privileged.reap()).await.expect("the reap ended").unwrap();
    assert!(!reaped.contains(&pid), "{reaped:?}");
    assert!(alive(pid), "the reap killed a process that leads no group");
    drop(clean_up);
    other.wait().unwrap();
}

/// The twin: a pid file whose start time is not that of the process with its pid names another process, which the
/// reap leaves alone.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn g15_the_reap_leaves_a_process_with_another_start_time() {
    use std::os::unix::process::CommandExt as _;
    let world = World::start(Mode::Direct).await;
    let mut other = std::process::Command::new("sleep").arg("600").process_group(0).spawn().unwrap();
    let pid = other.id();
    let clean_up = KillAtDrop(pid, start_of(pid));
    let shard_run = world.root.join("run/shard-0123456789ab-1");
    std::fs::create_dir_all(shard_run.join("7")).unwrap();
    private_file(&shard_run.join("7.pid"), &format!("{pid} 1"));
    let reaped = tokio::time::timeout(HANG_GUARD, world.privileged.reap()).await.expect("the reap ended").unwrap();
    assert!(!reaped.contains(&pid), "{reaped:?}");
    assert!(alive(pid), "the reap killed a process that is not its shard");
    drop(clean_up);
    other.wait().unwrap();
}

/// G6, the copy twin (C1): a router that stops during the copy before an operation keeps the data directory as it
/// was: the cut copy is not complete, so the next start ends the operation `restored` with no change of the data.
#[test]
fn g6_a_stop_during_the_copy_keeps_the_data() {
    let parent = Arc::new(private_dir());
    let data = parent.path().join("root/orgs/acme/data");
    let first = runtime();
    let (before, release) = first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
        world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
        let gate = world.ops.gate_copy();
        let spec = world.spec("extra-1.1.0");
        let world = Arc::new(world);
        let op = Arc::clone(&world);
        ferrobase_spawn::spawn(async move { op.run(package_op("acme", PackageCommand::Upgrade, &[&spec])).await });
        tokio::time::timeout(HANG_GUARD, gate.reached).await.expect("the copy started").unwrap();
        (tree_of(&data), gate.release)
    });
    // The stop: the runtime ends with no wait for the copy, which then stops at its gate.
    first.shutdown_background();
    drop(release);
    wait_stopped_children(parent.path());
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        let operations = world.operations("acme").await;
        assert_eq!(operations.last().unwrap(), &("upgrade".to_string(), OPERATION_RESTORED.to_string()), "{operations:?}");
        assert!(world.store.open_operations().await.unwrap().is_empty());
        assert!(tree_of(&data) == before, "the data directory is as it was before the operation");
        assert!(!world.root.join("control/deploy/acme").read_dir().unwrap().any(|_| true), "no copy stays");
        assert_eq!(world.hello("acme").await, "extra 1.0.0");
    });
}

/// G6, the open twin (M1): a router that stops after a good build and before the open keeps the operation: it is
/// `built`, so the next start ends it `done` with the new build and the new data, and does not restore it.
#[test]
fn g6_a_stop_after_the_build_keeps_the_operation() {
    let parent = Arc::new(private_dir());
    let first = runtime();
    let release = first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
        world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
        let gate = world.ops.gate_open();
        let spec = world.spec("extra-1.1.0");
        let world = Arc::new(world);
        let op = Arc::clone(&world);
        ferrobase_spawn::spawn(async move { op.run(package_op("acme", PackageCommand::Upgrade, &[&spec])).await });
        tokio::time::timeout(HANG_GUARD, gate.reached).await.expect("the open came").unwrap();
        gate.release
    });
    // The stop: the gate does not go on when its release drops, and the end of the runtime ends the operation there.
    drop(release);
    drop(first);
    wait_stopped_children(parent.path());
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        let operations = world.operations("acme").await;
        assert_eq!(operations.last().unwrap(), &("upgrade".to_string(), OPERATION_DONE.to_string()), "{operations:?}");
        assert!(world.store.open_operations().await.unwrap().is_empty());
        assert!(!world.root.join("control/deploy/acme").read_dir().unwrap().any(|_| true), "no copy stays");
        assert_eq!(world.hello("acme").await, "extra 1.1.0");
    });
}

/// True when the process `pid` lives: `/proc/<pid>/stat` is there, and its state is not `Z` or `X`.
#[cfg(target_os = "linux")]
pub(crate) fn alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
    let state = stat.rsplit_once(')').map_or_default(|(_, rest)| rest.trim_start().chars().next());
    !matches!(state, Some('Z' | 'X'))
}

/// The start time of the process `pid` (field 22 of `/proc/<pid>/stat`); `None` with no such file (also on a system with
/// no `/proc`).
pub(crate) fn start_of(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

/// Kills the process of its pid at its drop (the clean-up of a test that fails with the process alive), only while the
/// pid still has the start time (the second field), read when the test got the pid: so a pid that a new process took
/// is not killed. With no start time, only a pid that is not gone (see [`gone`]) is killed.
#[cfg(target_os = "linux")]
pub(crate) struct KillAtDrop(pub(crate) u32, pub(crate) Option<u64>);

#[cfg(target_os = "linux")]
impl Drop for KillAtDrop {
    fn drop(&mut self) {
        if !gone(self.0, self.1) {
            let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(i32::try_from(self.0).unwrap()), nix::sys::signal::Signal::SIGKILL);
        }
    }
}

/// G6, the job twin (ruling R-9-2): a router (a real `ferrobase-router serve` process) that gets SIGKILL while a package
/// command runs leaves that command (it ignores SIGTERM). The next start kills it before the restore of the operation.
#[cfg(target_os = "linux")]
#[test]
fn g6_a_killed_router_leaves_no_job_at_the_next_start() {
    let parent = Arc::new(private_dir());
    let (root, gates) = (parent.path().join("root"), parent.path().join("gates"));
    let first = runtime();
    let spec = first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
        world.gate("hang-package");
        world.spec("extra-1.0.0")
    });
    drop(first);
    wait_stopped_children(parent.path());
    let second = runtime();
    let clean_up = second.block_on(async {
        let started = fifo(&gates.join("package-started"));
        let mut started = tokio::io::BufReader::new(pipe::Receiver::from_file(started).unwrap());
        let mut router = tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"))
            .args(["serve", "--root"])
            .arg(&root)
            .env("RUST_LOG", "info")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdout = tokio::io::BufReader::new(router.stdout.take().unwrap());
        let mut stderr = tokio::io::BufReader::new(router.stderr.take().unwrap());
        let mut ready = String::new();
        tokio::time::timeout(HANG_GUARD, stdout.read_line(&mut ready)).await.expect("a ready line").unwrap();
        assert!(ready.contains("\"ready\""), "{ready}");
        let mut cli = tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"))
            .arg("--root")
            .arg(&root)
            .args(["org", "package", "acme", "install", &spec])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(HANG_GUARD, started.read_line(&mut line)).await.expect("the command started").unwrap();
        let job = line.trim().parse::<u32>().unwrap();
        let clean_up = KillAtDrop(job, start_of(job));
        // The command can start before the router writes its pid file: the kill comes after the router's line of it.
        let written = async {
            let mut text = String::new();
            loop {
                text.clear();
                assert_ne!(stderr.read_line(&mut text).await.unwrap(), 0, "the router's log ended");
                if text.contains("a job started") && text.contains(&job.to_string()) {
                    return;
                }
            }
        };
        tokio::time::timeout(HANG_GUARD, written).await.expect("the router wrote the pid file of the job");
        router.kill().await.unwrap();
        tokio::time::timeout(HANG_GUARD, cli.wait()).await.expect("the CLI ended").unwrap();
        clean_up
    });
    drop(second);
    let job = clean_up.0;
    assert!(alive(job), "the kill of the router leaves the command");
    std::fs::remove_file(gates.join("hang-package")).unwrap();
    let capture = ferrobase_testlog::Capturing::start();
    let third = runtime();
    third.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        assert!(gone(job, None), "the start waited for the end of the job that it killed");
        let messages: Vec<String> = capture.all().into_iter().map(|event| event.message).collect();
        let reaped = messages.iter().position(|text| text.contains("leftover job")).unwrap_or_else(|| panic!("no reap: {messages:?}"));
        let restored =
            messages.iter().position(|text| text.contains("a stop cut was restored")).unwrap_or_else(|| panic!("no restore: {messages:?}"));
        assert!(reaped < restored, "the reap before the restore: {messages:?}");
        let operations = world.operations("acme").await;
        assert_eq!(operations.last().unwrap(), &("install".to_string(), OPERATION_RESTORED.to_string()), "{operations:?}");
        assert_eq!(world.hello("acme").await, "404");
    });
}

/// G14 (I1): a restore that fails keeps the operation open and its copy: the org does not open (a request gets 503),
/// with one `error` line. The next start restores it, and it opens.
#[test]
fn g14_a_failed_restore_keeps_the_org_closed_until_a_restore_ends() {
    let parent = Arc::new(private_dir());
    let capture = ferrobase_testlog::Capturing::start();
    let first = runtime();
    first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
        world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
        world.gate("fail-build");
        world.ops.fail_next_restore();
        // The error lines of the operation, apart from the stderr tail of the failed build (G16), which has its own line.
        let errors = || -> Vec<String> {
            capture
                .all()
                .into_iter()
                .filter(|event| event.level == tracing::Level::ERROR && !event.message.starts_with("a job failed"))
                .map(|event| event.message)
                .collect()
        };
        let errors_before = errors().len();
        let error = world.run(package_op("acme", PackageCommand::Upgrade, &[&world.spec("extra-1.1.0")])).await.unwrap_err();
        assert_eq!(error.code, "operation_failed", "{error}");
        let open = world.store.open_operations().await.unwrap();
        assert_eq!(open.len(), 1, "the operation stays open");
        assert!(pre_op_dir(&world.root, "acme", open[0].id).is_dir(), "the copy stays");
        assert!(matches!(world.lifecycle.get("acme").await.err(), Some(GetError::Unavailable { .. })));
        assert_eq!(world.hello("acme").await, "503");
        let errors = errors();
        assert_eq!(errors.len() - errors_before, 1, "one error line: {errors:?}");
    });
    drop(first);
    wait_stopped_children(parent.path());
    std::fs::remove_file(parent.path().join("gates/fail-build")).unwrap();
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        let operations = world.operations("acme").await;
        assert_eq!(operations.last().unwrap(), &("upgrade".to_string(), OPERATION_RESTORED.to_string()), "{operations:?}");
        assert!(world.store.open_operations().await.unwrap().is_empty());
        assert_eq!(world.hello("acme").await, "extra 1.0.0");
        assert!(!world.root.join("control/deploy/acme").read_dir().unwrap().any(|_| true), "no copy stays");
    });
}

/// G14 (B1, final review): the restore of the next start never goes over a write. While a failed restore keeps the
/// operation `restoring`, the org does not open, so a write gets 503 and lands nowhere. The start restores the copy;
/// then the write lands (the owner's reset link sets a password), and a later start keeps it: the new password signs
/// in and the link is used.
#[test]
fn g14_the_restore_of_the_start_never_goes_over_a_write() {
    let parent = Arc::new(private_dir());
    let new_password = "a long new passphrase for the owner 42";
    let first = runtime();
    let token = first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        let answer = world.create("acme", "basic").await;
        let token = token_of(&answer["owner"]);
        world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
        world.gate("fail-build");
        world.ops.fail_next_restore();
        let error = world.run(package_op("acme", PackageCommand::Upgrade, &[&world.spec("extra-1.1.0")])).await.unwrap_err();
        assert_eq!(error.code, "operation_failed", "{error}");
        assert_eq!(world.store.open_operations().await.unwrap().len(), 1, "the operation stays restoring");
        // With no fault of the build, only the open operation keeps the org closed.
        std::fs::remove_file(world.gates.join("fail-build")).unwrap();
        let body = json!({ "token": token, "password": new_password });
        let write = world.http("acme", "POST", "/api/auth/password/reset/confirm", Some(&body)).await;
        assert_eq!(write.0, 503, "the org does not open while the operation is restoring: {write:?}");
        token
    });
    drop(first);
    wait_stopped_children(parent.path());
    let body = json!({ "token": token, "password": new_password });
    let sign_in = json!({ "name": OWNER, "password": new_password });
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        assert!(world.store.open_operations().await.unwrap().is_empty(), "the start restored the operation");
        let write = world.http("acme", "POST", "/api/auth/password/reset/confirm", Some(&body)).await;
        assert_eq!(write.0, 204, "the write lands after the restore: {write:?}");
        tokio::time::timeout(HANG_GUARD, world.shards.stop_all(Duration::from_secs(30))).await.expect("the shards stopped");
    });
    drop(second);
    wait_stopped_children(parent.path());
    let third = runtime();
    third.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        let signed = world.http("acme", "POST", "/api/auth/sign-in", Some(&sign_in)).await;
        assert_eq!(signed.0, 200, "the write is still there after the next start: {signed:?}");
        let again = world.http("acme", "POST", "/api/auth/password/reset/confirm", Some(&body)).await;
        assert_ne!(again.0, 204, "the link stays used: {again:?}");
    });
}

/// G14 (B1): a second operation over an operation that a failed restore left open is refused with 409
/// `operation_open`: it does not copy the data that was not restored and does not open the org. The twin: the first
/// operation of the org passed.
#[tokio::test]
async fn g14_a_second_operation_over_a_failed_restore_is_refused() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
    world.gate("fail-build");
    world.ops.fail_next_restore();
    let error = world.run(package_op("acme", PackageCommand::Upgrade, &[&world.spec("extra-1.1.0")])).await.unwrap_err();
    assert_eq!(error.code, "operation_failed", "{error}");
    std::fs::remove_file(world.gates.join("fail-build")).unwrap();
    let open = world.store.open_operations().await.unwrap();
    assert_eq!(open.len(), 1, "the operation stays open");
    let error = world.run(package_op("acme", PackageCommand::Upgrade, &[&world.spec("extra-1.1.0")])).await.unwrap_err();
    assert_eq!((error.code, error.status), ("operation_open", 409), "{error}");
    let still = world.store.open_operations().await.unwrap();
    assert_eq!(still.iter().map(|op| op.id).collect::<Vec<_>>(), vec![open[0].id], "no second operation starts");
    assert!(!pre_op_dir(&world.root, "acme", open[0].id + 1).exists(), "no second copy");
    assert_eq!(world.hello("acme").await, "503", "the org stays closed");
}

/// G14 (B2): a restore that failed is tried again with no restart of the router: the retry restores the copy and the
/// old build, ends the operation, and the org opens with its old data. The twin: before the retry the org stays closed.
#[tokio::test]
async fn g14_the_retry_restores_a_failed_restore_with_no_restart() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
    world.gate("fail-build");
    world.ops.fail_next_restore();
    let error = world.run(package_op("acme", PackageCommand::Upgrade, &[&world.spec("extra-1.1.0")])).await.unwrap_err();
    assert_eq!(error.code, "operation_failed", "{error}");
    std::fs::remove_file(world.gates.join("fail-build")).unwrap();
    assert_eq!(world.hello("acme").await, "503", "the org stays closed before the retry");
    let tried = tokio::time::timeout(HANG_GUARD, world.admin.retry_restores()).await.expect("the retry ended");
    assert_eq!(tried, ["acme".to_string()]);
    assert!(world.store.open_operations().await.unwrap().is_empty(), "the operation ended");
    let operations = world.operations("acme").await;
    assert_eq!(operations.last().unwrap(), &("upgrade".to_string(), OPERATION_RESTORED.to_string()), "{operations:?}");
    assert_eq!(world.hello("acme").await, "extra 1.0.0");
    assert!(tokio::time::timeout(HANG_GUARD, world.admin.retry_restores()).await.expect("the retry ended").is_empty());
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
    wait_stopped_children(parent.path());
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
        binary: None,
    };
    world.requests();
    let spawned = world.privileged.spawn(form(inside.to_str().unwrap())).await;
    assert_eq!(spawned.map(|child| child.pid).unwrap_err(), PrivError::Code(Code::BadPath));
    assert!(world.requests().iter().any(|request| matches!(request, Request::Spawn { .. })), "the helper got the form");
    let spawned = world.privileged.spawn(form("--all")).await;
    assert_eq!(spawned.map(|child| child.pid).unwrap_err(), PrivError::Code(Code::BadName), "the helper refuses a flag as a spec");
    assert!(world.requests().iter().any(|request| matches!(request, Request::Spawn { .. })), "the helper got the flag");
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

/// C20 (plan 9-3, ruling 36): the copy of a data directory reads each directory in batches of at most `LIST_BATCH`
/// names and copies each entry of a large directory and of the directory below it.
#[test]
fn c20_copy_tree_batches() {
    let parent = crate::common::private_dir();
    let data = parent.path().join("data");
    let entries = 3 * LIST_BATCH + 7;
    let want: BTreeSet<String> = (0..entries).map(|n| format!("f{n}")).collect();
    std::fs::create_dir_all(data.join("big/sub")).unwrap();
    for name in &want {
        std::fs::write(data.join("big").join(name), "").unwrap();
    }
    std::fs::write(data.join("big/sub/g"), "g").unwrap();
    let copy = parent.path().join("deploy/acme/copy");
    let stats = ReadStats::default();
    copy_data_counted(&data, &copy, 1 << 20, &stats).unwrap();
    let names = |dir: &Path| -> BTreeSet<String> {
        std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
    };
    let mut want_big = want;
    want_big.insert("sub".into());
    assert_eq!(names(&copy.join("big")), want_big);
    assert_eq!(std::fs::read_to_string(copy.join("big/sub/g")).unwrap(), "g", "the directory after the large one is copied");
    assert_eq!(stats.max_read_seen(), LIST_BATCH, "no read gave more than LIST_BATCH names");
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
    wait_stopped_children(parent.path());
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
    // No wait for the end of the killed shard: the reap of the next start waits for it (fix round 2, important 1).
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
    world.advance_past_now(Duration::from_secs(6 * 60));
    let swept = tokio::time::timeout(HANG_GUARD, world.idle.sweep(world.timer.now_ms())).await.unwrap();
    assert_eq!(swept.parked, BTreeSet::from(["acme".to_string()]));
    let after_first = sets();
    assert!(after_first > 0, "no set: a backup ran before the park");

    // A fresh set: no backup.
    world.http("acme", "GET", "/api/extra/hello", None).await;
    world.advance_past_now(Duration::from_secs(6 * 60));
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
    assert_eq!(sweep(24).await.unwrap().parked, BTreeSet::new());
    assert_eq!(errors(), 1, "no try before 30 minutes");
    assert_eq!(sweep(6).await.unwrap().parked, BTreeSet::new());
    assert_eq!(errors(), 2, "the next try at 30 minutes");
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
    world.advance_past_now(Duration::from_secs(6 * 60));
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

/// G11, the static half: no code of the router names the control socket of the core (`control.sock`) outside a
/// comment: each control op goes through the shard's `POST /org/control` (ruling 42).
#[test]
fn g11_no_router_code_names_the_control_socket() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src];
    let mut found = Vec::new();
    let mut files = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            files += 1;
            for (n, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
                let code = line.split_once("//").map_or(line, |(code, _)| code);
                if code.contains("control.sock") {
                    found.push(format!("{}:{}", path.display(), n + 1));
                }
            }
        }
    }
    assert!(files > 10, "the scan read the sources");
    assert!(found.is_empty(), "code names control.sock: {found:?}");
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
        // The env file of each org (ruling 53); a purge deletes it too (R-9-4).
        let env_dir = world.root.join("control/orgs");
        if !env_dir.exists() {
            std::fs::create_dir(&env_dir).unwrap();
            std::fs::set_permissions(&env_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        for slug in ["acme", "beta"] {
            private_file(&env_dir.join(format!("{slug}.env")), "FERROBASE_TEST_VALUE=2\n");
            world.run(AdminOp::OrgDelete { slug: slug.into() }).await.unwrap();
        }
        world.run(AdminOp::OrgPurge { slug: "acme".into(), confirm: "acme".into() }).await.unwrap();
        let row = world.store.org_by_slug("acme").await.unwrap().unwrap();
        assert!(row.purged);
        assert!(!world.root.join("orgs/acme").exists(), "the directory is gone");
        assert!(!env_dir.join("acme.env").exists(), "the env file is gone");
        // The cut purge of beta: the row says `purging`, and the hook did not run.
        world.store.change_org("beta", OrgChange::Status(OrgStatus::Purging), "purging", world.timer.now_ms(), None).await.unwrap();
        assert!(world.root.join("orgs/beta").exists());
    });
    drop(first);
    wait_stopped_children(parent.path());
    let second = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        assert!(world.store.org_by_slug("beta").await.unwrap().unwrap().purged);
        assert!(!world.root.join("orgs/beta").exists(), "the start ended the cut purge");
        assert!(!world.root.join("control/orgs/beta.env").exists(), "the cut purge deleted the env file");
    });
}

/// The lines of the shard output in `capture` that hold `text`.
fn shard_lines_with(capture: &ferrobase_testlog::Capturing, text: &str) -> usize {
    capture.named("shard output").iter().filter(|event| event.field("text").is_some_and(|line| line.contains(text))).count()
}

/// G18 (spec gaps, item 3; R-11-3): an org whose store and backup target are local gets no S3 prefix, so its open logs
/// no `files_s3_keys_unused` and no `backup_s3_keys_unused`. The twin: an org of a plan with a backup bucket gets the
/// backup prefix, and its open logs `backup_s3_keys_unused` (the target stays local): the test reads the lines of the
/// shard. The output of a shard is in the log when its stop ends.
#[tokio::test]
async fn g18_a_local_store_gets_no_s3_prefix_and_no_unused_key_warning() {
    let capture = ferrobase_testlog::Capturing::start();
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    world.create("beta", "bucketed").await;
    let acme = set_json(&world.root, "acme");
    assert_eq!(acme.get("backup.s3.prefix"), None, "{acme:?}");
    assert_eq!(acme.get("files.s3.prefix"), None, "{acme:?}");
    let beta = set_json(&world.root, "beta");
    let beta_id = world.store.org_by_slug("beta").await.unwrap().unwrap().id;
    assert_eq!(beta.get("backup.s3.prefix"), Some(&Value::String(beta_id)), "{beta:?}");
    assert_eq!(beta.get("files.s3.prefix"), None, "{beta:?}");
    tokio::time::timeout(HANG_GUARD, world.shards.stop_all(Duration::from_secs(30))).await.expect("the shards stopped");
    assert_eq!(shard_lines_with(&capture, "files_s3_keys_unused"), 0);
    assert_eq!(shard_lines_with(&capture, "backup_s3_keys_unused"), 1, "only the org of the bucket warns");
}

/// G19 (spec gaps, item 2; R-11-2): `shard list` gives each shard of the placement with its name, key (app directory
/// and binary hash), generation, pid, slot, orgs, cap, and whether it is full or ending. Two orgs of the shared plan
/// do not fill the shared shard (cap 3), a third fills it; the org of the plan that does not share has its own shard
/// (cap 1), which its one org fills.
#[tokio::test]
async fn g19_shard_list_gives_each_shard_with_its_orgs() {
    let world = World::start(Mode::Direct).await;
    for slug in ["acme", "beta"] {
        world.create(slug, "basic").await;
    }
    world.create("solo", "solo").await;
    let listed = world.run(AdminOp::ShardList).await;
    assert!(listed.is_ok(), "shard list answers: {listed:?}");
    let listed = listed.unwrap();
    let shards = listed["shards"].as_array().unwrap_or_else(|| panic!("a list: {listed}"));
    assert_eq!(shards.len(), 2, "{listed}");
    let app = world.parent.path().join("fixture/app").canonicalize().unwrap();
    let binary = sha256_file(&world.parent.path().join("ferrobase")).unwrap();
    let orgs = |shard: &Value| shard["orgs"].as_array().unwrap().iter().map(|org| org.as_str().unwrap().to_string()).collect::<Vec<_>>();
    let shared = shards.iter().find(|shard| shard["shared"] == true).unwrap_or_else(|| panic!("a shared shard: {listed}"));
    let own = shards.iter().find(|shard| shard["shared"] == false).unwrap_or_else(|| panic!("a shard of its own: {listed}"));
    assert_eq!(orgs(shared), ["acme", "beta"]);
    assert_eq!(orgs(own), ["solo"]);
    let handles = world.placement.running();
    // (shard, cap, full): a shard of its own takes one org, so its one org fills it.
    for (shard, cap, full) in [(shared, 3, false), (own, 1, true)] {
        assert_eq!(shard["app"].as_str(), Some(app.to_str().unwrap()), "{shard}");
        assert_eq!(shard["binary"].as_str(), Some(binary.as_str()), "{shard}");
        assert_eq!(shard["slot"], Value::Null, "Direct mode has no slot: {shard}");
        assert_eq!(shard["cap"], cap, "{shard}");
        assert_eq!(shard["full"], full, "{shard}");
        assert_eq!(shard["ending"], false, "{shard}");
        let (handle, _) = handles.iter().find(|(handle, _)| shard["name"].as_str() == Some(handle.name.as_str())).unwrap();
        assert_eq!(shard["generation"].as_u64(), Some(handle.generation), "{shard}");
        assert_eq!(shard["pid"].as_u64(), Some(u64::from(handle.pid)), "{shard}");
        // `kill(pid, 0)`, not `/proc/<pid>`: macOS has no `/proc`. As the old check, it states that the pid exists.
        let pid = nix::unistd::Pid::from_raw(i32::try_from(handle.pid).unwrap());
        assert_eq!(nix::sys::signal::kill(pid, None), Ok(()), "the pid runs: {shard}");
    }
    world.create("gamma", "basic").await;
    let listed = world.run(AdminOp::ShardList).await.unwrap();
    let full: Vec<bool> =
        listed["shards"].as_array().unwrap().iter().filter(|shard| shard["shared"] == true).map(|shard| shard["full"] == true).collect();
    assert_eq!(full, [true], "three orgs fill the shared shard: {listed}");
}

/// The events of the org `slug` from `from` on: (kind, detail).
async fn events_from(world: &World, slug: &str, from: usize) -> Vec<(String, Option<String>)> {
    let id = world.store.org_by_slug(slug).await.unwrap().unwrap().id;
    world.store.events(&id).await.unwrap().into_iter().skip(from).map(|event| (event.kind, event.detail)).collect()
}

/// The `op` and `state` of the detail of an operation event.
fn op_state(detail: Option<&String>) -> (String, String) {
    let detail: Value = serde_json::from_str(detail.unwrap()).unwrap();
    (detail["op"].as_str().unwrap().to_string(), detail["state"].as_str().unwrap().to_string())
}

/// G20 (spec gaps, item 4; ruling 23): a package operation writes `operation_started` and `operation_ended` events
/// with its id, kind and state; a failed one ends `restored`. A refused open writes one `refused` event with its
/// reason; the same reason again writes no row until the org opens; after the open the next refusal has its row again.
#[tokio::test]
async fn g20_operations_and_refused_opens_are_events() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    let start = events_from(&world, "acme", 0).await.len();
    world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await.unwrap();
    world.gate("fail-package");
    world.run(package_op("acme", PackageCommand::Upgrade, &[&world.spec("extra-1.1.0")])).await.unwrap_err();
    std::fs::remove_file(world.gates.join("fail-package")).unwrap();
    let ops: Vec<(String, (String, String))> = events_from(&world, "acme", start)
        .await
        .into_iter()
        .filter(|(kind, _)| kind.starts_with("operation_"))
        .map(|(kind, detail)| (kind, op_state(detail.as_ref())))
        .collect();
    let pair = |kind: &str, op: &str, state: &str| (kind.to_string(), (op.to_string(), state.to_string()));
    assert_eq!(
        ops,
        [
            pair("operation_started", "install", "started"),
            pair("operation_ended", "install", "done"),
            pair("operation_started", "upgrade", "started"),
            pair("operation_ended", "upgrade", "restored"),
        ]
    );

    // A refused open: an operation with no end keeps the org closed.
    assert!(world.lifecycle.close("acme").await.unwrap());
    let id = world.store.org_by_slug("acme").await.unwrap().unwrap().id;
    let held = world.store.start_operation(&id, "install", world.timer.now_ms()).await.unwrap();
    let from = events_from(&world, "acme", 0).await.len();
    assert_eq!(world.hello("acme").await, "503");
    assert_eq!(world.hello("acme").await, "503");
    let refused: Vec<_> = events_from(&world, "acme", from).await.into_iter().filter(|(kind, _)| kind == "refused").collect();
    assert_eq!(refused, [("refused".to_string(), Some("operation".to_string()))], "one row for the same reason");
    world.store.end_operation(held, "restored", world.timer.now_ms(), None).await.unwrap();
    assert_eq!(world.hello("acme").await, "extra 1.0.0");
    assert!(world.lifecycle.close("acme").await.unwrap());
    world.store.start_operation(&id, "install", world.timer.now_ms()).await.unwrap();
    assert_eq!(world.hello("acme").await, "503");
    let kinds: Vec<String> = events_from(&world, "acme", from).await.into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, ["refused", "operation_ended", "open", "close", "operation_started", "refused"]);
}

/// The count of `ferrobase build` commands that ran in the router of `parent` (the wrapper writes each command line).
fn builds_run(parent: &Path) -> usize {
    std::fs::read_to_string(parent.join("gates/args")).unwrap_or_default().lines().filter(|line| line.starts_with("build ")).count()
}

/// The stored stamp of the build of `slug` (`orgs.inputs_hash`).
async fn stamp(world: &World, slug: &str) -> Option<String> {
    world.store.org_by_slug(slug).await.unwrap().unwrap().inputs_hash
}

/// The org env source `control/orgs/<slug>.env` with `text`.
fn org_env(world: &World, slug: &str, text: &str) {
    let dir = world.root.join("control/orgs");
    if !dir.exists() {
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    private_file(&dir.join(format!("{slug}.env")), text);
}

/// The route of the demo package that G21's change of the app directory adds.
const STAMP_ROUTE: &str = "/api/demo/stamp";

/// G21 (spec gaps, item 1; ruling 10, R-11-1): an open with no change of the inputs runs no build (the twin). A plan
/// change with no `--now` says that it applies at the next open; the next open builds, and the new value is live: the
/// open sends the `set` of the new plan (the plan `bucketed` gives the backup prefix, R-11-3).
#[tokio::test]
async fn g21_a_plan_change_rebuilds_at_the_next_open() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    let (built, old) = (builds_run(world.parent.path()), stamp(&world, "acme").await);
    world.lifecycle.close("acme").await.unwrap();
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 404, "the org opens");
    assert_eq!(builds_run(world.parent.path()), built, "no change: no build");

    let answer = world.run(AdminOp::OrgPlan { slug: "acme".into(), plan: "bucketed".into(), now: false }).await.unwrap();
    assert!(answer["note"].as_str().is_some_and(|note| note.contains("applies at the next open")), "{answer}");
    assert_eq!(builds_run(world.parent.path()), built, "the plan change itself builds nothing");
    assert!(world.lifecycle.close("acme").await.unwrap(), "the org was open");
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 404, "the org opens");
    assert_eq!(builds_run(world.parent.path()), built + 1, "the next open built");
    assert_ne!(stamp(&world, "acme").await, old);
    let id = world.store.org_by_slug("acme").await.unwrap().unwrap().id;
    assert_eq!(set_json(&world.root, "acme").get("backup.s3.prefix"), Some(&Value::String(id)), "the new plan is live");
}

/// G21: a change of an env source rebuilds at the next open. While the build runs, a request that stops waiting gets
/// `Starting` (ruling 12); the open goes on, and the new value is live: the line is in the org's `operator.env`, and the
/// shard opens the new build, whose public env (`FERROBASE_PUBLIC_*`, in the inputs of the build) it checks.
#[tokio::test]
async fn g21_an_env_change_rebuilds_at_the_next_open() {
    use std::io::Write as _;

    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    let (built, old) = (builds_run(world.parent.path()), stamp(&world, "acme").await);
    world.lifecycle.close("acme").await.unwrap();
    org_env(&world, "acme", "FERROBASE_PUBLIC_STAMP=v2\n");
    let mut hold = fifo(&world.gates.join("hold-build"));
    let started = fifo(&world.gates.join("build-started"));
    let mut started = tokio::io::BufReader::new(pipe::Receiver::from_file(started).unwrap());
    let lifecycle = world.lifecycle.clone();
    let get = ferrobase_spawn::spawn(async move { lifecycle.get("acme").await.map(|request| request.slug().to_string()) });
    let mut line = String::new();
    tokio::time::timeout(HANG_GUARD, started.read_line(&mut line)).await.expect("the build started").unwrap();
    assert_eq!(world.lifecycle.get_within("acme", Duration::ZERO).await.unwrap_err(), GetError::Starting);
    writeln!(hold, "go").unwrap();
    let opened = tokio::time::timeout(HANG_GUARD, get).await.expect("the open ended").unwrap();
    assert_eq!(opened.as_deref(), Ok("acme"));
    assert_eq!(builds_run(world.parent.path()), built + 1);
    assert_ne!(stamp(&world, "acme").await, old);
    let env = std::fs::read_to_string(world.root.join("orgs/acme/runtime/operator.env")).unwrap();
    assert!(env.contains("FERROBASE_PUBLIC_STAMP=v2"), "{env}");
}

/// G21: a change of the app directory rebuilds at the next open. The router does not hash the app directory: the shard
/// compares the inputs of the build with the org's app (`prebuilt_mismatch`), and the router builds and opens again
/// once. The new value is live: the new route answers.
#[tokio::test]
async fn g21_an_app_change_rebuilds_at_the_next_open() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    let built = builds_run(world.parent.path());
    world.lifecycle.close("acme").await.unwrap();
    let server = world.parent.path().join("fixture/app/packages/demo/server/index.ts");
    let mut code = std::fs::read_to_string(&server).unwrap();
    code.push_str("\nroutes.get('/stamp', async () => new Response('v2'), { public: true })\n");
    std::fs::write(&server, code).unwrap();
    let (status, body) = world.http("acme", "GET", STAMP_ROUTE, None).await;
    assert_eq!((status, dechunk(&body).as_str()), (200, "v2"), "the new route is live");
    assert_eq!(builds_run(world.parent.path()), built + 1);
}

/// G21: a change of the binary rebuilds at the first open after the restart of the router, not at the start (R-11-1:
/// lazy). The new binary is the wrapper with one more line.
#[test]
fn g21_a_binary_change_rebuilds_at_the_next_open() {
    let parent = Arc::new(private_dir());
    let first = runtime();
    let old = first.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), true).await;
        world.create("acme", "basic").await;
        tokio::time::timeout(HANG_GUARD, world.shards.stop_all(Duration::from_secs(30))).await.expect("the shards stopped");
        stamp(&world, "acme").await
    });
    drop(first);
    wait_stopped_children(parent.path());
    let bin = parent.path().join("ferrobase");
    let text = std::fs::read_to_string(&bin).unwrap();
    std::fs::write(&bin, text.replacen('\n', "\n# the new binary\n", 1)).unwrap();
    let built = builds_run(parent.path());
    let second = runtime();
    second.block_on(async {
        let world = World::start_in(Mode::Direct, Arc::clone(&parent), false).await;
        assert_eq!(builds_run(parent.path()), built, "the start builds nothing");
        assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 404, "the org opens");
        assert_eq!(builds_run(parent.path()), built + 1, "the first open built");
        assert_ne!(stamp(&world, "acme").await, old);
    });
}

/// G21: a failed build at the open gives `Unavailable`, with its code in the `error` line and in the `refused` event;
/// the old build is not used. The next request in the retry time starts no build. After the retry time, with the
/// cause gone, the open builds and passes.
#[tokio::test]
async fn g21_a_failed_build_gives_unavailable_with_its_code() {
    let capture = ferrobase_testlog::Capturing::start();
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    let built = builds_run(world.parent.path());
    world.lifecycle.close("acme").await.unwrap();
    org_env(&world, "acme", "FERROBASE_PUBLIC_STAMP=v2\n");
    world.gate("fail-build");
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 503);
    assert_eq!(builds_run(world.parent.path()), built + 1);
    let lines: Vec<_> = capture.all().into_iter().filter(|event| event.field("code") == Some("compile_error")).collect();
    assert!(lines.iter().any(|event| event.level == tracing::Level::ERROR), "an error line with the code");
    let refused: Vec<_> = events_from(&world, "acme", 0).await.into_iter().filter(|(kind, _)| kind == "refused").collect();
    assert_eq!(refused, [("refused".to_string(), Some("build_failed:compile_error".to_string()))]);
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 503);
    assert_eq!(builds_run(world.parent.path()), built + 1, "no new build in the retry time");
    std::fs::remove_file(world.gates.join("fail-build")).unwrap();
    world.clock.advance(ferrobase_router::lifecycle::BUILD_RETRY);
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 404, "the org opens");
    assert_eq!(builds_run(world.parent.path()), built + 2);
}

/// G21 (re-review I1): a package operation in the retry time of a failed build at the open builds the org again and
/// opens it with its new build: the refusal of the failed build holds only while the row names the build of the
/// failure. The twin: a request before the operation is still refused with no new build.
#[tokio::test]
async fn g21_a_package_operation_in_the_retry_time_opens_with_its_new_build() {
    let world = World::start(Mode::Direct).await;
    world.create("acme", "basic").await;
    world.lifecycle.close("acme").await.unwrap();
    org_env(&world, "acme", "FERROBASE_PUBLIC_STAMP=v2\n");
    world.gate("fail-build");
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 503);
    std::fs::remove_file(world.gates.join("fail-build")).unwrap();
    let built = builds_run(world.parent.path());
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 503, "the twin: still refused in the retry time");
    assert_eq!(builds_run(world.parent.path()), built, "the twin: no new build");
    let done = world.run(package_op("acme", PackageCommand::Install, &[&world.spec("extra-1.0.0")])).await;
    assert_eq!(done.map(|answer| answer["operation"]["state"].clone()).map_err(|error| error.code), Ok(json!("done")));
    assert_eq!(world.hello("acme").await, "extra 1.0.0", "the org opens with its new build");
}

/// The gives of the org directory of `slug` to a slot among `requests` (the in-process helper's record).
fn gives_to_a_slot(requests: &[Request], slug: &str) -> usize {
    requests
        .iter()
        .filter(|request| matches!(request, Request::Give { target: GiveTarget::Org(org), to: Owner::Slot(_) } if org == slug))
        .count()
}

/// Appends a route to the demo package of the app of `world` (a change of the app directory, which the router does
/// not hash); gives the path of the changed file.
fn change_app(world: &World) -> PathBuf {
    let server = world.parent.path().join("fixture/app/packages/demo/server/index.ts");
    let mut code = std::fs::read_to_string(&server).unwrap();
    code.push_str("\nroutes.get('/stamp', async () => new Response('v2'), { public: true })\n");
    std::fs::write(&server, code).unwrap();
    server
}

/// G21 (B4): after a change of the app directory, the shard refuses the build (`prebuilt_mismatch`) and the build of
/// the stale path fails. A second request in the retry time is refused with the same code before the loop of the
/// shards: no build, and no give of the directory to a shard. The twin: the first request gave the directory to a
/// shard.
#[tokio::test]
async fn g21_a_failed_stale_build_refuses_the_next_request_with_no_shard() {
    let mut world = World::start(Mode::Helper).await;
    world.create("acme", "basic").await;
    world.lifecycle.close("acme").await.unwrap();
    change_app(&world);
    world.gate("fail-build");
    world.requests();
    let built = builds_run(world.parent.path());
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 503);
    assert_eq!(builds_run(world.parent.path()), built + 1, "the stale path built once");
    assert!(gives_to_a_slot(&world.requests(), "acme") > 0, "the first request gave the directory to a shard");
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 503);
    assert_eq!(builds_run(world.parent.path()), built + 1, "no new build in the retry time");
    assert_eq!(gives_to_a_slot(&world.requests(), "acme"), 0, "no shard got the directory");
    let refused: Vec<_> = events_from(&world, "acme", 0).await.into_iter().filter(|(kind, _)| kind == "refused").collect();
    // The same reason twice in a row is one event.
    assert_eq!(refused, [("refused".to_string(), Some("build_failed:compile_error".to_string()))]);
}

/// G21 (B4): a shard that refuses the new build too (a second `prebuilt_mismatch`: the app changed again after the
/// build) gives a refusal, and a request in the retry time is refused before the loop of the shards: no build and no
/// give of the directory to a shard.
#[tokio::test]
async fn g21_a_second_prebuilt_mismatch_is_refused_and_not_tried_again() {
    let mut world = World::start(Mode::Helper).await;
    world.create("acme", "basic").await;
    world.lifecycle.close("acme").await.unwrap();
    let server = change_app(&world);
    std::fs::write(world.gates.join("change-app-after-build"), server.display().to_string()).unwrap();
    world.requests();
    let built = builds_run(world.parent.path());
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 503);
    assert_eq!(builds_run(world.parent.path()), built + 1, "the stale path built once");
    let refused: Vec<_> = events_from(&world, "acme", 0).await.into_iter().filter(|(kind, _)| kind == "refused").collect();
    assert_eq!(refused, [("refused".to_string(), Some("prebuilt_mismatch".to_string()))]);
    world.requests();
    assert_eq!(world.http("acme", "GET", STAMP_ROUTE, None).await.0, 503);
    assert_eq!(builds_run(world.parent.path()), built + 1, "no new build in the retry time");
    assert_eq!(gives_to_a_slot(&world.requests(), "acme"), 0, "no shard got the directory");
}

/// The `set.json` of the org `slug`.
fn set_json(root: &Path, slug: &str) -> serde_json::Map<String, Value> {
    serde_json::from_str(&std::fs::read_to_string(root.join("orgs").join(slug).join("runtime/set.json")).unwrap()).unwrap()
}
