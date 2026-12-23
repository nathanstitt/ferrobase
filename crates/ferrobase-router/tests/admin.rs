//! Task 3: the admin socket `<root>/control/admin.sock` and the CLI (plan 9-2, rulings 5, 32 and 51; checklist 24, 32,
//! 38 and 54). The router of a test runs in the test process with a recording hook and a `TestClock`; the CLI runs as
//! a child process, as an operator runs it. A4 moves the test clock: no test waits on real time.
use std::{
    collections::BTreeSet,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ferrobase_router::{
    admin::{self, ADMIN_SOCKET, Admin, AdminHooks, AdminOp, HookFuture, MAX_BODY, REQUEST_TIME, allowed},
    root::Root,
    settings::{PrivMode, RouterSettings},
    store::{NewOrg, OperationRow, OrgRow, OrgStatus, STORE_FILE, Store},
};
use ferrobase_sync::test_support::{HANG_GUARD, TestClock};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::common::{minimal_to_serve, private_dir};

/// The plans of the test settings.
const PLANS: &str = "[plans.small]\nshared = true\n[plans.large]\nshared = false\n";

/// A hook of the test: it records each call as `(hook, slug, status of the row that it got)`.
#[derive(Default)]
struct Recording {
    calls: Mutex<Vec<(&'static str, String, OrgStatus)>>,
}

impl Recording {
    fn record(&self, hook: &'static str, org: &OrgRow) -> HookFuture<'static> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).push((hook, org.slug.clone(), org.status));
        Box::pin(std::future::ready(Ok(())))
    }

    fn calls(&self) -> Vec<(&'static str, String, OrgStatus)> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl AdminHooks for Recording {
    fn on_suspend<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record("on_suspend", org)
    }

    fn on_delete<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record("on_delete", org)
    }

    fn on_purge<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record("on_purge", org)
    }

    fn on_plan_now<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record("on_plan_now", org)
    }
}

/// A root of the test with the plans `small` and `large`, its store, and a router in the test process.
struct Fixture {
    _parent: tempfile::TempDir,
    root: Root,
    store: Store,
    hooks: Arc<Recording>,
    clock: TestClock,
    admin: Arc<Admin>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// A checked root of the test in `parent` (`Direct` mode) with `router.toml` = `minimal_to_serve()` and [`PLANS`].
fn new_root(parent: &tempfile::TempDir) -> Root {
    let root = parent.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("router.toml"), format!("{}\n{PLANS}", minimal_to_serve())).unwrap();
    std::fs::set_permissions(root.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
    Root::check(&root, PrivMode::Direct).unwrap()
}

impl Fixture {
    /// A router whose peer check compares with `own_uid`.
    async fn with_uid(own_uid: u32) -> Fixture {
        let parent = private_dir();
        let root = new_root(&parent);
        let store = Store::open(&root).unwrap();
        let settings = RouterSettings::load(root.path()).unwrap();
        let clock = TestClock::at(1_000_000);
        let hooks = Arc::new(Recording::default());
        let admin = Arc::new(Admin::start(store.clone(), &settings, hooks.clone(), Arc::new(clock.clone())).await.unwrap());
        let listener = admin::bind(&root).unwrap();
        let server = ferrobase_spawn::spawn(admin::serve_as(listener, Arc::clone(&admin), own_uid));
        Fixture { _parent: parent, root, store, hooks, clock, admin, server }
    }

    /// A router of the test's own uid.
    async fn new() -> Fixture {
        Fixture::with_uid(nix::unistd::geteuid().as_raw()).await
    }

    /// Makes the org `slug` (plan `small`, app `main`) with the status `status`.
    async fn org(&self, slug: &str, status: OrgStatus) -> OrgRow {
        let new = NewOrg { slug: slug.to_owned(), plan: "small".to_owned(), app: "main".to_owned(), hidden: false };
        self.store.create_org(new, 5).await.unwrap();
        self.store.set_status(slug, status).await.unwrap();
        self.row(slug).await
    }

    async fn row(&self, slug: &str) -> OrgRow {
        self.store.org_by_slug(slug).await.unwrap().unwrap()
    }

    /// Each org row, for a check that a refusal changed nothing.
    async fn rows(&self) -> Vec<OrgRow> {
        self.store.orgs().await.unwrap()
    }

