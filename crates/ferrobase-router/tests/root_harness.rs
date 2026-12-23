//! The harness of the root tests of `tests/root_uid.rs`: a child that a root test starts with `Command::uid`, so that a
//! client has another uid than the test. Each child is not a test: it is `#[ignore]` and outside the filter
//! `root_uid::` of the owner's command, and it fails when it is started without its env variable. Two tests at the end
//! run real children with the test's own uid (the twins of the harness).
//!
//! A child writes each line for its parent with [`harness_line`], and the parent reads them with
//! [`HarnessChild::line`]. With `--test-threads 1` the test harness of the child writes `test <name> ... ` with no end
//! of line before the test runs, so the first line of the child starts with that text: the tag finds the line in it.
use std::{
    fmt::Display,
    sync::{Arc, Mutex, PoisonError},
};

use ferrobase_sync::test_support::HANG_GUARD;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader, Lines},
    net::UnixStream,
    process::ChildStdout,
};

/// The tag before each line that a child writes for its parent.
pub const LINE_TAG: &str = "root-harness-line: ";

/// Writes `line` for the parent, after [`LINE_TAG`].
pub fn harness_line(line: impl Display) {
    println!("{LINE_TAG}{line}");
}

/// A child of a root test (or of its twin): its process, its tagged lines and its stderr. A failure names the child's
/// exit and its stderr, so that a root run that fails explains itself.
pub struct HarnessChild {
    /// The process.
    pub child: tokio::process::Child,
    lines: Lines<BufReader<ChildStdout>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_task: tokio::task::JoinHandle<()>,
}

impl HarnessChild {
    /// Starts `command` with a pipe for its stdout and its stderr (a task keeps the stderr). The stdin is as the caller
    /// set it.
    ///
    /// # Panics
    ///
    /// When the child cannot start.
    pub fn spawn(mut command: std::process::Command) -> HarnessChild {
        // The cwd of the test (a checkout of another user, or `/root`) is not one that the uid of the child may
        // reach; the children need none.
        command.current_dir("/").stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let mut child = tokio::process::Command::from(command).kill_on_drop(true).spawn().expect("the harness child starts");
        let lines = BufReader::new(child.stdout.take().expect("a stdout pipe")).lines();
        let mut pipe = child.stderr.take().expect("a stderr pipe");
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&stderr);
        let stderr_task = ferrobase_spawn::spawn(async move {
            let mut chunk = [0u8; 4096];
            while let Ok(count @ 1..) = pipe.read(&mut chunk).await {
                kept.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(&chunk[..count]);
            }
        });
        HarnessChild { child, lines, stderr, stderr_task }
    }

    /// The stderr of the child until now.
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }

    /// The next line of the child that has [`LINE_TAG`] (the text after the tag). When the stdout of the child ends
    /// first: an error with the exit of the child and its stderr.
    ///
    /// # Errors
    ///
    /// The text of the failure.
    pub async fn try_line(&mut self) -> Result<String, String> {
        loop {
            match self.lines.next_line().await {
                Ok(Some(line)) => {
                    if let Some((_, text)) = line.split_once(LINE_TAG) {
                        return Ok(text.to_string());
                    }
                }
                Ok(None) => break,
                Err(error) => return Err(format!("the stdout of the child: {error}; its stderr:\n{}", self.stderr_text())),
            }
        }
        // The stdout ended: the child ended, or closed it. Its stderr ends with it.
        let _ = tokio::time::timeout(HANG_GUARD, &mut self.stderr_task).await;
        let status = tokio::time::timeout(HANG_GUARD, self.child.wait()).await;
        Err(format!("the child ended with no line ({status:?}); its stderr:\n{}", self.stderr_text()))
    }

    /// The next tagged line of the child, within [`HANG_GUARD`].
    ///
    /// # Panics
    ///
    /// With `what`, and the stderr of the child, when no line comes.
    pub async fn line(&mut self, what: &str) -> String {
        match tokio::time::timeout(HANG_GUARD, self.try_line()).await {
            Ok(Ok(line)) => line,
            Ok(Err(failure)) => panic!("{what}: {failure}"),
            Err(_) => panic!("{what}: no line in {HANG_GUARD:?}; the stderr of the child until now:\n{}", self.stderr_text()),
        }
    }
}