    fn socket(&self) -> PathBuf {
        self.root.path().join(ADMIN_SOCKET)
    }
}

/// What the CLI gave: true for a zero exit, the JSON of stdout (or `null`), and stderr.
struct Cli {
    ok: bool,
    out: Value,
    err: String,
}

/// Runs `ferrobase-router --root <root> <args>` as a child process.
async fn cli(root: &Path, args: &[&str]) -> Cli {
    let output =
        tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router")).arg("--root").arg(root).args(args).kill_on_drop(true).output();
    let output = tokio::time::timeout(HANG_GUARD, output).await.expect("the CLI ended").unwrap();
    let out = if output.stdout.is_empty() { Value::Null } else { serde_json::from_slice(&output.stdout).unwrap() };
    Cli { ok: output.status.success(), out, err: String::from_utf8_lossy(&output.stderr).into_owned() }
}

/// The CLI with `args` must succeed; its JSON.
async fn cli_ok(root: &Path, args: &[&str]) -> Value {
    let done = cli(root, args).await;
    assert!(done.ok, "{args:?}: {}", done.err);
    done.out
}

/// The CLI with `args` must fail with the code `code`.
async fn cli_refused(root: &Path, args: &[&str], code: &str) {
    let done = cli(root, args).await;
    assert!(!done.ok, "{args:?} passed: {}", done.out);
    assert!(done.err.contains(&format!(": {code}: ")), "{args:?}: {}", done.err);
}

/// Each path below `root` with its kind and mode, except the store files and the socket.
fn tree(root: &Path) -> BTreeSet<(PathBuf, bool, u32)> {
    let mut found = BTreeSet::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            let name = relative.to_string_lossy().into_owned();
            if name.starts_with(STORE_FILE) || name == ADMIN_SOCKET {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path).unwrap();
            found.insert((relative, meta.is_dir(), meta.permissions().mode()));
            if meta.is_dir() {
                todo.push(path);
            }
        }
    }
    found
}

/// The kinds of the events of the org `slug`.
async fn event_kinds(fixture: &Fixture, slug: &str) -> Vec<String> {
    let org = fixture.row(slug).await;
    fixture.store.events(&org.id).await.unwrap().into_iter().map(|event| event.kind).collect()
}