/// The env variable of the proxy: `<listen path>\n<target path>`. The root tests set it on the `Command` of the child,
/// never on their own process.
pub const PROXY_ENV: &str = "FERROBASE_ROUTER_ROOT_TEST_PROXY";

/// The line that the proxy writes when it listens.
pub const PROXY_READY: &str = "proxy-ready";

/// The name of [`proxy_child`] for `--exact`.
pub const PROXY_TEST: &str = "root_harness::proxy_child";

/// The env variable of the shards child: `<root>\n<the text of router.toml>`. RU1 sets it on the `Command` of the
/// child, never on its own process.
pub const SHARDS_ENV: &str = "FERROBASE_ROUTER_ROOT_TEST_SHARDS";

/// The name of [`shards_child`] for `--exact`.
pub const SHARDS_TEST: &str = "root_harness::shards_child";

/// The shards child of RU1: with the router's uid, it connects to the real helper of the root as the router does
/// (`Privileged::start` in `Helper` mode), starts one shard with `Shards`, writes one line
/// `{"pid":…,"name":…,"generation":…,"slot":…}`, and waits until the test kills it. Its end closes the connection to the
/// helper, which stops the shard.
#[tokio::test]
#[ignore = "a harness of tests/root_uid.rs: only the root tests start it, as a child"]
async fn shards_child() {
    use std::sync::Arc;

    use ferrobase_router::{
        privileged::Privileged,
        settings::{PrivMode, RouterSettings},
        supervise::{ShardKey, Shards},
    };
    use ferrobase_sync::time::{SystemTimer, Timer};

    let spec = std::env::var(SHARDS_ENV).expect("the shards child runs only as a child of a root test of tests/root_uid.rs");
    let (root, text) = spec.split_once('\n').unwrap();
    let settings = RouterSettings::parse(root.into(), text).unwrap();
    let timer: Arc<dyn Timer> = Arc::new(SystemTimer);
    let privileged = Arc::new(Privileged::start(PrivMode::Helper, &settings, Arc::clone(&timer)).await.unwrap());
    let shards = Shards::new(&settings, privileged, timer).unwrap();
    let key = ShardKey { app: "/srv/apps/one".into(), binary: [1; 32] };
    let handle = shards.start(&key, 1).await.unwrap();
    let line = serde_json::json!({
        "pid": handle.pid,
        "name": handle.name,
        "generation": handle.generation,
        "slot": handle.slot.map(|slot| slot.0),
    });
    harness_line(line);
    std::future::pending::<()>().await;
}

/// The env variable of the fake shard child: `<config socket>\n<http socket>\n<listen socket>\n<FIFO>`. The fake
/// `ferrobase` of RU2 and RU3 sets it on the command of the child.
pub const FAKE_SHARD_ENV: &str = "FERROBASE_ROUTER_ROOT_TEST_FAKE_SHARD";

/// The name of [`fake_shard_child`] for `--exact`.
pub const FAKE_SHARD_TEST: &str = "root_harness::fake_shard_child";