/// A1: each op through the CLI. Each op changes only the store (status, flag, plan, an event) and calls its hook once,
/// after the change; `shard list` is `not_ready`, and a create of an app that router.toml does not have and a package
/// operation of an org that is not active change nothing. Each wrong move
/// is refused with no change and no hook (the twins of the moves that pass).
#[tokio::test]
async fn a1_each_op_through_the_cli() {
    let fixture = Fixture::new().await;
    let root = fixture.root.path().to_path_buf();
    fixture.org("acme", OrgStatus::Active).await;
    fixture.org("beta", OrgStatus::Suspended).await;
    let tree_before = tree(&root);

    let listed = cli_ok(&root, &["org", "list"]).await;
    let slugs: Vec<&str> = listed["orgs"].as_array().unwrap().iter().map(|org| org["slug"].as_str().unwrap()).collect();
    assert_eq!(slugs, ["acme", "beta"]);
    let shown = cli_ok(&root, &["org", "show", "acme"]).await;
    assert_eq!(
        (shown["org"]["status"].as_str(), shown["org"]["plan"].as_str(), shown["org"]["app"].as_str()),
        (Some("active"), Some("small"), Some("main"))
    );
    assert_eq!(shown["org"]["hidden"], false);
    assert!(fixture.hooks.calls().is_empty(), "a read calls no hook");

    // Suspend, then resume: one hook call for the suspend, after the change.
    let suspended = cli_ok(&root, &["org", "suspend", "acme"]).await;
    assert_eq!(suspended["org"]["status"], "suspended");
    assert_eq!(fixture.row("acme").await.status, OrgStatus::Suspended);
    assert_eq!(fixture.hooks.calls(), [("on_suspend", "acme".to_owned(), OrgStatus::Suspended)]);
    cli_ok(&root, &["org", "resume", "acme"]).await;
    assert_eq!(fixture.row("acme").await.status, OrgStatus::Active);

    // Hide and unhide: the flag only.
    cli_ok(&root, &["org", "hide", "acme"]).await;
    assert!(fixture.row("acme").await.hidden);
    cli_ok(&root, &["org", "unhide", "acme"]).await;
    assert!(!fixture.row("acme").await.hidden);

    // A plan change; with --now the hook runs once and the answer says that the org is offline for the build.
    let later = cli_ok(&root, &["org", "plan", "acme", "large"]).await;
    assert_eq!(fixture.row("acme").await.plan, "large");
    assert!(later["note"].as_str().is_some_and(|note| note.contains("applies at the next open")), "{later}");
    let now = cli_ok(&root, &["org", "plan", "acme", "small", "--now"]).await;
    assert_eq!(fixture.row("acme").await.plan, "small");
    assert!(now["note"].as_str().is_some_and(|note| note.contains("offline")), "{now}");

    // Delete, then purge.
    cli_ok(&root, &["org", "delete", "acme"]).await;
    assert_eq!(fixture.row("acme").await.status, OrgStatus::Archived);
    let purged = cli_ok(&root, &["org", "purge", "acme", "--confirm", "acme"]).await;
    assert_eq!(fixture.row("acme").await.status, OrgStatus::Purging);
    assert!(purged["note"].as_str().is_some_and(|note| note.contains("backups/local")), "{purged}");
    assert_eq!(
        fixture.hooks.calls(),
        [
            ("on_suspend", "acme".to_owned(), OrgStatus::Suspended),
            ("on_plan_now", "acme".to_owned(), OrgStatus::Active),
            ("on_delete", "acme".to_owned(), OrgStatus::Archived),
            ("on_purge", "acme".to_owned(), OrgStatus::Purging),
        ]
    );
    let events = cli_ok(&root, &["org", "events", "acme"]).await;
    let kinds: Vec<&str> = events["events"].as_array().unwrap().iter().map(|event| event["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["suspended", "resumed", "hidden", "unhidden", "plan", "plan", "deleted", "purging"]);
    assert_eq!(kinds, event_kinds(&fixture, "acme").await);

    // The ops of later tasks, and the wrong moves: refused, with no change and no hook.
    let rows = fixture.rows().await;
    let calls = fixture.hooks.calls().len();
    // Task 9: router.toml of the fixture has no app, and beta is not active.
    cli_refused(&root, &["org", "create", "new", "--plan", "small", "--app", "main", "--owner-email", "o@example.test"], "unknown_app")
        .await;
    cli_refused(&root, &["org", "package", "beta", "install", "some-package"], "bad_status").await;
    cli_refused(&root, &["shard", "list"], "not_ready").await;
    cli_refused(&root, &["org", "resume", "acme"], "bad_status").await;
    cli_refused(&root, &["org", "suspend", "beta"], "bad_status").await;
    cli_refused(&root, &["org", "hide", "acme"], "bad_status").await;
    cli_refused(&root, &["org", "plan", "beta", "small", "--now"], "bad_status").await;
    cli_refused(&root, &["org", "plan", "beta", "gold"], "unknown_plan").await;
    cli_refused(&root, &["org", "delete", "acme"], "bad_status").await;
    cli_refused(&root, &["org", "show", "nobody"], "unknown_org").await;
    cli_refused(&root, &["org", "suspend", "nobody"], "unknown_org").await;
    assert_eq!(fixture.rows().await, rows, "a refusal changes no row");
    assert_eq!(fixture.hooks.calls().len(), calls, "a refusal calls no hook");
    assert_eq!(tree(&root), tree_before, "the ops change only the store");
}

/// A1: the router as a child process (`ferrobase-router serve --root`): it writes its ready line after the bind of
/// `admin.sock` (0600), and the CLI changes its store.
#[tokio::test]
async fn a1_the_cli_against_a_router_in_a_child() {
    let parent = private_dir();
    let root = new_root(&parent);
    {
        let store = Store::open(&root).unwrap();
        let new = NewOrg { slug: "acme".to_owned(), plan: "small".to_owned(), app: "main".to_owned(), hidden: false };
        store.create_org(new, 5).await.unwrap();
        store.set_status("acme", OrgStatus::Active).await.unwrap();
    }
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"))
        .args(["serve", "--root"])
        .arg(root.path())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(HANG_GUARD, tokio::io::AsyncBufReadExt::read_line(&mut stdout, &mut line)).await.expect("a ready line").unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    let socket = root.path().join(ADMIN_SOCKET);
    // The front binds port 0 of loopback in the test settings and gives the port that it got.
    let http: std::net::SocketAddr = ready["httpAddress"].as_str().unwrap().parse().unwrap();
    assert!(http.ip().is_loopback() && http.port() != 0, "the front address: {http}");
    let expected = json!({"event": "ready", "adminSocket": socket.to_str().unwrap(), "httpAddress": http.to_string(), "reaped": []});
    assert_eq!(ready, expected);
    assert_eq!(std::fs::symlink_metadata(&socket).unwrap().permissions().mode() & 0o7777, 0o600);
    let suspended = cli_ok(root.path(), &["org", "suspend", "acme"]).await;
    assert_eq!(suspended["org"]["status"], "suspended");
    let shown = cli_ok(root.path(), &["org", "show", "acme"]).await;
    assert_eq!(shown["org"]["status"], "suspended");
    child.kill().await.unwrap();
}

/// C8 (ruling 23): `serve` logs to stderr and to its log database `<root>/control/db/logs.sqlite`: the `warn` of the
/// start with no `shards.cgroupRoot` reaches both. SIGTERM stops the router with the exit code 0 (ruling 19), and the
/// line is in the database after the stop.
#[tokio::test]
async fn c8_serve_logs_to_stderr_and_to_its_log_database() {
    let parent = private_dir();
    let root = new_root(&parent);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"))
        .args(["serve", "--root"])
        .arg(root.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(HANG_GUARD, tokio::io::AsyncBufReadExt::read_line(&mut stdout, &mut line)).await.expect("a ready line").unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["event"], "ready", "{line}");
    let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id().unwrap()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    let output = tokio::time::timeout(HANG_GUARD, child.wait_with_output()).await.expect("the router stops").unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "the stop ends with 0: {:?}: {stderr}", output.status);
    assert!(stderr.contains("cgroups_off"), "the warn reaches stderr: {stderr}");
    let file = ferrobase_log::database::log_file(&root.path().join("control"));
    let query =
        ferrobase_log::read::Query { min_level: tracing::Level::WARN, since: None, grep: Some("cgroups_off".to_string()), limit: 10 };
    let (lines, _) = ferrobase_log::read::read(&file, &query, i64::MAX).unwrap();
    assert_eq!(lines.len(), 1, "the warn reaches the log database once");
}

/// A2 (ruling 32, checklist 54): `allowed` takes the router's own uid and root, and refuses each other uid. The
/// accept path uses it: a router whose own uid is another than the test's refuses the test (the connection closes with
/// no answer); the twin, a router of the test's uid, answers.
#[tokio::test]
async fn a2_the_peer_check() {
    let own = 1000;
    assert!(allowed(own, own));
    assert!(allowed(0, own));
    for other in [1, 999, 1001, 65_534, u32::MAX] {
        assert!(!allowed(other, own), "{other}");
    }
    assert!(allowed(0, 0));
    assert!(!allowed(own, 0), "a root router takes only root");

    let test_uid = nix::unistd::geteuid().as_raw();
    assert_ne!(test_uid, 0, "the test does not run as root");
    let refused = Fixture::with_uid(test_uid + 1).await;
    let done = cli(refused.root.path(), &["org", "list"]).await;
    assert!(!done.ok && done.out.is_null(), "{}", done.out);
    assert!(done.err.contains("closed"), "{}", done.err);
    let answer = admin::call(refused.root.path(), &AdminOp::OrgList).await;
    assert!(answer.is_err(), "{answer:?}");

    let accepted = Fixture::new().await;
    let answer = admin::call(accepted.root.path(), &AdminOp::OrgList).await.unwrap();
    assert!(answer.ok, "{answer:?}");
}

/// A3 (ruling 5, checklist 38): a purge needs `archived` and `--confirm <slug>`; it writes the `purging` row and calls
/// `on_purge` once. A purged org is not purged again. A router that starts on a store with a `purging` row sets the
/// resume flag of that org (Task 9 does the delete); the twin, an `archived` org, gets no flag.
#[tokio::test]
async fn a3_purge_needs_archived_and_the_confirm() {
    let fixture = Fixture::new().await;
    let root = fixture.root.path().to_path_buf();
    fixture.org("live", OrgStatus::Active).await;
    fixture.org("paused", OrgStatus::Suspended).await;
    fixture.org("gone", OrgStatus::Archived).await;
    fixture.org("kept", OrgStatus::Archived).await;
    let rows = fixture.rows().await;
    for slug in ["live", "paused"] {
        cli_refused(&root, &["org", "purge", slug, "--confirm", slug], "bad_status").await;
    }
    cli_refused(&root, &["org", "purge", "gone", "--confirm", "kept"], "confirm_mismatch").await;
    cli_refused(&root, &["org", "purge", "gone", "--confirm", "GONE"], "confirm_mismatch").await;
    let empty = admin::call(&root, &AdminOp::OrgPurge { slug: "gone".to_owned(), confirm: String::new() }).await.unwrap();
    assert_eq!(empty.error.map(|error| error.code), Some("confirm_mismatch".to_owned()));
    let missing = cli(&root, &["org", "purge", "gone"]).await;
    assert!(!missing.ok, "the CLI needs --confirm");
    assert_eq!(fixture.rows().await, rows, "a refused purge changes nothing");
    assert!(fixture.hooks.calls().is_empty(), "a refused purge calls no hook");

    cli_ok(&root, &["org", "purge", "gone", "--confirm", "gone"]).await;
    assert_eq!(fixture.row("gone").await.status, OrgStatus::Purging);
    assert_eq!(fixture.hooks.calls(), [("on_purge", "gone".to_owned(), OrgStatus::Purging)]);
    fixture.store.set_purged("kept", 1).await.unwrap();
    cli_refused(&root, &["org", "purge", "kept", "--confirm", "kept"], "bad_status").await;
    assert_eq!(fixture.hooks.calls().len(), 1);

    // The next start: the purge that a restart cut goes on.
    let settings = RouterSettings::load(&root).unwrap();
    let again =
        Admin::start(fixture.store.clone(), &settings, Arc::new(Recording::default()), Arc::new(fixture.clock.clone())).await.unwrap();
    assert_eq!(again.resume_purges(), ["gone".to_owned()]);
    fixture.store.set_purged("gone", 1).await.unwrap();
    let after =
        Admin::start(fixture.store.clone(), &settings, Arc::new(Recording::default()), Arc::new(fixture.clock.clone())).await.unwrap();
    assert!(after.resume_purges().is_empty(), "no org is purging");
}

/// A hook of the test whose first `on_purge` fails; each other call records and passes.
#[derive(Default)]
struct PurgeFailsOnce {
    record: Recording,
    failed: std::sync::atomic::AtomicBool,
}

impl AdminHooks for PurgeFailsOnce {
    fn on_suspend<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record.record("on_suspend", org)
    }

    fn on_delete<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record.record("on_delete", org)
    }

    fn on_purge<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        let recorded = self.record.record("on_purge", org);
        if self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return recorded;
        }
        Box::pin(std::future::ready(Err(admin::HookError("a test fault".to_owned()))))
    }

    fn on_plan_now<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record.record("on_plan_now", org)
    }
}

/// A3 (B3): a purge that a failed hook cut stays `purging`, and a second `org purge` runs it again (it is not
/// `bad_status`). The twin: an `active` org is still refused.
#[tokio::test]
async fn a3_a_purge_that_a_failed_hook_cut_runs_again() {
    let fixture = Fixture::new().await;
    fixture.org("gone", OrgStatus::Archived).await;
    fixture.org("live", OrgStatus::Active).await;
    let settings = RouterSettings::load(fixture.root.path()).unwrap();
    let hooks = Arc::new(PurgeFailsOnce::default());
    let admin = Admin::start(fixture.store.clone(), &settings, hooks.clone(), Arc::new(fixture.clock.clone())).await.unwrap();
    let purge = |slug: &str| AdminOp::OrgPurge { slug: slug.to_owned(), confirm: slug.to_owned() };
    let error = admin.run(purge("gone")).await.unwrap_err();
    assert_eq!(error.code, "hook_failed", "{error}");
    assert_eq!(fixture.row("gone").await.status, OrgStatus::Purging);
    let again = admin.run(purge("gone")).await;
    assert!(again.is_ok(), "a second purge runs: {again:?}");
    assert_eq!(fixture.row("gone").await.status, OrgStatus::Purging);
    assert_eq!(
        hooks.record.calls(),
        [("on_purge", "gone".to_owned(), OrgStatus::Purging), ("on_purge", "gone".to_owned(), OrgStatus::Purging)]
    );
    let error = admin.run(purge("live")).await.unwrap_err();
    assert_eq!(error.code, "bad_status", "{error}");
}