/// The fake shard child of RU2 and RU3: with the uid of its slot (the helper starts the fake `ferrobase`, which starts
/// this child), it binds a `FakeShard` on the three socket paths, gives them the mode 0660 (the router reaches them
/// through their group, ruling 42), writes one line into the FIFO, and lives until the helper stops the shard.
#[tokio::test]
#[ignore = "a harness of tests/root_uid.rs: only the root tests start it, as a child"]
async fn fake_shard_child() {
    use std::{os::unix::fs::PermissionsExt as _, path::Path, sync::Arc};

    use ferrobase_router::test_support::FakeShard;
    use ferrobase_sync::time::{SystemTimer, Timer};

    let spec = std::env::var(FAKE_SHARD_ENV).expect("the fake shard runs only as a child of a root test of tests/root_uid.rs");
    let paths: Vec<&str> = spec.lines().collect();
    let &[config, http, listen, bound] = paths.as_slice() else { panic!("four paths: {spec}") };
    let timer: Arc<dyn Timer> = Arc::new(SystemTimer);
    let _fake = FakeShard::bind(Path::new(config), Path::new(http), Path::new(listen), timer).unwrap();
    for socket in [config, http, listen] {
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o660)).unwrap();
    }
    std::fs::write(bound, "bound\n").unwrap();
    std::future::pending::<()>().await;
}

/// The env variable of the lifecycle child: `<root>\n<the text of router.toml>`. RU2 and RU3 set it on the `Command`
/// of the child, never on their own process.
pub const LIFECYCLE_ENV: &str = "FERROBASE_ROUTER_ROOT_TEST_LIFECYCLE";

/// The name of [`lifecycle_child`] for `--exact`.
pub const LIFECYCLE_TEST: &str = "root_harness::lifecycle_child";

/// The lifecycle child of RU2 and RU3: with the router's uid, it checks the root, connects to the real helper of the
/// root as the router does, and runs `Lifecycle`. It reads one command a line from stdin and writes one JSON line for
/// each: `make <slug> <plan> <n>` makes an `active` org with the build key of `n` and the hash of its org files;
/// `get <slug>` opens the org (`{"slot":…,"pid":…}`); `close <slug>` closes it (`{"closed":…}`).
#[tokio::test]
#[ignore = "a harness of tests/root_uid.rs: only the root tests start it, as a child"]
async fn lifecycle_child() {
    use std::sync::Arc;

    use ferrobase_router::{
        builds::Builds,
        lifecycle::Lifecycle,
        org_files::OrgFiles,
        place::Placement,
        privileged::Privileged,
        root::Root,
        settings::{PrivMode, RouterSettings},
        store::{NewOrg, OrgStatus, Store},
        supervise::Shards,
    };
    use ferrobase_sync::time::{SystemTimer, Timer};
    use tokio::io::AsyncBufReadExt as _;

    let spec = std::env::var(LIFECYCLE_ENV).expect("the lifecycle child runs only as a child of a root test of tests/root_uid.rs");
    let (root, text) = spec.split_once('\n').unwrap();
    let settings = Arc::new(RouterSettings::parse(root.into(), text).unwrap());
    let checked = Root::check(&settings.root, PrivMode::Helper).unwrap();
    let store = Store::open(&checked).unwrap();
    let timer: Arc<dyn Timer> = Arc::new(SystemTimer);
    let privileged = Arc::new(Privileged::start(PrivMode::Helper, &settings, Arc::clone(&timer)).await.unwrap());
    let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer)).unwrap();
    let builds =
        Builds::start(Arc::clone(&settings), Arc::clone(&privileged), shards.clone(), store.clone(), Arc::clone(&timer)).await.unwrap();
    let placement = Placement::new(&settings, shards.clone(), [1; 32], Arc::clone(&timer));
    let stamps = builds.clone();
    let lifecycle = Lifecycle::new(Arc::clone(&settings), store.clone(), placement, builds, privileged, shards, timer);
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await.unwrap() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let answer = match words.as_slice() {
            &["make", slug, plan, n] => {
                let n: u8 = n.parse().unwrap();
                let new = NewOrg { slug: slug.into(), plan: plan.into(), app: "one".into(), hidden: false };
                store.create_org(new, 1_000_000).await.unwrap();
                store.set_status(slug, OrgStatus::Active).await.unwrap();
                let row = store.org_by_slug(slug).await.unwrap().unwrap();
                let hash = OrgFiles::hash(&row, &settings.plans[plan], &settings).unwrap();
                store.set_build(slug, &format!("{n:064x}-{n:016x}"), &stamps.stamp(&hash)).await.unwrap();
                serde_json::json!({ "made": slug })
            }
            &["get", slug] => {
                let request = lifecycle.get(slug).await.unwrap();
                serde_json::json!({ "slot": request.shard().slot.map(|slot| slot.0), "pid": request.shard().pid })
            }
            &["close", slug] => serde_json::json!({ "closed": lifecycle.close(slug).await.unwrap() }),
            other => panic!("an unknown command: {other:?}"),
        };
        harness_line(answer);
    }
}