/// The text of an HTTP request to the admin socket with the body `body`.
fn request(body: &[u8]) -> Vec<u8> {
    let mut bytes =
        format!("POST /admin HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n", body.len())
            .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// The body `{"op":"org.list"}` with spaces after it, `len` bytes in all.
fn list_body(len: usize) -> Vec<u8> {
    let mut body = br#"{"op":"org.list"}"#.to_vec();
    body.resize(len, b' ');
    body
}

/// Writes `bytes` on a new connection to `socket` (on its own task, so a server that stops the read does not block
/// the test), and gives each byte of the answer up to the close.
async fn exchange(socket: &Path, bytes: Vec<u8>) -> String {
    let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    let (mut reader, mut writer) = stream.into_split();
    let _writer = ferrobase_spawn::spawn(async move {
        // The server can close first: the error of a write is the expected end then.
        let _ = writer.write_all(&bytes).await;
        writer
    });
    let mut answer = Vec::new();
    // A reset after a close with unread bytes ends the read too.
    let _ = tokio::time::timeout(HANG_GUARD, reader.read_to_end(&mut answer)).await.expect("the server ends the answer");
    String::from_utf8_lossy(&answer).into_owned()
}

/// The status line of `answer`.
fn status_of(answer: &str) -> &str {
    answer.lines().next().unwrap_or_default()
}

/// A4 (checklist 32): a body over 64 KiB is refused with 413, with a length in the head and in chunks; the twin, a body
/// of exactly 64 KiB, passes.
#[tokio::test]
async fn a4_the_body_limit() {
    let fixture = Fixture::new().await;
    assert_eq!(MAX_BODY, 64 * 1024);
    let ok = exchange(&fixture.socket(), request(&list_body(MAX_BODY))).await;
    assert_eq!(status_of(&ok), "HTTP/1.1 200 OK", "{ok}");
    assert!(ok.contains(r#""ok":true"#), "{ok}");
    let over = exchange(&fixture.socket(), request(&list_body(MAX_BODY + 1))).await;
    assert_eq!(status_of(&over), "HTTP/1.1 413 Payload Too Large", "{over}");
    assert!(over.contains("too_large"), "{over}");

    // The same with chunks and no length: the limit holds for each byte that comes.
    let chunked = |len: usize| {
        let body = list_body(len);
        let mut bytes = b"POST /admin HTTP/1.1\r\nhost: localhost\r\ntransfer-encoding: chunked\r\n\r\n".to_vec();
        for chunk in body.chunks(4096) {
            bytes.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            bytes.extend_from_slice(chunk);
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(b"0\r\n\r\n");
        bytes
    };
    let ok = exchange(&fixture.socket(), chunked(MAX_BODY)).await;
    assert_eq!(status_of(&ok), "HTTP/1.1 200 OK", "{ok}");
    let over = exchange(&fixture.socket(), chunked(MAX_BODY + 1)).await;
    assert_eq!(status_of(&over), "HTTP/1.1 413 Payload Too Large", "{over}");
}

/// Connects to the admin socket and waits until the connection's limit of [`REQUEST_TIME`] waits on the test clock.
async fn connect_and_wait(fixture: &Fixture) -> tokio::net::UnixStream {
    let stream = tokio::net::UnixStream::connect(fixture.socket()).await.unwrap();
    tokio::time::timeout(HANG_GUARD, fixture.clock.sleeping(1)).await.expect("the request limit waits");
    stream
}

/// A4 (checklist 32): a request that does not come whole in 30 s on the test clock is refused: the router closes the
/// connection with no answer, also when the head came and the body did not. The twin: a request that comes 1 ms before
/// the limit gets its answer.
#[tokio::test]
async fn a4_the_request_time() {
    assert_eq!(REQUEST_TIME, Duration::from_secs(30));
    // Nothing, and a whole head with 26 of the 100 bytes of its body: the router waits for the head before the clock
    // moves, so the limit holds also while the body comes.
    for (sent, heads) in [(Vec::new(), 0), (request(&list_body(100))[..120].to_vec(), 1)] {
        let fixture = Fixture::new().await;
        let mut stream = connect_and_wait(&fixture).await;
        stream.write_all(&sent).await.unwrap();
        tokio::time::timeout(HANG_GUARD, fixture.admin.heads(heads)).await.expect("the router read the head");
        fixture.clock.advance(REQUEST_TIME);
        let mut answer = Vec::new();
        let _ = tokio::time::timeout(HANG_GUARD, stream.read_to_end(&mut answer)).await.expect("the router closes the connection");
        assert!(answer.is_empty(), "no answer: {}", String::from_utf8_lossy(&answer));
    }

    let fixture = Fixture::new().await;
    let mut stream = connect_and_wait(&fixture).await;
    fixture.clock.advance(REQUEST_TIME - Duration::from_millis(1));
    stream.write_all(&request(&list_body(100))).await.unwrap();
    let mut answer = Vec::new();
    tokio::time::timeout(HANG_GUARD, stream.read_to_end(&mut answer)).await.expect("an answer").unwrap();
    let answer = String::from_utf8_lossy(&answer);
    assert_eq!(status_of(&answer), "HTTP/1.1 200 OK", "{answer}");
}

/// The admin socket refuses a body that is not an op, an unknown field, and another path; the answer has a fixed code.
#[tokio::test]
async fn bad_requests_get_a_fixed_code() {
    let fixture = Fixture::new().await;
    for (body, code) in [
        (br#"{"op":"org.drop","slug":"x"}"#.to_vec(), "invalid_request"),
        (br#"{"op":"org.show","slug":"x","force":true}"#.to_vec(), "invalid_request"),
        (b"not json".to_vec(), "invalid_request"),
    ] {
        let answer = exchange(&fixture.socket(), request(&body)).await;
        assert_eq!(status_of(&answer), "HTTP/1.1 400 Bad Request", "{answer}");
        assert!(answer.contains(code), "{answer}");
    }
    let other = exchange(&fixture.socket(), b"GET /other HTTP/1.1\r\nhost: localhost\r\n\r\n".to_vec()).await;
    assert_eq!(status_of(&other), "HTTP/1.1 404 Not Found", "{other}");
}

/// Sets (`true`) or removes a trigger of the store file that makes each insert of an event fail: a failure of the event
/// part of a change, with no seam in the router.
fn fail_events(root: &Root, on: bool) {
    let conn = ferrobase_data::connection::open(root.path().join(STORE_FILE)).unwrap();
    if on {
        conn.execute_batch("CREATE TRIGGER test_fail_events BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'test failure'); END;")
            .unwrap();
    } else {
        conn.execute_batch("DROP TRIGGER test_fail_events").unwrap();
    }
}

/// A5 (fix round 1, Important 1): a change of the status, the flag `hidden` or the plan and its event are one write. When
/// the event part fails, the org is unchanged, no hook runs, and the op can run again; the twin (both parts pass)
/// writes both.
#[tokio::test]
async fn a5_a_change_and_its_event_are_one_write() {
    let fixture = Fixture::new().await;
    fixture.org("acme", OrgStatus::Active).await;
    let ops = [
        AdminOp::OrgSuspend { slug: "acme".to_owned() },
        AdminOp::OrgHide { slug: "acme".to_owned() },
        AdminOp::OrgPlan { slug: "acme".to_owned(), plan: "large".to_owned(), now: false },
    ];
    fail_events(&fixture.root, true);
    let before = fixture.rows().await;
    for op in &ops {
        let failed = fixture.admin.run(op.clone()).await;
        assert!(failed.is_err(), "{op:?}: {failed:?}");
    }
    assert_eq!(fixture.rows().await, before, "a failed event leaves the org unchanged");
    assert!(event_kinds(&fixture, "acme").await.is_empty());
    assert!(fixture.hooks.calls().is_empty(), "no hook after a failed change");

    fail_events(&fixture.root, false);
    for op in &ops {
        fixture.admin.run(op.clone()).await.unwrap();
    }
    let org = fixture.row("acme").await;
    assert_eq!((org.status, org.hidden, org.plan.as_str()), (OrgStatus::Suspended, true, "large"));
    assert_eq!(event_kinds(&fixture, "acme").await, ["suspended", "hidden", "plan"]);
    assert_eq!(fixture.hooks.calls(), [("on_suspend", "acme".to_owned(), OrgStatus::Suspended)]);
}

/// A hook of the test whose `on_plan_now` waits for a gate; each other hook records its call.
struct Gated {
    record: Recording,
    entered: tokio::sync::Notify,
    gate: tokio::sync::Semaphore,
}

impl Default for Gated {
    fn default() -> Gated {
        Gated { record: Recording::default(), entered: tokio::sync::Notify::new(), gate: tokio::sync::Semaphore::new(0) }
    }
}

impl AdminHooks for Gated {
    fn on_suspend<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record.record("on_suspend", org)
    }

    fn on_delete<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record.record("on_delete", org)
    }

    fn on_purge<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record.record("on_purge", org)
    }

    fn on_retry_restore<'a>(&'a self, org: &'a OrgRow, _operation: &'a OperationRow) -> HookFuture<'a> {
        self.record.record("on_retry_restore", org)
    }

    fn on_plan_now<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        let recorded = self.record.record("on_plan_now", org);
        Box::pin(async move {
            self.entered.notify_one();
            let _pass = self.gate.acquire().await;
            recorded.await
        })
    }
}

/// A6 (fix round 1, Important 2): a hook runs under the lock of its slug. While `on_plan_now` of `acme` waits at the
/// gate, `org delete acme` waits for the lock and does not move the status; the twin, an op on another slug, ends at
/// once. When the gate opens, the delete runs after the plan op.
#[tokio::test]
async fn a6_a_hook_runs_under_the_lock_of_its_slug() {
    let fixture = Fixture::new().await;
    fixture.org("acme", OrgStatus::Active).await;
    fixture.org("beta", OrgStatus::Active).await;
    let settings = RouterSettings::load(fixture.root.path()).unwrap();
    let hooks = Arc::new(Gated::default());
    let admin = Arc::new(Admin::start(fixture.store.clone(), &settings, hooks.clone(), Arc::new(fixture.clock.clone())).await.unwrap());

    let plan = ferrobase_spawn::spawn({
        let admin = Arc::clone(&admin);
        async move { admin.run(AdminOp::OrgPlan { slug: "acme".to_owned(), plan: "large".to_owned(), now: true }).await }
    });
    tokio::time::timeout(HANG_GUARD, hooks.entered.notified()).await.expect("on_plan_now runs");
    assert!(admin.slug_locked("acme"), "the hook runs under the lock of its slug");
    let delete = ferrobase_spawn::spawn({
        let admin = Arc::clone(&admin);
        async move { admin.run(AdminOp::OrgDelete { slug: "acme".to_owned() }).await }
    });
    tokio::time::timeout(HANG_GUARD, admin.lock_waits(2)).await.expect("the delete waits for the lock");
    tokio::time::timeout(HANG_GUARD, admin.run(AdminOp::OrgSuspend { slug: "beta".to_owned() }))
        .await
        .expect("an op on another slug does not wait")
        .unwrap();
    assert_eq!(fixture.row("beta").await.status, OrgStatus::Suspended);
    assert_eq!(fixture.row("acme").await.status, OrgStatus::Active, "the delete waits for the hook");
    assert!(!delete.is_finished());

    hooks.gate.add_permits(1);
    tokio::time::timeout(HANG_GUARD, plan).await.expect("the plan op ends").unwrap().unwrap();
    tokio::time::timeout(HANG_GUARD, delete).await.expect("the delete ends").unwrap().unwrap();
    assert_eq!(fixture.row("acme").await.status, OrgStatus::Archived);
    assert_eq!(
        hooks.record.calls(),
        [
            ("on_plan_now", "acme".to_owned(), OrgStatus::Active),
            ("on_suspend", "beta".to_owned(), OrgStatus::Suspended),
            ("on_delete", "acme".to_owned(), OrgStatus::Archived),
        ]
    );
    assert!(!admin.slug_locked("acme") && !admin.slug_locked("beta"), "each lock is free at the end");
}