/// The proxy: it listens on the listen path, writes [`PROXY_READY`], takes one connection, connects to the target path
/// with its own uid and gid, and copies the bytes both ways until one side ends. A failed connect closes the taken
/// connection with no byte.
#[tokio::test]
#[ignore = "a harness of tests/root_uid.rs: only the root tests start it, as a child"]
async fn proxy_child() {
    let spec = std::env::var(PROXY_ENV).expect("the proxy runs only as a child of a root test of tests/root_uid.rs");
    let (listen, target) = spec.split_once('\n').unwrap();
    let listener = tokio::net::UnixListener::bind(listen).unwrap();
    harness_line(PROXY_READY);
    let (mut taken, _) = listener.accept().await.unwrap();
    let Ok(mut out) = UnixStream::connect(target).await else { return };
    let _ = tokio::io::copy_bidirectional(&mut taken, &mut out).await;
}

/// The twin of the proxy of the root tests, with the test's own uid (root-run fix): the parent reads the ready line of
/// the real proxy child (whose first line starts with the text of its test harness) and its bytes reach the target and
/// come back.
#[tokio::test]
async fn the_proxy_child_writes_its_ready_line_and_relays() {
    let parent = crate::common::private_dir();
    let listen = parent.path().join("proxy.sock");
    let target = parent.path().join("target.sock");
    let listener = tokio::net::UnixListener::bind(&target).unwrap();
    let echo = ferrobase_spawn::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut asked = [0u8; 4];
        stream.read_exact(&mut asked).await.unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut stream, b"pong").await.unwrap();
        asked
    });
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", PROXY_TEST, "--ignored", "--nocapture", "--test-threads", "1"])
        .env(PROXY_ENV, format!("{}\n{}", listen.display(), target.display()))
        .stdin(std::process::Stdio::null());
    let mut child = HarnessChild::spawn(command);
    assert_eq!(child.line("the proxy listens").await, PROXY_READY);
    let mut conn = UnixStream::connect(&listen).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut conn, b"ping").await.unwrap();
    let mut answer = [0u8; 4];
    tokio::time::timeout(HANG_GUARD, conn.read_exact(&mut answer)).await.expect("the answer came").unwrap();
    assert_eq!(&answer, b"pong");
    assert_eq!(&tokio::time::timeout(HANG_GUARD, echo).await.expect("the target read").unwrap(), b"ping");
}

/// The twin of a failed child of the root tests (root-run fix): a child that ends with no line gives an error with its
/// stderr, so a root run that fails shows why. The shards child with a `router.toml` that does not parse panics.
#[tokio::test]
async fn a_child_that_ends_with_no_line_shows_its_stderr() {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", SHARDS_TEST, "--ignored", "--nocapture", "--test-threads", "1"])
        .env(SHARDS_ENV, "/nonexistent\nthis is not toml")
        .stdin(std::process::Stdio::null());
    let mut child = HarnessChild::spawn(command);
    let failure = tokio::time::timeout(HANG_GUARD, child.try_line()).await.expect("the child ended").expect_err("no line");
    assert!(failure.contains("the child ended with no line"), "{failure}");
    assert!(failure.contains("panicked at") && failure.contains("root_harness.rs"), "the stderr of the child: {failure}");
}