/// A hook of the test whose `on_purge` waits for a gate and counts its calls; each other hook records its call.
struct PurgeGated {
    record: Recording,
    entered: tokio::sync::Notify,
    gate: tokio::sync::Semaphore,
    purges: std::sync::atomic::AtomicUsize,
}

impl Default for PurgeGated {
    fn default() -> PurgeGated {
        PurgeGated {
            record: Recording::default(),
            entered: tokio::sync::Notify::new(),
            gate: tokio::sync::Semaphore::new(0),
            purges: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl AdminHooks for PurgeGated {
    fn on_suspend<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record.record("on_suspend", org)
    }

    fn on_delete<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record.record("on_delete", org)
    }

    fn on_purge<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(async move {
            self.entered.notify_one();
            let _pass = self.gate.acquire().await;
            self.purges.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
    }

    fn on_plan_now<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.record.record("on_plan_now", org)
    }
}

/// Re-review M1 (as M6): the lock of the slug goes with the task of a purge. A client that goes away while `on_purge`
/// runs does not free the slug: a second `org purge` waits for the lock, and runs after the first purge ended.
#[tokio::test]
async fn a6_a_purge_keeps_its_slug_locked_after_its_client_goes_away() {
    let fixture = Fixture::new().await;
    fixture.org("acme", OrgStatus::Archived).await;
    let settings = RouterSettings::load(fixture.root.path()).unwrap();
    let hooks = Arc::new(PurgeGated::default());
    let admin = Arc::new(Admin::start(fixture.store.clone(), &settings, hooks.clone(), Arc::new(fixture.clock.clone())).await.unwrap());
    let purge = || AdminOp::OrgPurge { slug: "acme".to_owned(), confirm: "acme".to_owned() };
    let first = ferrobase_spawn::spawn({
        let (admin, op) = (Arc::clone(&admin), purge());
        async move { admin.run(op).await }
    });
    tokio::time::timeout(HANG_GUARD, hooks.entered.notified()).await.expect("on_purge runs");
    first.abort();
    let _ = first.await;
    assert!(admin.slug_locked("acme"), "the purge task keeps the lock after its client went away");
    let second = ferrobase_spawn::spawn({
        let (admin, op) = (Arc::clone(&admin), purge());
        async move { admin.run(op).await }
    });
    tokio::time::timeout(HANG_GUARD, admin.lock_waits(2)).await.expect("the second purge waits for the lock");
    assert_eq!(hooks.purges.load(std::sync::atomic::Ordering::SeqCst), 0);
    hooks.gate.add_permits(2);
    tokio::time::timeout(HANG_GUARD, second).await.expect("the second purge ends").unwrap().unwrap();
    assert_eq!(hooks.purges.load(std::sync::atomic::Ordering::SeqCst), 2, "the purges ran one after the other");
    assert!(!admin.slug_locked("acme"));
}

/// B2: the retry of the failed restores calls `on_retry_restore` for each `restoring` operation whose slug no op
/// holds. While an op holds the slug (the gate of `on_plan_now`), the retry does not touch it; an operation in another
/// state is not tried. After the op ends, the retry tries it.
#[tokio::test]
async fn a6_the_retry_of_a_failed_restore_waits_for_the_op_on_its_slug() {
    let fixture = Fixture::new().await;
    let acme = fixture.org("acme", OrgStatus::Active).await;
    let beta = fixture.org("beta", OrgStatus::Active).await;
    let restoring = fixture.store.start_operation(&acme.id, "upgrade", 10).await.unwrap();
    fixture.store.set_operation_state(restoring, "restoring").await.unwrap();
    fixture.store.start_operation(&beta.id, "install", 10).await.unwrap();
    let settings = RouterSettings::load(fixture.root.path()).unwrap();
    let hooks = Arc::new(Gated::default());
    let admin = Arc::new(Admin::start(fixture.store.clone(), &settings, hooks.clone(), Arc::new(fixture.clock.clone())).await.unwrap());
    let plan = ferrobase_spawn::spawn({
        let admin = Arc::clone(&admin);
        async move { admin.run(AdminOp::OrgPlan { slug: "acme".to_owned(), plan: "large".to_owned(), now: true }).await }
    });
    tokio::time::timeout(HANG_GUARD, hooks.entered.notified()).await.expect("on_plan_now runs");
    assert!(tokio::time::timeout(HANG_GUARD, admin.retry_restores()).await.expect("the retry ends").is_empty());
    assert!(!hooks.record.calls().iter().any(|(hook, ..)| *hook == "on_retry_restore"), "a held slug is not touched");
    hooks.gate.add_permits(1);
    tokio::time::timeout(HANG_GUARD, plan).await.expect("the plan op ends").unwrap().unwrap();
    let tried = tokio::time::timeout(HANG_GUARD, admin.retry_restores()).await.expect("the retry ends");
    assert_eq!(tried, ["acme".to_owned()]);
    let retries: Vec<_> = hooks.record.calls().into_iter().filter(|(hook, ..)| *hook == "on_retry_restore").collect();
    assert_eq!(retries, [("on_retry_restore", "acme".to_owned(), OrgStatus::Active)]);
    assert!(!admin.slug_locked("acme"), "the lock is free at the end");
}
