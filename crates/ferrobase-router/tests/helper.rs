//! The root helper and the one interface of the privileged steps (plan 9-2, Task 3b: H1-H17).
//!
//! The pure checks are called with no socket. The other tests run the helper of `HelperConfig::for_test` in the test's
//! process (ruling 41) over a real Unix socket in a 0700 temporary directory, on a `TestClock`; a child is a fake
//! `ferrobase` (a shell script) where the test needs one that ignores SIGTERM or prints given lines, else the real
//! `ferrobase`. The steps that need root are in `tests/root_uid.rs` (RH1-RH4, RU6).
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes.
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ferrobase_router::{
    admin::PackageCommand,
    build_key::{BUILD_OUT, BuildKey, BuildName, canonical_json, is_build_id},
    cgroup::Limits,
    child::{ChildExit, GroupState, GroupWatch, RunEvent, Sig, StartFault},
    forms::{ChildSpec, Hidden, Layout, SpawnForm, child_spec},
    fsat::{Batches, LIST_BATCH, ReadStats},
    helper::{
        self, HelperArgs, HelperConfig,
        checks::{
            FileFacts, FileKind, HelloFields, HelperFlags, HelperSystem, TopDir, env_name_ok, grant_ok, hello_mismatch, helper_peer_ok,
            is_shard_name, is_slug, parse_generation, parse_number, router_peer_ok, set_key_ok, spec_ok, start_checks, top_dir_ok,
        },
        wire::{MAX_HELPER_FRAME, MAX_ROUTER_FRAME, ReadError, read_frame},
    },
    lines::{ChildLine, MAX_LINE, Stream},
    privileged::{ChildHandle, Code, Direct, Expect, HelperClient, PrivError, Privileged, sha256_file},
    settings::BuildsSettings,
    uids::{self, EntryKind, GiveTarget, Owner, RUN_DIR_SLOT_MODE, UidMap, UidRange},
};
use ferrobase_sync::{test_support::HANG_GUARD, test_support::TestClock, time::Timer};
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt as _, net::UnixStream, sync::broadcast};

use crate::common::{fake_bin, ferrobase_bin, mode_of, private_dir, private_dir_in, real_shard, unlock_tree};

// ---------------------------------------------------------------------------------------------------------------------
// The harness.

/// A shard name of the tests.
pub(crate) const SHARD: &str = "shard-0123456789ab-1";

/// A build id of the tests.
const BUILD_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The test's own uid and gid.
fn own_ids() -> (u32, u32) {
    (nix::unistd::geteuid().as_raw(), nix::unistd::getegid().as_raw())
}

/// A helper of a test in this process.
pub(crate) struct Running {
    _parent: tempfile::TempDir,
    pub(crate) root: PathBuf,
    bin: PathBuf,
    clock: TestClock,
    events: broadcast::Receiver<RunEvent>,
    task: tokio::task::JoinHandle<Result<(), helper::HelperError>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
        unlock_tree(&self.root.join("builds"));
    }
}

impl Running {
    /// Starts a helper whose `ferrobase` is the script `body` (or the real binary for `None`), with the changes `with`
    /// to its config, and waits until it serves.
    pub(crate) async fn start(body: Option<&str>, with: impl FnOnce(HelperConfig, &Path) -> HelperConfig) -> Running {
        let parent = private_dir();
        Running::start_in(parent, body, with).await
    }

    /// [`Running::start`] in the directory `parent`, whose `root/` may hold entries already.
    async fn start_in(parent: tempfile::TempDir, body: Option<&str>, with: impl FnOnce(HelperConfig, &Path) -> HelperConfig) -> Running {
        let root = parent.path().join("root");
        let bin = match body {
            Some(body) => fake_bin(parent.path(), "ferrobase", body),
            None => ferrobase_bin(),
        };
        let config = with(HelperConfig::for_test(&root, &bin), parent.path());
        let mut events = config.events();
        let clock = TestClock::at(1_000_000);
        let timer: Arc<dyn Timer> = Arc::new(clock.clone());
        let task = ferrobase_spawn::spawn(helper::serve(config, timer));
        let mut running = Running { _parent: parent, root, bin, clock, events: events.resubscribe(), task };
        tokio::time::timeout(HANG_GUARD, async {
            loop {
                if events.recv().await.unwrap() == RunEvent::Serving {
                    return;
                }
            }
        })
        .await
        .expect("the helper serves");
        running.events = events;
        running
    }

    /// A new connection to the helper.
    pub(crate) async fn connect(&self) -> Conn {
        Conn(UnixStream::connect(self.root.join("helper/helper.sock")).await.unwrap())
    }

    /// A control connection with a live session, and the session id.
    pub(crate) async fn session(&self) -> (Conn, u64) {
        let mut conn = self.connect().await;
        let answer = conn.ask(json!({"op": "hello"})).await;
        assert_eq!(answer["answer"], "hello", "{answer}");
        (conn, answer["session"].as_u64().unwrap())
    }

    /// Waits for the first event that `pick` takes.
    pub(crate) async fn event(&mut self, pick: impl Fn(&RunEvent) -> bool) -> RunEvent {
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

    /// Waits for the exit of the child `pid`.
    async fn exited(&mut self, pid: u32) {
        self.event(|event| *event == RunEvent::Exited { pid }).await;
    }

    /// Waits for the end of the session `session`.
    pub(crate) async fn session_ended(&mut self, session: u64) {
        self.event(|event| *event == RunEvent::SessionEnded { session }).await;
    }

    /// Makes `orgs/<slug>/{data,runtime,tmp}` of the test.
    fn org_dirs(&self, slug: &str) {
        for dir in ["data", "runtime", "tmp"] {
            std::fs::create_dir_all(self.root.join("orgs").join(slug).join(dir)).unwrap();
        }
    }

    /// Makes `shards/<name>/{home,tmp}` of the test.
    pub(crate) fn shard_dirs(&self, name: &str) {
        for dir in ["home", "tmp"] {
            std::fs::create_dir_all(self.root.join("shards").join(name).join(dir)).unwrap();
        }
    }

    /// Spawns `form` on a new connection: the connection and the answer.
    pub(crate) async fn spawn(&self, session: u64, form: &SpawnForm) -> (Conn, Value) {
        let mut conn = self.connect().await;
        let answer = conn.ask(json!({"op": "spawn", "session": session, "form": form})).await;
        (conn, answer)
    }
}

/// A connection of a test to the helper (also of the root tests of `tests/root_uid.rs`).
pub(crate) struct Conn(pub(crate) UnixStream);

impl Conn {
    /// Sends `value` as one frame.
    pub(crate) async fn send(&mut self, value: &Value) {
        let body = serde_json::to_vec(value).unwrap();
        self.send_raw(&body).await;
    }

    /// Sends `body` as one frame, with no check of its size.
    pub(crate) async fn send_raw(&mut self, body: &[u8]) {
        let mut frame = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
        frame.extend_from_slice(body);
        self.0.write_all(&frame).await.unwrap();
    }

    /// Sends `value` on a connection that the helper may have closed already (a close at accept): true when the frame
    /// went out, false when the write met that close (`BrokenPipe` or `ConnectionReset`). The caller then checks the
    /// close with [`Conn::closed`].
    ///
    /// # Panics
    ///
    /// On any other error of the write.
    pub(crate) async fn send_or_closed(&mut self, value: &Value) -> bool {
        let body = serde_json::to_vec(value).unwrap();
        let mut frame = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
        frame.extend_from_slice(&body);
        match self.0.write_all(&frame).await {
            Ok(()) => true,
            Err(error) if matches!(error.kind(), std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset) => false,
            Err(error) => panic!("the write of {value}: {error}"),
        }
    }

    /// The next frame of the helper, or the error of its read.
    pub(crate) async fn try_recv(&mut self) -> Result<Value, ReadError> {
        let frame = tokio::time::timeout(HANG_GUARD, read_frame(&mut self.0, MAX_HELPER_FRAME, None)).await.expect("a frame or an end");
        frame.map(|body| serde_json::from_slice(&body).unwrap())
    }

    /// The next frame of the helper.
    pub(crate) async fn recv(&mut self) -> Value {
        self.try_recv().await.unwrap_or_else(|error| panic!("no frame: {error}"))
    }

    /// Sends `value` and gives the next frame.
    pub(crate) async fn ask(&mut self, value: Value) -> Value {
        self.send(&value).await;
        self.recv().await
    }

    /// True when the helper closed the connection with no other frame.
    pub(crate) async fn closed(&mut self) -> bool {
        matches!(self.try_recv().await, Err(ReadError::Closed | ReadError::Io(_)))
    }

    /// The frames until `Exited`, and the `Exited` frame.
    pub(crate) async fn until_exit(&mut self) -> (Vec<Value>, Value) {
        let mut frames = Vec::new();
        loop {
            let frame = self.recv().await;
            if frame["answer"] == "exited" {
                return (frames, frame);
            }
            frames.push(frame);
        }
    }
}

/// The code of an `Error` answer.
pub(crate) fn code(answer: &Value) -> &str {
    assert_eq!(answer["answer"], "error", "{answer}");
    answer["code"].as_str().unwrap()
}

/// A build form of the org `slug` for the slot `slot`.
fn build_form(slug: &str, slot: Option<u32>) -> SpawnForm {
    SpawnForm::Build {
        slug: slug.into(),
        n: 1,
        slot,
        app: PathBuf::from("/srv/apps/one"),
        set: BTreeMap::new(),
        memory_mb: 512,
        seconds: 60,
        limits: None,
        binary: None,
    }
}

/// A package form of the org `slug`.
fn package_form(slug: &str, slot: Option<u32>) -> SpawnForm {
    SpawnForm::Package {
        slug: slug.into(),
        slot,
        app: PathBuf::from("/srv/apps/one"),
        command: PackageCommand::Install,
        specs: vec!["/srv/packages/crm".into()],
        grants: vec![],
        grant_all: false,
        dry_run: false,
        allow_data_loss: false,
        files_gone: false,
        env: BTreeMap::new(),
        limits: None,
        binary: None,
    }
}

/// A shard form of `name` for the slot `slot`.
pub(crate) fn shard_form(name: &str, slot: Option<u32>) -> SpawnForm {
    SpawnForm::Shard { name: name.into(), generation: 7, slot, set: BTreeMap::new(), sentry_dsn: None, limits: None, binary: None }
}

// ---------------------------------------------------------------------------------------------------------------------
// H1 names, H2 uids, H4 peers (pure).

#[test]
fn h1_names() {
    for good in ["a", "acme", "a-1", &"a".repeat(63)] {
        assert!(is_slug(good), "{good}");
    }
    for bad in ["", "..", "a/b", "Acme", "-a", &"a".repeat(64), "a.b"] {
        assert!(!is_slug(bad), "{bad}");
    }
    for good in [SHARD, "shard-abcdefabcdef-123456"] {
        assert!(is_shard_name(good), "{good}");
    }
    let long_hex = format!("shard-{}-1", "a".repeat(13));
    for bad in
        ["", "shard-0123456789ab-", "shard-0123456789AB-1", "shard-0123456789ab-1234567", "shard-../x-1", &long_hex, "shard-0123456789ab/1"]
    {
        assert!(!is_shard_name(bad), "{bad}");
    }
    assert_eq!(parse_generation("0"), Some(0));
    assert_eq!(parse_generation("18446744073709551615"), Some(u64::MAX));
    for bad in ["", "01", "+1", "-1", "1.5", "18446744073709551616", "../1", "1/"] {
        assert_eq!(parse_generation(bad), None, "{bad}");
    }
    assert_eq!(parse_number("42"), Some(42));
    for bad in ["", "042", "4294967296", "x", "4 2"] {
        assert_eq!(parse_number(bad), None, "{bad}");
    }
    let key = format!("{BUILD_ID}-0123456789abcdef");
    assert!(is_build_id(BUILD_ID));
    assert_eq!(BuildKey::parse(&key).map(|key| key.as_str().to_string()), Some(key.clone()));
    let upper = key.to_uppercase();
    let short = format!("{BUILD_ID}-0123");
    let long = format!("{key}0");
    let dotted = format!("../{key}");
    for bad in ["", "..", &upper, &short, &long, &dotted, "tmp-1"] {
        assert!(BuildKey::parse(bad).is_none(), "{bad}");
    }
    assert_eq!(BuildName::parse("tmp-3"), Some(BuildName::Tmp(3)));
    assert_eq!(BuildName::parse(&key).map(|name| name.dir_name()), Some(key));
    for bad in ["tmp-", "tmp-03", "tmp-x", "x", "tmp-1/.."] {
        assert_eq!(BuildName::parse(bad), None, "{bad}");
    }
}

/// A map of the helper mode with the range `base`, `count` (no own ids: the real uids).
fn helper_ids(base: u32, count: u32) -> UidMap {
    UidMap { root_uid: 0, router_uid: 5000, router_gid: 5001, range: Some(UidRange { base, count }), own: None }
}

#[test]
fn h2_uids() {
    let ids = helper_ids(100_000, 10);
    assert_eq!(ids.ids_of(Owner::Router), Ok((5000, 5001)));
    assert_eq!(ids.ids_of(Owner::Slot(0)), Ok((100_000, 100_000)));
    assert_eq!(ids.ids_of(Owner::Slot(9)), Ok((100_009, 100_009)), "uidRange - 1 passes");
    assert_eq!(ids.ids_of(Owner::Slot(10)), Err(PrivError::Code(Code::BadUid)), "uidRange is out");
    let near_top = helper_ids(u32::MAX - 2, 10);
    assert_eq!(near_top.ids_of(Owner::Slot(1)), Ok((u32::MAX - 1, u32::MAX - 1)));
    assert_eq!(near_top.ids_of(Owner::Slot(2)), Err(PrivError::Code(Code::BadUid)), "the largest uid is -1 for chown");
    assert_eq!(near_top.ids_of(Owner::Slot(3)), Err(PrivError::Code(Code::BadUid)), "an add that overflows");
    let direct = UidMap { range: None, own: Some((5000, 5001)), ..ids };
    assert_eq!(direct.ids_of(Owner::Slot(0)), Err(PrivError::Code(Code::BadUid)), "no range: no slot");
    assert!(ids.may_hold(5000) && ids.may_hold(100_009));
    assert!(!ids.may_hold(0) && !ids.may_hold(100_010) && !ids.may_hold(99_999));
}

#[tokio::test]
async fn h2_a_second_spawn_on_a_live_slot_is_busy() {
    let mut running = Running::start(Some("exec sleep 300"), |config, _| config).await;
    running.org_dirs("a");
    let (_control, session) = running.session().await;
    let (mut first, answer) = running.spawn(session, &build_form("a", Some(0))).await;
    assert_eq!(answer["answer"], "spawned", "{answer}");
    let first_pid = u32::try_from(answer["pid"].as_u64().unwrap()).unwrap();
    let (_, busy) = running.spawn(session, &build_form("a", Some(0))).await;
    assert_eq!(code(&busy), "busy");
    // The twin: a free slot.
    let (second, free) = running.spawn(session, &build_form("a", Some(1))).await;
    assert_eq!(free["answer"], "spawned", "{free}");
    let second_pid = u32::try_from(free["pid"].as_u64().unwrap()).unwrap();
    drop(second);
    running.exited(second_pid).await;
    first.0.shutdown().await.unwrap();
    running.exited(first_pid).await;
}

#[test]
fn h4_peers() {
    assert!(helper_peer_ok(5000, 5000));
    assert!(!helper_peer_ok(0, 5000), "root is refused");
    assert!(!helper_peer_ok(100_000, 5000), "another uid is refused");
    assert!(router_peer_ok(0));
    assert!(!router_peer_ok(5000));
    assert!(!router_peer_ok(1));
}

// ---------------------------------------------------------------------------------------------------------------------
// H3 frames.

#[tokio::test]
async fn h3_frames() {
    let mut running = Running::start(Some("exit 0"), |config, _| config).await;

    // A length with no body closes after 30 s on the test clock.
    let mut late = running.connect().await;
    late.0.write_all(&10u32.to_be_bytes()).await.unwrap();
    running.clock.sleeping(1).await;
    running.clock.advance(Duration::from_secs(30));
    assert!(late.closed().await, "a frame with no body closes the connection");
    // The twin: a body that comes before the limit is served.
    let mut timely = running.connect().await;
    let hello = br#"{"op":"hello"}"#;
    timely.0.write_all(&u32::try_from(hello.len()).unwrap().to_be_bytes()).await.unwrap();
    running.clock.sleeping(1).await;
    running.clock.advance(Duration::from_secs(29));
    timely.0.write_all(hello).await.unwrap();
    let answer = timely.recv().await;
    assert_eq!(answer["answer"], "hello", "{answer}");
    let session = answer["session"].as_u64().unwrap();

    // A frame of 64 KiB passes; a length of 64 KiB + 1 is `limit`, and the connection closes. The helper answers from
    // the length and reads no body, so the test sends only the length: a body after it would meet the close when it
    // does not fit the send buffer of the socket (8 KiB on macOS), and its write gives `BrokenPipe`.
    let mut body = br#"{"op":"listBuilds"}"#.to_vec();
    body.resize(MAX_ROUTER_FRAME, b' ');
    timely.send_raw(&body).await;
    assert_eq!(timely.recv().await["answer"], "builds");
    let over = u32::try_from(MAX_ROUTER_FRAME + 1).unwrap();
    timely.0.write_all(&over.to_be_bytes()).await.unwrap();
    assert_eq!(code(&timely.recv().await), "limit");
    assert!(timely.closed().await);
    running.session_ended(session).await;

    // An unknown op, an unknown field and a wrong type are `refused`, and the connection closes.
    let first_frames = [
        json!({"op": "reap"}),
        json!({"op": "hello", "x": 1}),
        json!({"op": "listBuilds", "x": 1}),
        json!({"op": "sealBuild", "n": "one"}),
    ];
    for frame in first_frames {
        let mut conn = running.connect().await;
        assert_eq!(code(&conn.ask(frame.clone()).await), "refused", "{frame}");
        assert!(conn.closed().await, "{frame}");
    }
    for frame in [json!({"op": "listBuilds", "x": 1}), json!({"op": "give", "target": {"org": 1}, "to": "router"})] {
        let (mut control, session) = running.session().await;
        assert_eq!(control.ask(json!({"op": "listBuilds"})).await["answer"], "builds", "the twin: a known op is served");
        assert_eq!(code(&control.ask(frame.clone()).await), "refused", "{frame}");
        assert!(control.closed().await, "{frame}");
        running.session_ended(session).await;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// H5 spawn forms (pure).

/// The layout of the H5 forms.
fn layout(has_cgroup: bool) -> Layout {
    Layout { root: PathBuf::from("/srv/root"), ferrobase_bin: PathBuf::from("/usr/local/bin/ferrobase"), has_cgroup }
}

/// The map of `Direct` mode of H5.
fn direct_ids() -> UidMap {
    UidMap { root_uid: 5000, router_uid: 5000, router_gid: 5001, range: None, own: Some((5000, 5001)) }
}

/// The arguments of a spec as text.
fn args_of(spec: &ChildSpec) -> Vec<String> {
    spec.args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect()
}

/// The environment of a spec as a set.
fn env_of(spec: &ChildSpec) -> BTreeSet<(String, String)> {
    spec.env.iter().map(|(name, value)| (name.to_string_lossy().into_owned(), value.to_string_lossy().into_owned())).collect()
}

/// A set of text pairs.
fn pairs(items: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    items.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect()
}

/// The code of a refused form.
fn refusal(form: &SpawnForm, layout: &Layout, ids: &UidMap) -> Code {
    match child_spec(form, layout, ids) {
        Err(PrivError::Code(code)) => code,
        other => panic!("{form:?}: {other:?}"),
    }
}

#[test]
fn h5_the_shard_form() {
    let ids = helper_ids(100_000, 10);
    let mut set = BTreeMap::new();
    set.insert("shard.maxOrgs".to_string(), "50".to_string());
    set.insert("log.sentry.environment".to_string(), "prod".to_string());
    let form = SpawnForm::Shard {
        name: SHARD.into(),
        generation: 7,
        slot: Some(3),
        set: set.clone(),
        sentry_dsn: Some(Hidden("https://key@sentry.example/1".into())),
        limits: None,
        binary: None,
    };
    let spec = child_spec(&form, &layout(false), &ids).unwrap();
    let run = format!("/srv/root/run/{SHARD}/7");
    assert_eq!(spec.program, PathBuf::from("/usr/local/bin/ferrobase"));
    assert_eq!(
        args_of(&spec),
        vec![
            "shard".to_string(),
            "--config-socket".into(),
            format!("{run}/config.sock"),
            "--http-socket".into(),
            format!("{run}/http.sock"),
            "--listen-socket".into(),
            format!("{run}/listen.sock"),
            "--set".into(),
            "log.sentry.environment=prod".into(),
            "--set".into(),
            "shard.maxOrgs=50".into(),
            "--supervisor-gid".into(),
            "5001".into(),
            "--supervisor-uid".into(),
            "5000".into(),
        ]
    );
    let home = format!("/srv/root/shards/{SHARD}/home");
    let tmp = format!("/srv/root/shards/{SHARD}/tmp");
    assert_eq!(
        env_of(&spec),
        pairs(&[
            ("HOME", &home),
            ("TMPDIR", &tmp),
            ("PATH", "/usr/bin:/bin"),
            ("TZ", "UTC"),
            ("FERROBASE_LOG_SENTRY_DSN", "https://key@sentry.example/1")
        ])
    );
    assert_eq!(spec.uid, Some((100_003, 100_003)), "the slot's uid in the helper");
    assert_eq!(spec.cwd, PathBuf::from(&home));

    // `Direct` mode: no uid and no supervisor flag (the twin of the helper case).
    let direct = child_spec(&form, &layout(false), &direct_ids()).unwrap();
    assert_eq!(direct.uid, None);
    let direct_args = args_of(&direct);
    assert!(!direct_args.iter().any(|arg| arg.starts_with("--supervisor")), "{direct_args:?}");
    let helper_args: Vec<String> = args_of(&spec)
        .into_iter()
        .filter(|arg| !["--supervisor-gid", "--supervisor-uid", "5000", "5001"].contains(&arg.as_str()))
        .collect();
    assert_eq!(helper_args, direct_args);

    // A key outside ruling 16, a `Secret` key, a value with a NUL or a line end, a bad DSN.
    for (key, value) in [("files.maxUploadMb", "5"), ("auth.jwtSecret", "x"), ("shard.maxOrgs", "5\n"), ("shard.maxOrgs", "5\0")] {
        let mut bad_set = set.clone();
        bad_set.insert(key.into(), value.into());
        let bad = SpawnForm::Shard {
            name: SHARD.into(),
            generation: 7,
            slot: Some(3),
            set: bad_set,
            sentry_dsn: None,
            limits: None,
            binary: None,
        };
        assert_eq!(refusal(&bad, &layout(false), &ids), Code::BadName, "{key}={value:?}");
    }
    let bad_dsn = SpawnForm::Shard {
        name: SHARD.into(),
        generation: 7,
        slot: Some(3),
        set: BTreeMap::new(),
        sentry_dsn: Some(Hidden("http://x".into())),
        limits: None,
        binary: None,
    };
    assert_eq!(refusal(&bad_dsn, &layout(false), &ids), Code::BadName);
    assert_eq!(refusal(&shard_form("shard-x-1", Some(3)), &layout(false), &ids), Code::BadName);
    assert_eq!(refusal(&shard_form(SHARD, None), &layout(false), &ids), Code::BadUid, "no slot in the helper");
    assert_eq!(refusal(&shard_form(SHARD, Some(10)), &layout(false), &ids), Code::BadUid);
}

#[test]
fn h5_the_set_keys() {
    let secret = ferrobase_router::keys::KEYS
        .iter()
        .find(|key| key.place == ferrobase_router::keys::Place::Secret)
        .expect("the core has a secret key")
        .name;
    assert!(!set_key_ok(secret, false), "a key of place Secret");
    assert!(set_key_ok("files.maxUploadMb", false), "the twin: a key of an org");
    assert!(!set_key_ok("files.maxUploadMb", true), "a key outside ruling 16 in the shard form");
    assert!(set_key_ok("shard.maxOrgs", true) && set_key_ok("convert.workers", true) || set_key_ok("shard.maxOrgs", true));
    assert!(!set_key_ok("no.suchKey", false), "a key that the core does not have");
}

#[test]
fn h5_the_build_form() {
    let ids = helper_ids(100_000, 10);
    let mut set = BTreeMap::new();
    set.insert("files.maxUploadMb".to_string(), "20".to_string());
    let builds = BuildsSettings {
        memory_mb: 900,
        seconds: 600,
        keep_days: 7,
        concurrency: 2,
        max_mb: 2048,
        copy_max_mb: 8192,
        pids: Some(300),
        cpu: Some(150),
    };
    let limits = Limits::of_builds(&builds);
    assert_eq!(limits, Some(Limits { memory_mb: 900, pids: 300, cpu: 150 }), "the limits of BuildsSettings (ruling 49)");
    let form = SpawnForm::Build {
        slug: "acme".into(),
        n: 4,
        slot: Some(2),
        app: PathBuf::from("/srv/apps/one"),
        set: set.clone(),
        memory_mb: 900,
        seconds: 600,
        limits,
        binary: None,
    };
    let spec = child_spec(&form, &layout(true), &ids).unwrap();
    assert_eq!(
        args_of(&spec),
        [
            "build",
            "--app",
            "/srv/apps/one",
            "--data",
            "/srv/root/orgs/acme/data",
            "--set",
            "files.maxUploadMb=20",
            "--env-file",
            "/srv/root/orgs/acme/runtime/operator.env",
            "--out",
            "/srv/root/builds/tmp-4/out",
            "--max-memory",
            "900",
            "--time-limit",
            "600",
            "--json",
        ]
    );
    assert_eq!(
        env_of(&spec),
        pairs(&[("HOME", "/srv/root/orgs/acme/tmp"), ("TMPDIR", "/srv/root/orgs/acme/tmp"), ("PATH", "/usr/bin:/bin"), ("TZ", "UTC")])
    );
    assert_eq!(spec.uid, Some((100_002, 100_002)));

    // `limits` with no cgroup root, and no `limits` with one: refused (twins: each with its match).
    assert_eq!(refusal(&form, &layout(false), &ids), Code::BadName, "limits with no cgroup root");
    let mut no_limits = form.clone();
    if let SpawnForm::Build { limits, .. } = &mut no_limits {
        *limits = None;
    }
    assert_eq!(refusal(&no_limits, &layout(true), &ids), Code::BadName, "no limits with a cgroup root");
    assert!(child_spec(&no_limits, &layout(false), &ids).is_ok());

    // `app`: relative, with `..`, below the root (each refused; the twin above passes).
    for app in ["srv/apps/one", "/srv/apps/../root/x", "/srv/root/apps/one", "/srv/root"] {
        let mut bad = no_limits.clone();
        if let SpawnForm::Build { app: field, .. } = &mut bad {
            *field = PathBuf::from(app);
        }
        assert_eq!(refusal(&bad, &layout(false), &ids), Code::BadPath, "{app}");
    }
}

#[test]
fn h5_the_package_form() {
    let ids = helper_ids(100_000, 10);
    let mut env = BTreeMap::new();
    env.insert("FERROBASE_PACKAGES_NPM_REGISTRY".to_string(), Hidden("https://npm.example".into()));
    let builds = BuildsSettings {
        memory_mb: 700,
        seconds: 600,
        keep_days: 7,
        concurrency: 2,
        max_mb: 2048,
        copy_max_mb: 8192,
        pids: Some(200),
        cpu: Some(100),
    };
    let form = SpawnForm::Package {
        slug: "acme".into(),
        slot: Some(1),
        app: PathBuf::from("/srv/apps/one"),
        command: PackageCommand::Install,
        specs: vec!["/srv/packages/crm".into(), "billing".into()],
        grants: vec!["crm:fetch".into()],
        grant_all: false,
        dry_run: true,
        allow_data_loss: true,
        files_gone: false,
        env: env.clone(),
        limits: Limits::of_builds(&builds),
        binary: None,
    };
    let spec = child_spec(&form, &layout(true), &ids).unwrap();
    assert_eq!(
        args_of(&spec),
        [
            "package",
            "install",
            "--data",
            "/srv/root/orgs/acme/data",
            "--app",
            "/srv/apps/one",
            "--json",
            "--dry-run",
            "--allow-data-loss",
            "--grant",
            "crm:fetch",
            "--",
            "/srv/packages/crm",
            "billing",
        ]
    );
    assert_eq!(
        env_of(&spec),
        pairs(&[
            ("HOME", "/srv/root/orgs/acme/tmp"),
            ("TMPDIR", "/srv/root/orgs/acme/tmp"),
            ("PATH", "/usr/bin:/bin"),
            ("TZ", "UTC"),
            ("FERROBASE_PACKAGES_NPM_REGISTRY", "https://npm.example"),
        ])
    );
    assert_eq!(spec.uid, Some((100_001, 100_001)));
    let grant = SpawnForm::Package {
        slug: "acme".into(),
        slot: Some(1),
        app: PathBuf::from("/srv/apps/one"),
        command: PackageCommand::Grant,
        specs: vec!["crm:sql".into()],
        grants: vec![],
        grant_all: false,
        dry_run: false,
        allow_data_loss: false,
        files_gone: false,
        env: BTreeMap::new(),
        limits: None,
        binary: None,
    };
    assert_eq!(
        args_of(&child_spec(&grant, &layout(false), &ids).unwrap()),
        ["package", "grant", "--data", "/srv/root/orgs/acme/data", "--json", "--", "crm:sql"]
    );

    // Each refusal (the form above is the twin that passes).
    let with = |change: &dyn Fn(&mut SpawnForm)| {
        let mut bad = form.clone();
        change(&mut bad);
        refusal(&bad, &layout(true), &ids)
    };
    let set_specs = |specs: Vec<&'static str>| {
        move |form: &mut SpawnForm| {
            if let SpawnForm::Package { specs: field, .. } = form {
                *field = specs.iter().map(|spec| (*spec).to_string()).collect();
            }
        }
    };
    assert_eq!(with(&set_specs(vec!["-x"])), Code::BadName, "a spec -x");
    assert_eq!(with(&set_specs(vec!["/srv/root/orgs/b"])), Code::BadPath, "a path spec below the root");
    assert_eq!(with(&set_specs(vec!["./crm"])), Code::BadPath, "a relative path spec");
    assert_eq!(with(&set_specs(vec!["a\0b"])), Code::BadName, "a spec with a NUL");
    assert_eq!(with(&set_specs(vec![])), Code::BadName, "no spec");
    let long: &'static str = "a".repeat(513).leak();
    assert_eq!(with(&set_specs(vec![long])), Code::BadName, "a spec of 513 bytes");
    let set_grants = |grants: Vec<&'static str>| {
        move |form: &mut SpawnForm| {
            if let SpawnForm::Package { grants: field, .. } = form {
                *field = grants.iter().map(|grant| (*grant).to_string()).collect();
            }
        }
    };
    assert_eq!(with(&set_grants(vec!["crm: fetch"])), Code::BadName, "a grant with a space");
    let set_env = |name: &str, value: &str| {
        let (name, value) = (name.to_string(), value.to_string());
        move |form: &mut SpawnForm| {
            if let SpawnForm::Package { env: field, .. } = form {
                field.insert(name.clone(), Hidden(value.clone()));
            }
        }
    };
    assert_eq!(with(&set_env("PATH", "/tmp")), Code::BadName, "an env name PATH");
    assert_eq!(with(&set_env("FERROBASE_SECRET_KEY", "k")), Code::BadName, "FERROBASE_SECRET_KEY");
    assert_eq!(with(&set_env("FERROBASE_X", "a\nb")), Code::BadName, "a value with a line end");
    let many = |form: &mut SpawnForm| {
        if let SpawnForm::Package { env: field, .. } = form {
            field.clear();
            for index in 0..33 {
                field.insert(format!("FERROBASE_N{index}"), Hidden("1".into()));
            }
        }
    };
    assert_eq!(with(&many), Code::BadName, "33 env names");
    let thirty_two = |form: &mut SpawnForm| {
        if let SpawnForm::Package { env: field, .. } = form {
            field.clear();
            for index in 0..32 {
                field.insert(format!("FERROBASE_N{index}"), Hidden("1".into()));
            }
        }
    };
    let mut fine = form.clone();
    thirty_two(&mut fine);
    assert!(child_spec(&fine, &layout(true), &ids).is_ok(), "the twin: 32 env names");

    assert!(spec_ok("/srv/packages/crm", Path::new("/srv/root")) && !spec_ok("-x", Path::new("/srv/root")));
    assert!(grant_ok("@scope/crm:fetch") && !grant_ok("crm:Fetch") && !grant_ok("crm") && !grant_ok(":fetch"));
    assert!(!grant_ok("-crm:fetch") && !grant_ok("crm:-fetch"), "a leading - (item 7)");
    assert!(
        env_name_ok("FERROBASE_A_1")
            && !env_name_ok("FERROBASE_")
            && !env_name_ok("FERROBASE_a")
            && !env_name_ok(&format!("FERROBASE_{}", "A".repeat(65)))
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// H6 paths.

/// The answer of a `Give` of `target` to `to` on `control`.
async fn give(control: &mut Conn, target: &GiveTarget, to: Owner) -> Value {
    control.ask(json!({"op": "give", "target": target, "to": to})).await
}

#[tokio::test]
async fn h6_paths() {
    let running = Running::start(Some("exit 0"), |config, _| config).await;
    let root = running.root.clone();
    let outside = running._parent.path().join("outside.txt");
    std::fs::write(&outside, "x").unwrap();
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
    let org = root.join("orgs/a");
    std::fs::create_dir_all(org.join("d")).unwrap();
    std::fs::write(org.join("f"), "f").unwrap();
    std::fs::write(org.join("d/g"), "g").unwrap();
    std::os::unix::fs::symlink(&outside, org.join("l")).unwrap();
    std::fs::set_permissions(&org, std::fs::Permissions::from_mode(0o750)).unwrap();
    let (mut control, _) = running.session().await;

    // The plan: each entry below the target with its kind; the link is an entry of its own, its target is not.
    let (uid, gid) = own_ids();
    let ids = UidMap {
        root_uid: uid,
        router_uid: uid,
        router_gid: gid,
        range: Some(UidRange { base: 3_999_100, count: 8 }),
        own: Some((uid, gid)),
    };
    let root_fd = ferrobase_router::privileged::open_root(&root).unwrap();
    let mut entries: Vec<(String, EntryKind)> =
        uids::plan(&root_fd, &GiveTarget::Org("a".into()), &ids).unwrap().into_iter().map(|entry| (entry.path, entry.kind)).collect();
    entries.sort();
    assert_eq!(
        entries,
        vec![("d".into(), EntryKind::Dir), ("d/g".into(), EntryKind::File), ("f".into(), EntryKind::File), ("l".into(), EntryKind::Link)]
    );
    let given = give(&mut control, &GiveTarget::Org("a".into()), Owner::Router).await;
    assert_eq!(given["answer"], "given", "{given}");
    assert_eq!(given["plan"]["target"], "orgs/a");
    assert_eq!(given["plan"]["entries"], 4);
    assert_eq!(mode_of(&org), 0o700, "Give(Org) leaves 0700");
    assert_eq!(mode_of(&outside), 0o644, "the target of a link is not touched");

    // `orgs/b` is a link to another directory: `bad_path`, and that directory keeps its mode.
    let elsewhere = running._parent.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.join("orgs/b")).unwrap();
    assert_eq!(code(&give(&mut control, &GiveTarget::Org("b".into()), Owner::Router).await), "bad_path");
    assert_eq!(mode_of(&elsewhere), 0o755);

    // `orgs` is a link: `bad_path`, and `a` behind it keeps its mode.
    std::fs::set_permissions(&org, std::fs::Permissions::from_mode(0o750)).unwrap();
    std::fs::rename(root.join("orgs"), root.join("orgs-real")).unwrap();
    std::os::unix::fs::symlink(root.join("orgs-real"), root.join("orgs")).unwrap();
    assert_eq!(code(&give(&mut control, &GiveTarget::Org("a".into()), Owner::Router).await), "bad_path");
    assert_eq!(mode_of(&root.join("orgs-real/a")), 0o750);
    std::fs::remove_file(root.join("orgs")).unwrap();
    std::fs::rename(root.join("orgs-real"), root.join("orgs")).unwrap();

    // A hard-linked file and a FIFO stop the walk: nothing changes.
    let hard = root.join("orgs/c");
    std::fs::create_dir(&hard).unwrap();
    std::fs::write(hard.join("x"), "x").unwrap();
    std::fs::hard_link(hard.join("x"), hard.join("y")).unwrap();
    std::fs::set_permissions(&hard, std::fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(code(&give(&mut control, &GiveTarget::Org("c".into()), Owner::Router).await), "bad_path");
    assert_eq!(mode_of(&hard), 0o750);
    let fifo = root.join("orgs/e");
    std::fs::create_dir(&fifo).unwrap();
    nix::unistd::mkfifo(&fifo.join("pipe"), nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    assert_eq!(code(&give(&mut control, &GiveTarget::Org("e".into()), Owner::Router).await), "bad_path");
    // The twin: the same walk passes once the hard link goes.
    std::fs::remove_file(hard.join("y")).unwrap();
    assert_eq!(give(&mut control, &GiveTarget::Org("c".into()), Owner::Router).await["answer"], "given");

    // `RunDir` to a slot: 0710 (with the set-group-id bit) and the router's group; to the router, and `Org` to a slot:
    // 0700.
    let run = root.join("run").join(SHARD);
    std::fs::create_dir(&run).unwrap();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o711)).unwrap();
    std::fs::create_dir(run.join("7")).unwrap();
    let to_slot = give(&mut control, &GiveTarget::RunDir(SHARD.into(), 7), Owner::Slot(2)).await;
    assert_eq!(to_slot["answer"], "given", "{to_slot}");
    assert_eq!(mode_of(&run.join("7")), RUN_DIR_SLOT_MODE);
    assert_eq!(RUN_DIR_SLOT_MODE & 0o777, 0o710);
    assert_eq!(std::fs::metadata(run.join("7")).unwrap().gid(), gid, "the group --router-gid");
    give(&mut control, &GiveTarget::RunDir(SHARD.into(), 7), Owner::Router).await;
    assert_eq!(mode_of(&run.join("7")), 0o700);
    assert_eq!(give(&mut control, &GiveTarget::Org("a".into()), Owner::Slot(2)).await["answer"], "given");
    assert_eq!(mode_of(&org), 0o700);
    assert_eq!(code(&give(&mut control, &GiveTarget::Org("a".into()), Owner::Slot(8)).await), "bad_uid");
    assert_eq!(code(&give(&mut control, &GiveTarget::Org("A".into()), Owner::Router).await), "bad_name");

    // The owner check on the way: with another router's uid (and the test's uid in the range, so the slug passes), `orgs`
    // (of the test's uid) is `bad_path` (the twin: the plan above). The owner check of a slug of another uid needs root:
    // RH3.
    let other_router = UidMap { router_uid: uid + 1, range: Some(UidRange { base: uid, count: 1 }), ..ids };
    assert_eq!(uids::plan(&root_fd, &GiveTarget::Org("a".into()), &other_router).map(|_| ()), Err(PrivError::Code(Code::BadPath)));
}

// ---------------------------------------------------------------------------------------------------------------------
// H7 signals.

#[tokio::test]
async fn h7_signals() {
    let mut running = Running::start(Some("exec sleep 300"), |config, _| config).await;
    running.org_dirs("a");
    let (mut control, session) = running.session().await;
    let (mut child_conn, spawned) = running.spawn(session, &build_form("a", Some(0))).await;
    let child = spawned["child"].as_u64().unwrap();
    assert_eq!(code(&control.ask(json!({"op": "signal", "child": 999, "sig": "term"})).await), "not_owned", "an unknown id");
    assert_eq!(control.ask(json!({"op": "signal", "child": child, "sig": "term"})).await["answer"], "done", "the twin: a live child");
    let (_, exit) = child_conn.until_exit().await;
    assert_eq!(exit["signal"], 15, "{exit}");
    assert_eq!(code(&control.ask(json!({"op": "signal", "child": child, "sig": "term"})).await), "not_owned", "an exited child");

    // A child of an ended session.
    let (_conn, spawned) = running.spawn(session, &build_form("a", Some(1))).await;
    let old = spawned["child"].as_u64().unwrap();
    let old_pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
    // A request with a `pid` field is `refused`, and closes the control connection: the session ends.
    assert_eq!(code(&control.ask(json!({"op": "signal", "child": old, "sig": "kill", "pid": old_pid})).await), "refused");
    assert!(control.closed().await);
    running.session_ended(session).await;
    let (mut next, _) = running.session().await;
    assert_eq!(code(&next.ask(json!({"op": "signal", "child": old, "sig": "term"})).await), "not_owned", "an id of an ended session");
}

/// A helper with a fake cgroup root (a plain directory of the test) and one build child of slot 0 in it. The test
/// writes `cgroup.events` (the kernel writes it on a real cgroup).
struct CgroupChild {
    running: Running,
    _cgroups: tempfile::TempDir,
    cgroup: PathBuf,
    control: Conn,
    conn: Conn,
    spawned: Value,
    session: u64,
}

/// A build form of slot 0 with limits.
fn limited_build() -> SpawnForm {
    let mut form = build_form("a", Some(0));
    if let SpawnForm::Build { limits, .. } = &mut form {
        *limits = Some(Limits { memory_mb: 64, pids: 100, cpu: 50 });
    }
    form
}

/// Starts a [`CgroupChild`] whose child runs `script`, with `populated <populated>` in `cgroup.events`.
async fn cgroup_child(script: &str, populated: &str) -> CgroupChild {
    let cgroups = private_dir();
    let cgroup_root = cgroups.path().to_path_buf();
    let running = Running::start(Some(script), |config, _| config.with_cgroup_root(&cgroup_root)).await;
    running.org_dirs("a");
    let (control, session) = running.session().await;
    let (conn, spawned) = running.spawn(session, &limited_build()).await;
    assert_eq!(spawned["answer"], "spawned", "{spawned}");
    let made: Vec<PathBuf> = std::fs::read_dir(&cgroup_root).unwrap().map(|entry| entry.unwrap().path()).collect();
    let [cgroup] = made.as_slice() else { panic!("one cgroup: {made:?}") };
    let cgroup = cgroup.clone();
    std::fs::write(cgroup.join("cgroup.events"), format!("populated {populated}\nfrozen 0\n")).unwrap();
    CgroupChild { running, _cgroups: cgroups, cgroup, control, conn, spawned, session }
}

#[tokio::test]
async fn h7_kill_writes_cgroup_kill() {
    let CgroupChild { running: _running, _cgroups, cgroup, mut control, conn: mut child_conn, spawned, session: _ } =
        cgroup_child("exec sleep 300", "0").await;
    let pid = spawned["pid"].as_u64().unwrap();
    let read = |name: &str| std::fs::read_to_string(cgroup.join(name)).unwrap();
    assert_eq!(read("memory.max"), (64u64 * 1024 * 1024).to_string());
    assert_eq!(read("pids.max"), "100");
    assert_eq!(read("cpu.max"), "50000 100000");
    assert_eq!(read("cgroup.procs"), pid.to_string(), "the pid is in cgroup.procs before Spawned");
    assert!(!cgroup.join("cgroup.kill").exists());
    let child = spawned["child"].as_u64().unwrap();
    assert_eq!(control.ask(json!({"op": "signal", "child": child, "sig": "kill"})).await["answer"], "done");
    assert_eq!(read("cgroup.kill"), "1", "the Kill writes cgroup.kill before its answer");
    let (_, exit) = child_conn.until_exit().await;
    assert_eq!(exit["signal"], 9);
}

/// Fix 2 of the security review (ruling 40, checklist 64): a child that exits on SIGTERM also gets `cgroup.kill`.
#[tokio::test]
async fn h7_a_term_also_writes_cgroup_kill() {
    let CgroupChild { running: _running, _cgroups, cgroup, mut control, conn: mut child_conn, spawned, session: _ } =
        cgroup_child("exec sleep 300", "0").await;
    let child = spawned["child"].as_u64().unwrap();
    assert_eq!(control.ask(json!({"op": "signal", "child": child, "sig": "term"})).await["answer"], "done");
    let (_, exit) = child_conn.until_exit().await;
    assert_eq!(exit["signal"], 15);
    assert_eq!(std::fs::read_to_string(cgroup.join("cgroup.kill")).unwrap(), "1");
}

/// Fix 2 of the security review: while `cgroup.events` says `populated 1` after the exit of the child, its slot stays
/// busy and no `Exited` goes out; `populated 0` frees it (the twin).
#[tokio::test]
async fn h7_the_slot_stays_busy_while_the_cgroup_is_populated() {
    let CgroupChild { mut running, _cgroups, cgroup, control: _control, conn: mut child_conn, spawned, session } =
        cgroup_child("exit 0", "1").await;
    let pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
    running.event(|event| *event == RunEvent::GroupLives { pid }).await;
    assert_eq!(code(&running.spawn(session, &limited_build()).await.1), "busy", "the slot is not free");
    std::fs::write(cgroup.join("cgroup.events"), "populated 0\nfrozen 0\n").unwrap();
    running.clock.advance(ferrobase_router::child::GROUP_RECHECK);
    running.exited(pid).await;
    let (_, exit) = child_conn.until_exit().await;
    assert_eq!(exit["code"], 0);
}

/// Fix 2 of the security review, with no cgroup root: a child leaves a process in its group that ignores SIGHUP and
/// SIGTERM, then exits. The slot is freed (and `Exited` goes out) only after that process is dead.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn h7_a_process_that_a_child_left_ends_before_its_slot_is_free() {
    let script = "trap '' HUP TERM\nsleep 300 >/dev/null 2>&1 &\necho $!\nexit 0";
    let mut running = Running::start(Some(script), |config, _| config).await;
    running.org_dirs("a");
    let (_control, session) = running.session().await;
    let (mut conn, spawned) = running.spawn(session, &build_form("a", Some(0))).await;
    let pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
    let left: u32 = conn.recv().await["text"].as_str().unwrap().parse().unwrap();
    // Each check that finds a process alive waits on the test clock: move it on until the exit.
    while running.event(|event| matches!(event, RunEvent::Exited { .. } | RunEvent::GroupLives { .. })).await != (RunEvent::Exited { pid })
    {
        running.clock.advance(ferrobase_router::child::GROUP_RECHECK);
    }
    // A dead process is gone or a zombie that its new parent did not reap yet: it cannot run.
    let state = std::fs::read_to_string(format!("/proc/{left}/stat")).ok();
    let running_state = state.as_deref().and_then(|stat| stat.rsplit(')').next()).map(|rest| rest.trim_start().chars().next());
    assert!(matches!(running_state, None | Some(Some('Z' | 'X'))), "the process that the child left is dead: {state:?}");
    let (_, exit) = conn.until_exit().await;
    assert_eq!(exit["code"], 0);
}

/// Fix round 3, I1: after the first `Empty` the group id is free and can go to an unrelated process; the watch never
/// asks the group again, so a sweep cannot signal it. The twin: before the first `Empty` a group that lives is signalled.
#[test]
fn h7_the_group_watch_stops_at_the_first_empty() {
    let mut watch = GroupWatch::default();
    assert_eq!(watch.look(|| GroupState::Lives), GroupState::Lives, "the twin: a group that lives before Empty");
    assert_eq!(watch.look(|| GroupState::Empty), GroupState::Empty);
    let mut asked = false;
    let later = watch.look(|| {
        asked = true;
        GroupState::Lives
    });
    assert_eq!(later, GroupState::Empty, "a reused group id is not ours");
    assert!(!asked, "the group is not asked again after Empty");
    let mut other = GroupWatch::default();
    assert_eq!(other.look(|| GroupState::NotOurs), GroupState::NotOurs);
    assert_eq!(other.look(|| GroupState::Lives), GroupState::Empty, "NotOurs also ends the watch of the group");
}

/// Sends SIGKILL, on drop, to the process whose pid a test script wrote to the file: a process that a test child left
/// does not outlive the test, also when an assert fails first.
#[cfg(target_os = "linux")]
struct KillOnDrop(PathBuf);

#[cfg(target_os = "linux")]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let pid = std::fs::read_to_string(&self.0).ok().and_then(|text| text.trim().parse::<i32>().ok());
        if let Some(pid) = pid {
            let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
        }
    }
}

/// Fix round 3, I2: a process that left the group (`setsid`) and holds stdout open, with no cgroup. The lines do not
/// end, so after `CLEAR_BOUND` on the test clock the exit goes out and the slot is quarantined.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn h7_lines_that_do_not_end_are_bound() {
    // The escaped process writes its pid first (for the guard), then tells the child that it left the group.
    let script = "f=\"$TMPDIR/escape.fifo\"\nmkfifo \"$f\"\nsetsid sh -c 'echo $$ > \"$2\"; echo x > \"$1\"; exec sleep 300' escape \"$f\" \"$TMPDIR/escaped.pid\" &\nread x < \"$f\"\nexit 0";
    let mut running = Running::start(Some(script), |config, _| config).await;
    running.org_dirs("a");
    let _escaped = KillOnDrop(running.root.join("orgs/a/tmp/escaped.pid"));
    let (_control, session) = running.session().await;
    let (mut conn, spawned) = running.spawn(session, &build_form("a", Some(0))).await;
    let pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
    running.event(|event| *event == RunEvent::RelayWaits { pid }).await;
    running.clock.advance(ferrobase_router::child::CLEAR_BOUND);
    running.event(|event| *event == RunEvent::Quarantined { pid }).await;
    let (_, exit) = conn.until_exit().await;
    assert_eq!(exit["code"], 0, "the exit goes to the router after the bound");
}

/// Ruling R-3b-3: with a cgroup the end of a child never signals its process group (the leader is reaped, so the
/// group id can belong to another process); only the cgroup is used. A process that the child left stays in the group.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn h7_a_child_with_a_cgroup_gets_no_group_signal_after_its_end() {
    let script = "sleep 300 >/dev/null 2>&1 &\necho $! > \"$TMPDIR/left.pid\"\nexit 0";
    let CgroupChild { mut running, _cgroups, cgroup: _, control: _control, conn: _conn, spawned, session: _ } =
        cgroup_child(script, "1").await;
    let _left = KillOnDrop(running.root.join("orgs/a/tmp/left.pid"));
    let pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
    let first = running.event(|event| matches!(event, RunEvent::GroupKilled { .. } | RunEvent::GroupLives { .. })).await;
    assert_eq!(first, RunEvent::GroupLives { pid }, "the first sweep used the cgroup only");
}

/// The twin of R-3b-3: with no cgroup, the sweep sends SIGKILL to the process group while it has a process.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn h7_a_child_with_no_cgroup_gets_a_group_signal() {
    let script = "sleep 300 >/dev/null 2>&1 &\necho $! > \"$TMPDIR/left.pid\"\nexit 0";
    let mut running = Running::start(Some(script), |config, _| config).await;
    running.org_dirs("a");
    let _left = KillOnDrop(running.root.join("orgs/a/tmp/left.pid"));
    let (_control, session) = running.session().await;
    let (_conn, spawned) = running.spawn(session, &build_form("a", Some(0))).await;
    let pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
    let first = running.event(|event| matches!(event, RunEvent::GroupKilled { .. } | RunEvent::GroupLives { .. })).await;
    assert_eq!(first, RunEvent::GroupKilled { pid });
}

/// The twin of I2: lines that end give the exit with no wait on the clock and no quarantine.
#[tokio::test]
async fn h7_lines_that_end_give_the_exit() {
    let mut running = Running::start(Some("echo done\nexit 0"), |config, _| config).await;
    running.org_dirs("a");
    let (_control, session) = running.session().await;
    let (mut conn, spawned) = running.spawn(session, &build_form("a", Some(0))).await;
    let pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
    let end = running.event(|event| matches!(event, RunEvent::Exited { .. } | RunEvent::Quarantined { .. })).await;
    assert_eq!(end, RunEvent::Exited { pid });
    let (lines, exit) = conn.until_exit().await;
    assert!(lines.iter().any(|line| line["text"] == "done"), "{lines:?}");
    assert_eq!(exit["code"], 0);
}

#[tokio::test]
async fn h7_kill_with_no_cgroup_root_writes_nothing() {
    let running = Running::start(Some("exec sleep 300"), |config, _| config).await;
    running.org_dirs("a");
    let (mut control, session) = running.session().await;
    let (mut child_conn, spawned) = running.spawn(session, &build_form("a", Some(0))).await;
    let child = spawned["child"].as_u64().unwrap();
    assert_eq!(control.ask(json!({"op": "signal", "child": child, "sig": "kill"})).await["answer"], "done");
    let (_, exit) = child_conn.until_exit().await;
    assert_eq!(exit["signal"], 9);
    let written: Vec<_> = walk_files(&running.root).into_iter().filter(|path| path.ends_with("cgroup.kill")).collect();
    assert!(written.is_empty(), "{written:?}");
}

/// Each file below `dir`.
fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if std::fs::symlink_metadata(&path).unwrap().is_dir() {
            out.extend(walk_files(&path));
        } else {
            out.push(path);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------------------------------
// H8 session, H9 child connection.

#[tokio::test]
async fn h8_the_end_of_a_session_stops_its_children_before_the_next_hello() {
    // The shell ignores SIGTERM, then says so; `sleep` keeps the ignored SIGTERM across `exec`.
    let mut running = Running::start(Some("trap '' TERM\necho ignoring\nexec sleep 300"), |config, _| config).await;
    running.org_dirs("a");
    let (control, session) = running.session().await;
    let mut second = running.connect().await;
    assert_eq!(code(&second.ask(json!({"op": "hello"})).await), "busy", "a second Hello while one lives");
    let (mut child_conn, spawned) = running.spawn(session, &build_form("a", Some(0))).await;
    let pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
    assert_eq!(child_conn.recv().await["text"], "ignoring", "the trap is set before the stop");
    drop(control);
    running.event(|event| *event == RunEvent::Termed { pid }).await;
    // The child ignores SIGTERM. The next Hello waits for its exit; the clock moves only once the Hello waits.
    second.send(&json!({"op": "hello"})).await;
    running.event(|event| *event == RunEvent::WaitingForChildren { children: 1 }).await;
    running.clock.advance(Duration::from_secs(15));
    let first = tokio::select! {
        biased;
        event = running.event(|event| *event == RunEvent::Exited { pid }) => format!("{event:?}"),
        answer = second.recv() => format!("answer {answer}"),
    };
    assert_eq!(first, format!("{:?}", RunEvent::Exited { pid }), "the exit comes before the answer of the next Hello");
    assert_eq!(second.recv().await["answer"], "hello");
    let (_, exit) = child_conn.until_exit().await;
    assert_eq!(exit["signal"], 9, "SIGKILL after 15 s");
}

#[tokio::test]
async fn h9_the_end_of_a_child_connection_ends_only_its_child() {
    let mut running = Running::start(Some("exec sleep 300"), |config, _| config).await;
    running.org_dirs("a");
    let (mut control, session) = running.session().await;
    let (first, one) = running.spawn(session, &build_form("a", Some(0))).await;
    let (mut second, two) = running.spawn(session, &build_form("a", Some(1))).await;
    let first_pid = u32::try_from(one["pid"].as_u64().unwrap()).unwrap();
    drop(first);
    running.exited(first_pid).await;
    // The other child lives: a signal still reaches it.
    let other = two["child"].as_u64().unwrap();
    assert_eq!(control.ask(json!({"op": "signal", "child": other, "sig": "term"})).await["answer"], "done");
    let (_, exit) = second.until_exit().await;
    assert_eq!(exit["signal"], 15);
}

// ---------------------------------------------------------------------------------------------------------------------
// H10 limits.

#[tokio::test]
async fn h10_limits() {
    let running = Running::start(Some("exit 0"), |config, _| config.with_uid_range(2)).await;
    // uidRange + 2 = 4 connections at once; the fifth is closed at accept.
    let mut conns = Vec::new();
    for _ in 0..4 {
        conns.push(running.connect().await);
    }
    let mut fifth = running.connect().await;
    assert!(fifth.closed().await, "connection uidRange + 3 is closed");
    // A write after a close at accept meets the close; `send_or_closed` reports it (the root test RH2 needs this).
    assert!(!fifth.send_or_closed(&json!({"op": "hello"})).await, "the write meets the close");
    let mut control = conns.pop().unwrap();
    let hello = control.ask(json!({"op": "hello"})).await;
    assert_eq!(hello["answer"], "hello", "the twin: connection uidRange + 2 is served");
    let session = hello["session"].as_u64().unwrap();

    // 200 requests in one second pass; the 201st is `limit`.
    for index in 0..200 {
        assert_eq!(control.ask(json!({"op": "listBuilds"})).await["answer"], "builds", "request {index}");
    }
    assert_eq!(code(&control.ask(json!({"op": "listBuilds"})).await), "limit");
    running.clock.advance(Duration::from_secs(1));
    assert_eq!(control.ask(json!({"op": "listBuilds"})).await["answer"], "builds", "the next second");

    // 60 spawns in one minute pass the limit (each is refused by its form here); the 61st is `limit`.
    let mut child_conn = conns.pop().unwrap();
    let form = build_form("a", Some(99));
    for index in 0..60 {
        let answer = child_conn.ask(json!({"op": "spawn", "session": session, "form": form})).await;
        assert_eq!(code(&answer), "bad_uid", "spawn {index}");
    }
    assert_eq!(code(&child_conn.ask(json!({"op": "spawn", "session": session, "form": form})).await), "limit");
}

// ---------------------------------------------------------------------------------------------------------------------
// H11 relay.

#[tokio::test]
async fn h11_relay() {
    let script = "printf 'first\\n'\nhead -c 1100000 /dev/zero | tr '\\000' a\nprintf '\\nafter\\n'\ni=0\nwhile [ $i -lt 300 ]; do echo \"flood $i\"; i=$((i+1)); done";
    let running = Running::start(Some(script), |config, _| config).await;
    running.org_dirs("a");
    let (_control, session) = running.session().await;
    let (mut child_conn, spawned) = running.spawn(session, &build_form("a", Some(0))).await;
    assert_eq!(spawned["answer"], "spawned");
    let (frames, exit) = child_conn.until_exit().await;
    assert_eq!(exit["code"], 0);
    let lines: Vec<&Value> = frames.iter().filter(|frame| frame["answer"] == "line").collect();
    assert_eq!(lines[0]["text"], "first", "the first stdout line is the first Line");
    assert_eq!(lines[0]["stream"], "stdout");
    let long = lines[1]["text"].as_str().unwrap();
    assert_eq!(long.len(), MAX_LINE, "a line over 1 MiB is cut at 1 MiB");
    assert!(long.bytes().all(|byte| byte == b'a'));
    assert_eq!(lines[2]["text"], "after", "the next line is whole");
    assert_eq!(lines.len(), 200, "200 lines a second");
    assert_eq!(lines[199]["text"], "flood 196");
    let dropped: Vec<&Value> = frames.iter().filter(|frame| frame["answer"] == "dropped").collect();
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0]["count"], 103, "the flood gives Dropped with the count");
}

// ---------------------------------------------------------------------------------------------------------------------
// H12 seal.

/// Writes a `build.json` with `inputs` into `dir`.
fn write_build_json(dir: &Path, inputs: &Value) {
    std::fs::write(dir.join("build.json"), json!({"buildId": BUILD_ID, "formatVersion": 1, "inputs": inputs}).to_string()).unwrap();
}

/// Makes the output `builds/tmp-<n>/out/` of a build that the test writes by hand, and gives its path.
fn out_dir(builds: &Path, n: u32) -> PathBuf {
    let dir = builds.join(format!("tmp-{n}")).join(BUILD_OUT);
    std::fs::create_dir(&dir).unwrap();
    dir
}

#[tokio::test]
async fn h12_seal() {
    let mut running = Running::start(Some("exec sleep 300"), |config, _| config).await;
    let builds = running.root.join("builds");
    let (mut control, session) = running.session().await;
    assert_eq!(control.ask(json!({"op": "makeBuildDir", "n": 1, "slot": 0})).await["answer"], "done");
    let tmp = builds.join("tmp-1");
    assert_eq!(mode_of(&tmp), 0o700);
    let out = out_dir(&builds, 1);
    let inputs = json!({"packages": {"b": "2", "a": "1"}, "schema": [1, 2]});
    write_build_json(&out, &inputs);
    std::fs::create_dir(out.join("client")).unwrap();
    std::fs::write(out.join("client/app.js"), "x").unwrap();
    // What a build leaves beside its output (the temp directory of a killed build) goes with `tmp-1`, outside the key.
    std::fs::create_dir(tmp.join(".out.building-9-0")).unwrap();
    std::fs::write(tmp.join(".out.building-9-0/half.js"), "half").unwrap();
    let sealed = control.ask(json!({"op": "sealBuild", "n": 1, "maxMb": 2048})).await;
    assert_eq!(sealed["answer"], "sealed", "{sealed}");
    // The key is the hash of the sealed tree and the hash of the inputs: the claimed build id is not trusted (B9).
    let key = BuildKey::parse(sealed["key"].as_str().unwrap()).unwrap();
    let claimed = BuildKey::of(BUILD_ID, &inputs).unwrap();
    assert_ne!(key, claimed, "the key does not take the build id of build.json");
    assert_eq!(key.as_str().get(65..), claimed.as_str().get(65..), "the key keeps the hash of the inputs");
    assert_eq!(sealed["buildId"], BUILD_ID, "the answer gives the claimed build id as information");
    assert_eq!(canonical_json(&json!({"b": 1, "a": [2, {"d": 1, "c": 2}]})), r#"{"a":[2,{"c":2,"d":1}],"b":1}"#);
    let done = builds.join(key.as_str());
    assert!(!tmp.exists());
    assert_eq!(mode_of(&done), 0o555);
    assert_eq!(mode_of(&done.join("client")), 0o555);
    assert_eq!(mode_of(&done.join("client/app.js")), 0o444);
    assert_eq!(mode_of(&done.join("build.json")), 0o444);
    let mut top: Vec<String> =
        std::fs::read_dir(&done).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    top.sort();
    assert_eq!(top, ["build.json", "client"], "the output is at the top of builds/<key>/");
    let listed = control.ask(json!({"op": "listBuilds"})).await;
    assert_eq!(listed["names"], json!([key.as_str()]));

    // A second seal of the same build (an equal tree) drops the new one.
    control.ask(json!({"op": "makeBuildDir", "n": 2, "slot": 0})).await;
    let out = out_dir(&builds, 2);
    write_build_json(&out, &inputs);
    std::fs::create_dir(out.join("client")).unwrap();
    std::fs::write(out.join("client/app.js"), "x").unwrap();
    assert_eq!(control.ask(json!({"op": "sealBuild", "n": 2, "maxMb": 2048})).await["key"], key.as_str());
    assert!(!builds.join("tmp-2").exists());

    // A link, a hard-linked file, a `build.json` over 1 MiB, an output that is a link: refused, nothing renamed.
    let cases: [(u32, &str); 4] = [(3, "bad_path"), (4, "bad_path"), (5, "bad_name"), (7, "bad_path")];
    for (n, want) in cases {
        control.ask(json!({"op": "makeBuildDir", "n": n, "slot": 0})).await;
        let tmp = builds.join(format!("tmp-{n}"));
        let dir = tmp.join(BUILD_OUT);
        if n == 7 {
            let real = running.root.join("orgs/real-out");
            std::fs::create_dir_all(&real).unwrap();
            write_build_json(&real, &json!({"n": n}));
            std::os::unix::fs::symlink(&real, &dir).unwrap();
        } else {
            out_dir(&builds, n);
            write_build_json(&dir, &json!({"n": n}));
        }
        match n {
            3 => std::os::unix::fs::symlink("/etc/hostname", dir.join("link")).unwrap(),
            4 => std::fs::hard_link(dir.join("build.json"), dir.join("twice")).unwrap(),
            5 => std::fs::write(dir.join("build.json"), vec![b' '; (1 << 20) + 1]).unwrap(),
            _ => {}
        }
        assert_eq!(code(&control.ask(json!({"op": "sealBuild", "n": n, "maxMb": 2048})).await), want, "tmp-{n}");
        assert!(dir.symlink_metadata().is_ok(), "tmp-{n}/out stays: nothing is renamed");
        assert_eq!(mode_of(&tmp), 0o700, "tmp-{n} is of the owner of the seal before its output is read");
        if n == 5 {
            assert_eq!(mode_of(&dir.join("build.json")), 0o444, "tmp-{n}/out was locked before build.json was read (fix 4)");
        }
    }
    let names: BTreeSet<String> =
        std::fs::read_dir(&builds).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    let left = [key.as_str().to_string(), "tmp-3".into(), "tmp-4".into(), "tmp-5".into(), "tmp-7".into()];
    assert_eq!(names, left.into_iter().collect());

    // Fix 4: while a child of the slot of `MakeBuildDir` lives, the seal is `busy`; after its exit it seals (the twin).
    control.ask(json!({"op": "makeBuildDir", "n": 6, "slot": 2})).await;
    write_build_json(&out_dir(&builds, 6), &json!({"n": 6}));
    std::fs::create_dir_all(running.root.join("orgs/a/tmp")).unwrap();
    std::fs::create_dir_all(running.root.join("orgs/a/data")).unwrap();
    let mut job = build_form("a", Some(2));
    if let SpawnForm::Build { n, .. } = &mut job {
        *n = 6;
    }
    let (mut job_conn, spawned) = running.spawn(session, &job).await;
    assert_eq!(spawned["answer"], "spawned", "{spawned}");
    // Fix round 2, N1: a second `MakeBuildDir` of the same `n` cannot change the slot that the seal checks.
    assert_eq!(code(&control.ask(json!({"op": "makeBuildDir", "n": 6, "slot": 5})).await), "busy");
    assert_eq!(code(&control.ask(json!({"op": "sealBuild", "n": 6, "maxMb": 2048})).await), "busy");
    let job_child = spawned["child"].as_u64().unwrap();
    assert_eq!(control.ask(json!({"op": "signal", "child": job_child, "sig": "kill"})).await["answer"], "done");
    job_conn.until_exit().await;
    running.exited(u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap()).await;
    assert_eq!(control.ask(json!({"op": "sealBuild", "n": 6, "maxMb": 2048})).await["answer"], "sealed");

    // DeleteBuild of a tmp directory and of a sealed (read-only) build.
    assert_eq!(control.ask(json!({"op": "deleteBuild", "name": "tmp-3"})).await["answer"], "done");
    assert_eq!(control.ask(json!({"op": "deleteBuild", "name": key.as_str()})).await["answer"], "done");
    assert!(!builds.join("tmp-3").exists() && !done.exists());
    assert_eq!(code(&control.ask(json!({"op": "deleteBuild", "name": "../x"})).await), "refused", "a name that is not a build name");
}

/// Fix round 2, N2: the slot of a build is busy for the whole seal; after the seal it is free (the twin).
#[tokio::test]
async fn h12_the_slot_of_a_build_is_busy_during_its_seal() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let seam = Arc::clone(&gate);
    let mut running = Running::start(Some("exec sleep 300"), move |config, _| config.with_seal_gate(seam)).await;
    running.org_dirs("a");
    let (mut control, session) = running.session().await;
    assert_eq!(control.ask(json!({"op": "makeBuildDir", "n": 7, "slot": 3})).await["answer"], "done");
    write_build_json(&out_dir(&running.root.join("builds"), 7), &json!({"n": 7}));
    control.send(&json!({"op": "sealBuild", "n": 7, "maxMb": 2048})).await;
    running.event(|event| *event == RunEvent::SealWaits { n: 7 }).await;
    assert_eq!(code(&running.spawn(session, &build_form("a", Some(3))).await.1), "busy", "a job on the slot during the seal");
    gate.add_permits(1);
    assert_eq!(control.recv().await["answer"], "sealed");
    let (_conn, spawned) = running.spawn(session, &build_form("a", Some(3))).await;
    assert_eq!(spawned["answer"], "spawned", "the slot is free after the seal: {spawned}");
}

/// Fix round 2, N3: a cgroup that never becomes empty. After `CLEAR_BOUND` on the test clock the exit goes out, the
/// next `Hello` is answered, and the slot stays quarantined (`busy`); once the cgroup is empty the slot is free (the
/// twin).
#[tokio::test]
async fn h7_a_child_that_never_ends_quarantines_its_slot() {
    let CgroupChild { mut running, _cgroups, cgroup, control, conn: mut child_conn, spawned, session: first } =
        cgroup_child("exit 0", "1").await;
    let pid = u32::try_from(spawned["pid"].as_u64().unwrap()).unwrap();
    running.event(|event| *event == RunEvent::GroupLives { pid }).await;
    running.clock.advance(ferrobase_router::child::CLEAR_BOUND);
    running.event(|event| *event == RunEvent::Quarantined { pid }).await;
    let (_, exit) = child_conn.until_exit().await;
    assert_eq!(exit["code"], 0, "the exit goes to the router after the bound");
    // The helper ends the session when it reads the close of its connection: a `Hello` before that is `busy`.
    drop(control);
    running.session_ended(first).await;
    let (_next, session) = running.session().await;
    assert_eq!(code(&running.spawn(session, &limited_build()).await.1), "busy", "a quarantined slot is not given again");
    std::fs::write(cgroup.join("cgroup.events"), "populated 0\nfrozen 0\n").unwrap();
    running.clock.advance(ferrobase_router::child::QUARANTINE_RECHECK);
    running.event(|event| *event == RunEvent::Freed { pid }).await;
    let (conn, again) = running.spawn(session, &limited_build()).await;
    assert_eq!(again["answer"], "spawned", "the twin: the slot is free once the cgroup is empty: {again}");
    drop(conn);
}

/// Fix round 2, N4: a start that fails after the process started (each injected fault) keeps the slot busy until the
/// child and its cgroup are empty; then the slot is free again (the twin: the next spawn gets the fault, not `busy`).
#[tokio::test]
async fn h7_a_failed_start_keeps_its_slot_until_the_child_is_gone() {
    for fault in [StartFault::CgroupProcs, StartFault::Pipes] {
        let cgroups = private_dir();
        let cgroup_root = cgroups.path().to_path_buf();
        let mut running =
            Running::start(Some("exec sleep 300"), |config, _| config.with_cgroup_root(&cgroup_root).with_start_fault(fault)).await;
        running.org_dirs("a");
        let (_control, session) = running.session().await;
        assert_eq!(code(&running.spawn(session, &limited_build()).await.1), "io", "{fault:?}");
        // No `cgroup.events` yet: the check finds no proof that the cgroup is empty.
        let pid = match running.event(|event| matches!(event, RunEvent::GroupLives { .. })).await {
            RunEvent::GroupLives { pid } => pid,
            other => panic!("{other:?}"),
        };
        assert_eq!(code(&running.spawn(session, &limited_build()).await.1), "busy", "{fault:?}: the slot is held");
        let made: Vec<PathBuf> = std::fs::read_dir(&cgroup_root).unwrap().map(|entry| entry.unwrap().path()).collect();
        for cgroup in &made {
            std::fs::write(cgroup.join("cgroup.events"), "populated 0\nfrozen 0\n").unwrap();
        }
        running.clock.advance(ferrobase_router::child::GROUP_RECHECK);
        running.exited(pid).await;
        assert_eq!(code(&running.spawn(session, &limited_build()).await.1), "io", "{fault:?}: the slot is free again");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// H13 log.

#[tokio::test]
async fn h13_the_log_holds_no_value() {
    let capture = ferrobase_testlog::Capturing::start();
    let running = Running::start(Some("echo marker-line-13\nexit 0"), |config, _| config).await;
    running.org_dirs("a");
    running.shard_dirs(SHARD);
    let (mut control, session) = running.session().await;
    let mut package = package_form("a", Some(0));
    if let SpawnForm::Package { env, .. } = &mut package {
        env.insert("FERROBASE_MARK".into(), Hidden("marker-env-13".into()));
    }
    let (mut conn, answer) = running.spawn(session, &package).await;
    assert_eq!(answer["answer"], "spawned", "{answer}");
    let (frames, _) = conn.until_exit().await;
    assert_eq!(frames[0]["text"], "marker-line-13", "the line reached the router");
    let mut build = build_form("a", Some(1));
    if let SpawnForm::Build { set, .. } = &mut build {
        set.insert("files.maxUploadMb".into(), "marker-set-13".into());
    }
    let (mut conn, answer) = running.spawn(session, &build).await;
    assert_eq!(answer["answer"], "spawned", "{answer}");
    conn.until_exit().await;
    let shard = SpawnForm::Shard {
        name: SHARD.into(),
        generation: 7,
        slot: Some(2),
        set: BTreeMap::new(),
        sentry_dsn: Some(Hidden("https://marker-dsn-13@sentry.example/1".into())),
        limits: None,
        binary: None,
    };
    let (mut conn, answer) = running.spawn(session, &shard).await;
    assert_eq!(answer["answer"], "spawned", "{answer}");
    conn.until_exit().await;
    control.ask(json!({"op": "makeBuildDir", "n": 9, "slot": 0})).await;
    write_build_json(&out_dir(&running.root.join("builds"), 9), &json!({"note": "marker-build-13"}));
    assert_eq!(control.ask(json!({"op": "sealBuild", "n": 9, "maxMb": 2048})).await["answer"], "sealed");

    // Five refusals.
    let mut bad_env = package_form("a", Some(3));
    if let SpawnForm::Package { env, .. } = &mut bad_env {
        env.insert("PATH".into(), Hidden("marker-env-bad-13".into()));
    }
    assert_eq!(code(&running.spawn(session, &bad_env).await.1), "bad_name");
    let mut bad_spec = package_form("a", Some(3));
    if let SpawnForm::Package { specs, .. } = &mut bad_spec {
        *specs = vec!["-marker-spec".into()];
    }
    assert_eq!(code(&running.spawn(session, &bad_spec).await.1), "bad_name");
    assert_eq!(code(&running.spawn(session, &build_form("a", Some(99))).await.1), "bad_uid");
    assert_eq!(code(&control.ask(json!({"op": "signal", "child": 999, "sig": "term"})).await), "not_owned");
    assert_eq!(code(&control.ask(json!({"op": "give", "target": {"org": "Bad"}, "to": "router"})).await), "bad_name");
    // Item 9 of the security review: the text of a name that failed its check is not logged.
    let long = format!("marker-NAME-13-{}", "x".repeat(200));
    assert_eq!(code(&control.ask(json!({"op": "give", "target": {"org": long}, "to": "router"})).await), "bad_name");
    assert_eq!(helper::logged_name("shard-0123456789ab-1"), "shard-0123456789ab-1", "the twin: a checked name is logged");
    assert_eq!(helper::logged_name(&"a".repeat(97)), "<unchecked>");

    // The Debug text of a form hides its env values and its DSN.
    let debug = format!("{package:?} {shard:?}");
    assert!(!debug.contains("marker-env") && !debug.contains("marker-dsn"), "{debug}");

    let text: String = capture.all().iter().map(|event| format!("{event:?}\n")).collect();
    for name in ["spawn", "sealBuild", "makeBuildDir", "signal", "give", "bad_name", "bad_uid", "not_owned"] {
        assert!(text.contains(name), "the log names {name}");
    }
    for marker in ["marker-env", "marker-set", "marker-dsn", "marker-line", "marker-build", "marker-NAME"] {
        assert!(!text.contains(marker), "the log holds {marker}");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// H14 reap.

/// A root with `run/` (0711) and the generation directory `run/<SHARD>/<generation>/` (0700).
fn root_with_run(parent: &Path, generation: u64) -> PathBuf {
    let root = parent.join("root");
    std::fs::create_dir_all(root.join("run").join(SHARD).join(generation.to_string())).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o711)).unwrap();
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o711)).unwrap();
    std::fs::set_permissions(root.join("run").join(SHARD), std::fs::Permissions::from_mode(0o711)).unwrap();
    std::fs::set_permissions(root.join("run").join(SHARD).join(generation.to_string()), std::fs::Permissions::from_mode(0o700)).unwrap();
    root
}

/// A group of the test that is not its effective group (`id -G`): the test needs one.
fn other_own_group() -> u32 {
    let output = std::process::Command::new("id").arg("-G").output().unwrap();
    assert!(output.status.success(), "id -G: {}", output.status);
    let gid = own_ids().1;
    let groups = String::from_utf8(output.stdout).unwrap();
    groups
        .split_whitespace()
        .map(|group| group.parse::<u32>().unwrap())
        .find(|&group| group != gid)
        .unwrap_or_else(|| panic!("the test needs a second group of its user; id -G gives {groups}"))
}

/// A directory made below another directory takes the group of that directory on macOS (`/private/tmp` is of the
/// group `wheel`), and on Linux below a set-group-id directory; the helper refuses a top directory of 0711 whose group
/// is not its own. The temporary directory of a test has the test's own group, so that the top directories that a
/// test makes before the start of the helper have it too. Here the parent has another group and the set-group-id bit
/// (the form of macOS on Linux), and a root with `run/` made by the test starts the helper.
#[tokio::test]
async fn h15_a_test_directory_below_a_parent_of_another_group_has_the_own_group() {
    let (_, gid) = own_ids();
    let base = private_dir();
    let other = base.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::os::unix::fs::chown(&other, None, Some(other_own_group())).unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o2700)).unwrap();
    let parent = private_dir_in(&other);
    let meta = std::fs::metadata(parent.path()).unwrap();
    assert_eq!((meta.gid(), meta.mode() & 0o7777), (gid, 0o700), "the test directory has the own group and the mode 0700");
    let root = root_with_run(parent.path(), 4);
    assert_eq!(std::fs::metadata(root.join("run")).unwrap().gid(), gid, "the directories below it have the own group");
    let running = Running::start_in(parent, Some("exit 0"), |config, _| config).await;
    let mut conn = running.connect().await;
    assert_eq!(conn.ask(json!({"op": "hello"})).await["answer"], "hello");
}

/// Writes the pid file of `generation`.
fn write_pid(root: &Path, generation: u64, pid: u32) {
    std::fs::write(root.join("run").join(SHARD).join(format!("{generation}.pid")), pid.to_string()).unwrap();
}

#[tokio::test]
async fn h14_reap_kills_a_leftover_shard_whose_socket_answers_with_its_pid() {
    let parent = private_dir();
    let root = root_with_run(parent.path(), 5);
    let (mut shard, pid) = real_shard(&root.join("run").join(SHARD).join("5")).await;
    write_pid(&root, 5, pid);
    let running = Running::start_in(parent, Some("exit 0"), |config, _| config).await;
    let status = tokio::time::timeout(HANG_GUARD, shard.wait()).await.expect("the shard ended").unwrap();
    use std::os::unix::process::ExitStatusExt as _;
    assert_eq!(status.signal(), Some(9), "the reap at the start of the helper killed it");
    let mut conn = running.connect().await;
    let hello = conn.ask(json!({"op": "hello"})).await;
    assert_eq!(hello["reaped"], json!([pid]), "its pid is in the reaped field of the next Hello");
    assert!(!root.join("run").join(SHARD).join("5").exists() && !root.join("run").join(SHARD).join("5.pid").exists());
}

#[tokio::test]
async fn h14_reap_kills_nothing_for_a_pid_file_of_another_process() {
    let parent = private_dir();
    let root = root_with_run(parent.path(), 6);
    let (mut shard, _) = real_shard(&root.join("run").join(SHARD).join("6")).await;
    let mut other = tokio::process::Command::new("/bin/sh")
        .args(["-c", "read line"])
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    write_pid(&root, 6, other.id().unwrap());
    let running = Running::start_in(parent, Some("exit 0"), |config, _| config).await;
    let mut conn = running.connect().await;
    let hello = conn.ask(json!({"op": "hello"})).await;
    assert_eq!(hello["reaped"], json!([]), "the peer pid differs: nothing is killed");
    assert!(shard.try_wait().unwrap().is_none(), "the shard lives");
    assert!(other.try_wait().unwrap().is_none(), "the process of the pid file lives");
    shard.kill().await.unwrap();
    other.kill().await.unwrap();
}

/// Fix 1 of the security review: `config.sock` is a link to the socket of another process (here a real shard whose
/// sockets are outside `run/`); the pid file names that process. The reap does not follow the link and kills nothing
/// (the twin: `h14_reap_kills_a_leftover_shard_whose_socket_answers_with_its_pid`).
#[tokio::test]
async fn h14_reap_kills_nothing_through_a_link_to_another_socket() {
    let parent = private_dir();
    let root = root_with_run(parent.path(), 8);
    let elsewhere = parent.path().join("daemon");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (mut daemon, pid) = real_shard(&elsewhere).await;
    std::os::unix::fs::symlink(elsewhere.join("config.sock"), root.join("run").join(SHARD).join("8").join("config.sock")).unwrap();
    write_pid(&root, 8, pid);
    let running = Running::start_in(parent, Some("exit 0"), |config, _| config).await;
    let mut conn = running.connect().await;
    let hello = conn.ask(json!({"op": "hello"})).await;
    assert_eq!(hello["reaped"], json!([]), "a link is not followed: nothing is killed");
    assert!(daemon.try_wait().unwrap().is_none(), "the process behind the link lives");
    daemon.kill().await.unwrap();
}

#[test]
fn h14_only_a_uid_of_the_range_may_be_killed() {
    let ids = helper_ids(100_000, 10);
    assert!(ids.may_run_child(100_000) && ids.may_run_child(100_009), "the twin: a uid of the range");
    for uid in [0, 5000, 5001, 99_999, 100_010] {
        assert!(!ids.may_run_child(uid), "{uid}: root, the router and others are never killed");
    }
    let direct = direct_ids();
    assert!(direct.may_run_child(5000), "Direct mode: the own uid");
    assert!(!direct.may_run_child(0));
}

#[tokio::test]
async fn h14_the_same_reap_in_direct_mode() {
    let parent = private_dir();
    let root = root_with_run(parent.path(), 5);
    let (mut shard, pid) = real_shard(&root.join("run").join(SHARD).join("5")).await;
    write_pid(&root, 5, pid);
    let direct = Privileged::Direct(Direct::with(&root, Path::new("/usr/local/bin/ferrobase"), None, Arc::new(TestClock::at(0))).unwrap());
    assert_eq!(direct.reap().await.unwrap(), vec![pid]);
    let status = tokio::time::timeout(HANG_GUARD, shard.wait()).await.expect("the shard ended").unwrap();
    use std::os::unix::process::ExitStatusExt as _;
    assert_eq!(status.signal(), Some(9));
}

// ---------------------------------------------------------------------------------------------------------------------
// H15 start.

/// A view of a system where each start check passes, with changes for each case.
#[derive(Clone)]
struct FakeSystem {
    linux: bool,
    euid: u32,
    passwd: BTreeSet<u32>,
    hardlinks: String,
    files: BTreeMap<PathBuf, FileFacts>,
    subtree: String,
    members: Vec<String>,
    no_exec: bool,
}

impl FakeSystem {
    /// The system of [`good_flags`].
    fn good() -> FakeSystem {
        let dir = |mode| FileFacts { uid: 0, mode, kind: FileKind::Dir };
        let mut files = BTreeMap::new();
        files.insert(PathBuf::from("/"), dir(0o755));
        files.insert(PathBuf::from("/srv"), dir(0o755));
        files.insert(PathBuf::from("/srv/router"), dir(0o711));
        files.insert(PathBuf::from("/usr"), dir(0o755));
        files.insert(PathBuf::from("/usr/local"), dir(0o755));
        files.insert(PathBuf::from("/usr/local/bin"), dir(0o755));
        files.insert(PathBuf::from("/usr/local/bin/ferrobase"), FileFacts { uid: 0, mode: 0o755, kind: FileKind::File });
        files.insert(PathBuf::from("/sys/fs/cgroup/router"), dir(0o755));
        FakeSystem {
            linux: true,
            euid: 0,
            passwd: BTreeSet::new(),
            hardlinks: "1\n".into(),
            files,
            subtree: "cpu memory pids io\n".into(),
            members: vec![],
            no_exec: false,
        }
    }
}

impl HelperSystem for FakeSystem {
    fn euid(&self) -> u32 {
        self.euid
    }
    fn is_linux(&self) -> bool {
        self.linux
    }
    fn has_passwd_entry(&self, uid: u32) -> std::io::Result<bool> {
        Ok(self.passwd.contains(&uid))
    }
    fn protected_hardlinks(&self) -> std::io::Result<String> {
        Ok(self.hardlinks.clone())
    }
    fn facts(&self, path: &Path) -> std::io::Result<Option<FileFacts>> {
        Ok(self.files.get(path).copied())
    }
    fn read_text(&self, path: &Path) -> std::io::Result<String> {
        assert_eq!(path, Path::new("/sys/fs/cgroup/router/cgroup.subtree_control"));
        Ok(self.subtree.clone())
    }
    fn group_members(&self, _gid: u32) -> std::io::Result<Option<Vec<String>>> {
        Ok(Some(self.members.clone()))
    }
    fn no_exec(&self, path: &Path) -> std::io::Result<bool> {
        assert_eq!(path, Path::new("/usr/local/bin/ferrobase"), "the check reads the mount of the binary");
        Ok(self.no_exec)
    }
}

/// The flags whose checks pass on [`FakeSystem::good`].
fn good_flags() -> HelperFlags {
    HelperFlags {
        root: PathBuf::from("/srv/router"),
        router_uid: 5000,
        router_gid: 5001,
        uid_base: 100_000,
        uid_range: 20,
        ferrobase_bin: PathBuf::from("/usr/local/bin/ferrobase"),
        cgroup_root: Some(PathBuf::from("/sys/fs/cgroup/router")),
    }
}

#[test]
fn h15_the_start_checks_of_the_helper() {
    assert_eq!(start_checks(&good_flags(), &FakeSystem::good()), Ok(()), "the twin of each case");
    type Case = (&'static str, fn(&mut HelperFlags, &mut FakeSystem));
    let cases: Vec<Case> = vec![
        ("Linux only", |_, system| system.linux = false),
        ("runs as root", |_, system| system.euid = 1000),
        ("--router-uid is 0", |flags, _| flags.router_uid = 0),
        ("--router-gid is 0", |flags, _| flags.router_gid = 0),
        ("--uid-base is 0", |flags, _| flags.uid_base = 0),
        ("reaches the largest uid", |flags, _| flags.uid_base = u32::MAX - 5),
        // A4: the range is at most 65536 uids (a walk of the passwd lookups and the connection count stay small).
        ("more than 65536 uids", |flags, _| flags.uid_range = 65_537),
        ("holds --router-uid", |flags, _| flags.router_uid = 100_005),
        ("holds --router-gid", |flags, _| flags.router_gid = 100_019),
        ("has a passwd entry", |_, system| {
            system.passwd.insert(100_019);
        }),
        ("protected_hardlinks is 0", |_, system| system.hardlinks = "0\n".into()),
        ("the mode 0711", |_, system| {
            system.files.insert(PathBuf::from("/srv/router"), FileFacts { uid: 0, mode: 0o755, kind: FileKind::Dir });
        }),
        ("not to root", |_, system| {
            system.files.insert(PathBuf::from("/srv/router"), FileFacts { uid: 5000, mode: 0o711, kind: FileKind::Dir });
        }),
        ("is not a directory", |_, system| {
            system.files.insert(PathBuf::from("/srv/router"), FileFacts { uid: 0, mode: 0o777, kind: FileKind::Link });
        }),
        ("group or others can write", |_, system| {
            system.files.remove(Path::new("/srv/router"));
            system.files.insert(PathBuf::from("/srv"), FileFacts { uid: 0, mode: 0o777, kind: FileKind::Dir });
        }),
        ("/srv has the mode 0777: group or others can write", |_, system| {
            // Item 5 of the security review: the parent of a root that exists is checked too.
            system.files.insert(PathBuf::from("/srv"), FileFacts { uid: 0, mode: 0o777, kind: FileKind::Dir });
        }),
        ("/usr/local/bin/ferrobase belongs", |_, system| {
            system.files.insert(PathBuf::from("/usr/local/bin/ferrobase"), FileFacts { uid: 5000, mode: 0o755, kind: FileKind::File });
        }),
        ("/usr/local/bin/ferrobase has the mode", |_, system| {
            system.files.insert(PathBuf::from("/usr/local/bin/ferrobase"), FileFacts { uid: 0, mode: 0o775, kind: FileKind::File });
        }),
        ("/usr/local/bin belongs", |_, system| {
            system.files.insert(PathBuf::from("/usr/local/bin"), FileFacts { uid: 5000, mode: 0o755, kind: FileKind::Dir });
        }),
        ("/usr/local has the mode", |_, system| {
            system.files.insert(PathBuf::from("/usr/local"), FileFacts { uid: 0, mode: 0o757, kind: FileKind::Dir });
        }),
        ("not an absolute path", |flags, _| flags.ferrobase_bin = PathBuf::from("bin/ferrobase")),
        // The root-run fix: a binary on a `noexec` mount (`/run` on many hosts) cannot start; the start says so, and
        // no spawn fails later with a bare `io`.
        ("/usr/local/bin/ferrobase is on a mount with noexec", |_, system| system.no_exec = true),
        ("does not hold cpu", |_, system| system.subtree = "memory pids\n".into()),
        // A5: the cgroup root is of root, and group and others cannot write it (the rule of the root).
        ("/sys/fs/cgroup/router belongs to the uid 5000", |_, system| {
            system.files.insert(PathBuf::from("/sys/fs/cgroup/router"), FileFacts { uid: 5000, mode: 0o755, kind: FileKind::Dir });
        }),
        ("/sys/fs/cgroup/router has the mode 0775", |_, system| {
            system.files.insert(PathBuf::from("/sys/fs/cgroup/router"), FileFacts { uid: 0, mode: 0o775, kind: FileKind::Dir });
        }),
        ("/sys/fs/cgroup/router has the mode 0757", |_, system| {
            system.files.insert(PathBuf::from("/sys/fs/cgroup/router"), FileFacts { uid: 0, mode: 0o757, kind: FileKind::Dir });
        }),
        ("--cgroup-root is required", |flags, _| flags.cgroup_root = None),
        ("lists members", |_, system| system.members = vec!["eve".into()]),
    ];
    for (want, change) in cases {
        let (mut flags, mut system) = (good_flags(), FakeSystem::good());
        change(&mut flags, &mut system);
        let error = start_checks(&flags, &system).expect_err(want).to_string();
        assert!(error.contains(want), "{want}: {error}");
    }
    // A4, the twin: a range of exactly 65536 uids passes.
    let mut flags = good_flags();
    flags.uid_range = 65_536;
    assert_eq!(start_checks(&flags, &FakeSystem::good()), Ok(()), "65536 uids pass");
    // An absent root whose parent is of root and not writable by others passes (the helper makes it).
    let mut system = FakeSystem::good();
    system.files.remove(Path::new("/srv/router"));
    assert_eq!(start_checks(&good_flags(), &system), Ok(()));
}

/// A6: an existing directory of the top of the root whose mode gives its group an access (0711) must have the group of
/// ruling 3; with a mode that gives the group nothing (0700) another group passes. The twins: the right group passes,
/// and another owner or mode is refused as before.
#[test]
fn h15_an_existing_top_directory_has_its_group_when_the_group_has_access() {
    let want = TopDir { uid: 5000, gid: 5001, mode: 0o711 };
    assert!(top_dir_ok(want, want), "the twin: the right owner, group and mode");
    assert!(!top_dir_ok(TopDir { gid: 6000, ..want }, want), "another group of a 0711 directory");
    assert!(!top_dir_ok(TopDir { uid: 6000, ..want }, want), "another owner");
    assert!(!top_dir_ok(TopDir { mode: 0o755, ..want }, want), "another mode");
    let private = TopDir { uid: 5000, gid: 5001, mode: 0o700 };
    assert!(top_dir_ok(TopDir { gid: 6000, ..private }, private), "the group of a 0700 directory has no access");
}

/// H15 (re-review M3): the start of the helper (`prepare_root`, in the own-ids mode of a test) refuses an existing
/// top directory of mode 0711 whose group is not the group that it wants. The test needs no other group on the host:
/// the top directories have the test's own gid, and the config wants another gid (`with_own_gid`). The first top
/// directory, `helper/` (0711), is refused, and the error names both groups. The twin: with the test's own gid the
/// start serves.
#[tokio::test]
async fn h15_the_start_refuses_a_top_directory_of_another_group() {
    let (uid, gid) = own_ids();
    let parent = private_dir();
    let root = parent.path().join("root");
    for (name, mode) in [("helper", 0o711), ("builds", 0o711), ("control", 0o700), ("orgs", 0o711), ("run", 0o711), ("shards", 0o711)] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
    }
    let bin = fake_bin(parent.path(), "ferrobase", "exit 0");
    let wanted = gid.wrapping_add(1);
    let config = HelperConfig::for_test(&root, &bin).with_own_gid(wanted);
    let mut events = config.events();
    let mut start = ferrobase_spawn::spawn(helper::serve(config, Arc::new(TestClock::at(0))));
    let served = tokio::time::timeout(HANG_GUARD, async {
        tokio::select! {
            ended = &mut start => ended.unwrap(),
            () = async {
                // A start that ends drops the sender: then only its end is left to wait for.
                while let Ok(event) = events.recv().await {
                    if event == RunEvent::Serving {
                        return;
                    }
                }
                std::future::pending::<()>().await;
            } => {
                start.abort();
                panic!("the start served with a top directory of another group");
            }
        }
    })
    .await
    .expect("the start ended");
    let error = served.expect_err("the start refuses helper/ of another group").to_string();
    assert!(error.contains("helper is not a directory"), "{error}");
    assert!(error.contains(&format!("the group {wanted}")) && error.contains(&format!("found the uid {uid}, the group {gid}")), "{error}");

    let config = HelperConfig::for_test(&root, &bin);
    let mut events = config.events();
    let task = ferrobase_spawn::spawn(helper::serve(config, Arc::new(TestClock::at(0))));
    tokio::time::timeout(HANG_GUARD, async { while events.recv().await.unwrap() != RunEvent::Serving {} })
        .await
        .expect("the twin: the start serves with the test's own gid");
    task.abort();
}

/// The six `Hello` fields of a helper of a test with the binary `bin`.
fn test_fields(bin: &Path) -> HelloFields {
    let (uid, gid) = own_ids();
    HelloFields {
        uid_base: 3_999_100,
        uid_range: 8,
        router_uid: uid,
        router_gid: gid,
        binary_sha256: sha256_file(bin).unwrap(),
        cgroup_root: None,
    }
}

#[tokio::test]
async fn h15_the_router_checks_the_helper() {
    let mut running = Running::start(Some("exit 0"), |config, _| config).await;
    let (uid, _) = own_ids();
    let want = test_fields(&running.bin);
    let own = Expect { dir_uid: uid, peer_uid: uid };

    // A peer that is not root, and a `helper/` that is not of root: no start.
    let not_root = HelperClient::connect_as(&running.root, &want, Expect { dir_uid: uid, peer_uid: 0 }).await.unwrap_err();
    assert_eq!(not_root, PrivError::PeerNotRoot(uid));
    assert!(matches!(HelperClient::connect(&running.root, &want).await, Err(PrivError::HelperDir(_))));

    // One field that differs: no start (one case for each field).
    type Change = (&'static str, fn(&mut HelloFields));
    let changes: [Change; 6] = [
        ("uidBase", |fields| fields.uid_base += 1),
        ("uidRange", |fields| fields.uid_range += 1),
        ("routerUid", |fields| fields.router_uid += 1),
        ("routerGid", |fields| fields.router_gid += 1),
        ("binarySha256", |fields| fields.binary_sha256 = "0".repeat(64)),
        ("cgroupRoot", |fields| fields.cgroup_root = Some("/sys/fs/cgroup/x".into())),
    ];
    for (field, change) in changes {
        let mut other = want.clone();
        change(&mut other);
        assert_eq!(hello_mismatch(&other, &want), Some(field));
        let error = HelperClient::connect_as(&running.root, &other, own).await.unwrap_err();
        assert_eq!(error, PrivError::HelloMismatch(field));
        running.event(|event| matches!(event, RunEvent::SessionEnded { .. })).await;
    }
    // The twin: all six equal.
    assert_eq!(hello_mismatch(&want, &want), None);
    let client = HelperClient::connect_as(&running.root, &want, own).await.unwrap();
    assert!(client.session() > 0);
}

#[test]
fn h15_the_helper_has_no_flag_for_the_test_mode() {
    use clap::Args as _;
    let command = HelperArgs::augment_args(clap::Command::new("helper"));
    let flags: BTreeSet<String> = command.get_arguments().filter_map(|arg| arg.get_long().map(str::to_string)).collect();
    let want: BTreeSet<String> =
        ["router-uid", "router-gid", "uid-base", "uid-range", "ferrobase-bin", "cgroup-root"].into_iter().map(str::to_string).collect();
    assert_eq!(flags, want, "the root is the global --root of the binary");
}

// ---------------------------------------------------------------------------------------------------------------------
// H16 one interface.

/// The lines and the end of a child handle.
async fn collect(mut handle: ChildHandle) -> (Vec<ChildLine>, ChildExit) {
    let mut lines = Vec::new();
    tokio::time::timeout(HANG_GUARD, async {
        while let Some(line) = handle.lines.recv().await {
            lines.push(line);
        }
    })
    .await
    .expect("the lines end");
    let exit = tokio::time::timeout(HANG_GUARD, handle.exit).await.expect("the exit").unwrap();
    (lines, exit)
}

#[tokio::test]
async fn h16_one_interface() {
    let script = "echo one\necho two\nexit 3";
    let running = Running::start(Some(script), |config, _| config).await;
    let (uid, gid) = own_ids();
    let client = HelperClient::connect_as(&running.root, &test_fields(&running.bin), Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
    let helper = Privileged::Helper(client);

    // A `Direct` root with the same tree.
    let parent = private_dir();
    let direct_root = parent.path().join("root");
    for root in [&running.root, &direct_root] {
        std::fs::create_dir_all(root.join("orgs/a/data/sub")).unwrap();
        std::fs::create_dir_all(root.join("orgs/a/tmp")).unwrap();
        std::fs::write(root.join("orgs/a/data/sub/x"), "x").unwrap();
        std::os::unix::fs::symlink("x", root.join("orgs/a/data/sub/y")).unwrap();
    }
    std::fs::create_dir(direct_root.join("builds")).unwrap();
    std::fs::set_permissions(&direct_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let direct = Privileged::Direct(Direct::with(&direct_root, &running.bin, None, Arc::new(running.clock.clone())).unwrap());

    let target = GiveTarget::Org("a".into());
    let from_helper = helper.give(target.clone(), Owner::Router).await.unwrap();
    let from_direct = direct.give(target, Owner::Router).await.unwrap();
    assert_eq!(from_helper, from_direct, "the same GivePlan for one tree");
    assert_eq!((from_helper.uid, from_helper.gid, from_helper.entries), (uid, gid, 5));

    // The same ChildSpec for one form, the uid apart.
    let form = build_form("a", Some(1));
    let layout = Layout { root: running.root.clone(), ferrobase_bin: running.bin.clone(), has_cgroup: false };
    let mut helper_spec = child_spec(&form, &layout, &helper_ids(100_000, 10)).unwrap();
    let direct_spec = child_spec(&form, &layout, &direct_ids()).unwrap();
    assert_eq!(helper_spec.uid, Some((100_001, 100_001)));
    helper_spec.uid = None;
    assert_eq!(helper_spec, direct_spec);

    // The same lines and end for one child.
    let from_helper = collect(helper.spawn(form.clone()).await.unwrap()).await;
    let from_direct = collect(direct.spawn(form).await.unwrap()).await;
    let want_lines = vec![
        ChildLine::Line { stream: Stream::Stdout, text: "one".into() },
        ChildLine::Line { stream: Stream::Stdout, text: "two".into() },
    ];
    assert_eq!(from_helper, (want_lines, ChildExit { code: Some(3), signal: None }));
    assert_eq!(from_helper, from_direct);
    assert_eq!(direct.list_builds().await.unwrap(), helper.list_builds().await.unwrap());
    assert_eq!(
        direct.signal(ferrobase_router::privileged::ChildId { epoch: 0, id: 77 }, Sig::Term).await,
        Err(PrivError::Code(Code::NotOwned))
    );
}

/// The root-run fix: an `io` refusal names its step and the error number of the system, through the helper and in
/// `Direct` mode, so a failed spawn explains itself. The binary has no exec bit: the start of the child fails with
/// EACCES. The cause holds no path.
#[tokio::test]
async fn an_io_refusal_names_its_step_and_errno() {
    use ferrobase_router::privileged::IoCause;
    let running = Running::start(Some("echo one"), |config, _| config).await;
    std::fs::set_permissions(&running.bin, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (uid, _) = own_ids();
    let client = HelperClient::connect_as(&running.root, &test_fields(&running.bin), Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
    let helper = Privileged::Helper(client);
    let parent = private_dir();
    let direct_root = parent.path().join("root");
    for root in [&running.root, &direct_root] {
        std::fs::create_dir_all(root.join("orgs/a/data")).unwrap();
        std::fs::create_dir_all(root.join("orgs/a/tmp")).unwrap();
    }
    std::fs::create_dir_all(direct_root.join("builds")).unwrap();
    std::fs::set_permissions(&direct_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let direct = Privileged::Direct(Direct::with(&direct_root, &running.bin, None, Arc::new(running.clock.clone())).unwrap());
    let want = PrivError::Io(IoCause { step: "spawn".into(), errno: Some(nix::libc::EACCES) });
    for (mode, privileged) in [("the helper", &helper), ("Direct", &direct)] {
        let error = privileged.spawn(build_form("a", Some(1))).await.map(|_| ()).expect_err(mode);
        assert_eq!(error, want, "{mode}");
        let text = error.to_string();
        assert!(text.contains("spawn") && text.contains("Permission denied"), "{mode}: {text}");
        assert!(!text.contains(&running.bin.display().to_string()), "{mode}: no path: {text}");
    }
}

/// R-9-UTC: a shard and a build child run with `TZ=UTC`, through the helper and in `Direct` mode: the `ferrobase` main
/// then skips its re-exec to UTC. The fake child prints its `TZ`.
#[tokio::test]
async fn tz_each_child_runs_on_utc() {
    let running = Running::start(Some("echo \"TZ=${TZ-unset}\""), |config, _| config).await;
    let (uid, _) = own_ids();
    let client = HelperClient::connect_as(&running.root, &test_fields(&running.bin), Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
    let helper = Privileged::Helper(client);
    let parent = private_dir();
    let direct_root = parent.path().join("root");
    for root in [&running.root, &direct_root] {
        std::fs::create_dir_all(root.join("orgs/a/data")).unwrap();
        std::fs::create_dir_all(root.join("orgs/a/tmp")).unwrap();
        for dir in ["home", "tmp"] {
            std::fs::create_dir_all(root.join("shards").join(SHARD).join(dir)).unwrap();
        }
        std::fs::create_dir_all(root.join("run").join(SHARD).join("7")).unwrap();
    }
    std::fs::create_dir_all(direct_root.join("builds")).unwrap();
    std::fs::set_permissions(&direct_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let direct = Privileged::Direct(Direct::with(&direct_root, &running.bin, None, Arc::new(running.clock.clone())).unwrap());
    let utc = vec![ChildLine::Line { stream: Stream::Stdout, text: "TZ=UTC".into() }];
    for form in [shard_form(SHARD, Some(2)), build_form("a", Some(1))] {
        let (lines, _) = collect(helper.spawn(form.clone()).await.unwrap()).await;
        assert_eq!(lines, utc, "the helper: {form:?}");
        let (lines, _) = collect(direct.spawn(form.clone()).await.unwrap()).await;
        assert_eq!(lines, utc, "Direct: {form:?}");
    }
}

/// K2 (Task 8 re-review): a reconnect between the `Spawn` and the use of its `Spawned` ends the session of the child.
/// The spawn gives `Lost`, not a handle of the old epoch. The twin: with no reconnect, the held spawn gives a handle of
/// the current epoch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn k2_a_reconnect_during_a_spawn_gives_lost() {
    let running = Running::start(Some("exec sleep 300"), |config, _| config).await;
    let (uid, _) = own_ids();
    let client = HelperClient::connect_as(&running.root, &test_fields(&running.bin), Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
    let privileged = Arc::new(Privileged::Helper(client));
    let Privileged::Helper(client) = &*privileged else { panic!("a helper client") };
    for slug in ["a", "b"] {
        std::fs::create_dir_all(running.root.join("orgs").join(slug).join("data")).unwrap();
        std::fs::create_dir_all(running.root.join("orgs").join(slug).join("tmp")).unwrap();
    }

    // The twin: the spawn waits at the gate, then goes on in the same session.
    let (reached_tx, mut reached) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    client.hold_next_spawn(reached_tx, Arc::clone(&gate));
    let spawning = {
        let privileged = Arc::clone(&privileged);
        ferrobase_spawn::spawn(async move { privileged.spawn(build_form("a", Some(1))).await })
    };
    tokio::time::timeout(HANG_GUARD, reached.recv()).await.expect("the spawn reached the gate");
    gate.add_permits(1);
    let handle = tokio::time::timeout(HANG_GUARD, spawning).await.expect("the spawn ended").unwrap().unwrap();
    assert_eq!(handle.epoch, client.epoch(), "no reconnect: a handle of the current session");
    drop(handle);

    // The reconnect while the spawn waits: `Lost`.
    let (reached_tx, mut reached) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    client.hold_next_spawn(reached_tx, Arc::clone(&gate));
    let spawning = {
        let privileged = Arc::clone(&privileged);
        ferrobase_spawn::spawn(async move { privileged.spawn(build_form("b", Some(2))).await })
    };
    tokio::time::timeout(HANG_GUARD, reached.recv()).await.expect("the spawn reached the gate");
    tokio::time::timeout(HANG_GUARD, client.reconnect()).await.expect("the reconnect ended").unwrap();
    gate.add_permits(1);
    let spawned = tokio::time::timeout(HANG_GUARD, spawning).await.expect("the spawn ended").unwrap();
    assert!(matches!(spawned, Err(PrivError::Lost(_))), "a spawn of the old session gives Lost: {:?}", spawned.map(|handle| handle.pid));
}

/// K2b (fix round 2, minor 7): a helper that never closes the old control connection does not hold a reconnect: the
/// drain of the old connection waits at most `HELPER_WAIT` on the client's timer, and then the `Hello` goes out. Here
/// the fake helper answers that `Hello` with `busy`, which the caller's back-off then takes.
///
/// A note for other tests: a test that moves the client's `TestClock` by `HELPER_WAIT` (30 s) or more while a
/// reconnect drains the old connection fires that bound, and the `Hello` goes out before the old session ended.
#[tokio::test]
async fn k2b_a_helper_that_never_closes_does_not_hold_a_reconnect() {
    use ferrobase_router::helper::wire::{Answer, write_frame};
    let parent = private_dir();
    let root = parent.path().join("root");
    std::fs::create_dir_all(root.join("helper")).unwrap();
    let bin = parent.path().join("bin");
    std::fs::write(&bin, "a binary").unwrap();
    let fields = test_fields(&bin);
    let listener = tokio::net::UnixListener::bind(root.join("helper/helper.sock")).unwrap();
    let hello = Answer::Hello {
        session: 1,
        uid_base: fields.uid_base,
        uid_range: fields.uid_range,
        router_uid: fields.router_uid,
        router_gid: fields.router_gid,
        binary_sha256: fields.binary_sha256.clone(),
        cgroup_root: None,
        reaped: vec![],
    };
    // The fake helper: the first `Hello` gets a session and its connection never closes; the next gets `busy`.
    let fake = ferrobase_spawn::spawn(async move {
        let mut held = Vec::new();
        for answer in [hello, Answer::Error { code: Code::Busy, cause: None }] {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
            write_frame(&mut stream, &answer, MAX_HELPER_FRAME).await.unwrap();
            held.push(stream);
        }
        std::future::pending::<()>().await;
        drop(held);
    });
    let (uid, _) = own_ids();
    let clock = TestClock::at(0);
    let client =
        HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap().with_timer(Arc::new(clock.clone()));
    let client = Arc::new(client);
    let reconnect = {
        let client = Arc::clone(&client);
        ferrobase_spawn::spawn(async move { client.reconnect().await })
    };
    tokio::time::timeout(HANG_GUARD, clock.sleeping(1)).await.expect("the drain waits on the timer");
    clock.advance(ferrobase_router::privileged::HELPER_WAIT);
    let answer = tokio::time::timeout(HANG_GUARD, reconnect).await.expect("the reconnect ended").unwrap();
    assert_eq!(answer.map(|reaped| reaped.len()), Err(PrivError::Code(Code::Busy)));
    fake.abort();
}

/// K2c (review 3, item 5): a helper that never answers the new `Hello` does not hold a reconnect: the `Hello` waits at
/// most `HELPER_WAIT` on the client's timer, and the reconnect ends `Lost`, so the caller's back-off goes on. Here the
/// old connection ends at once (the fake helper drops it), so the only wait is that of the `Hello`.
#[tokio::test]
async fn k2c_a_helper_that_never_answers_hello_does_not_hold_a_reconnect() {
    use ferrobase_router::helper::wire::{Answer, write_frame};
    let parent = private_dir();
    let root = parent.path().join("root");
    std::fs::create_dir_all(root.join("helper")).unwrap();
    let bin = parent.path().join("bin");
    std::fs::write(&bin, "a binary").unwrap();
    let fields = test_fields(&bin);
    let listener = tokio::net::UnixListener::bind(root.join("helper/helper.sock")).unwrap();
    let hello = Answer::Hello {
        session: 1,
        uid_base: fields.uid_base,
        uid_range: fields.uid_range,
        router_uid: fields.router_uid,
        router_gid: fields.router_gid,
        binary_sha256: fields.binary_sha256.clone(),
        cgroup_root: None,
        reaped: vec![],
    };
    // The fake helper: the first `Hello` gets a session, and the connection ends when the client shuts it down; the
    // next `Hello` gets no answer, and its connection stays open.
    let (asked_tx, asked) = tokio::sync::oneshot::channel();
    let fake = ferrobase_spawn::spawn(async move {
        let (mut first, _) = listener.accept().await.unwrap();
        read_frame(&mut first, MAX_ROUTER_FRAME, None).await.unwrap();
        write_frame(&mut first, &hello, MAX_HELPER_FRAME).await.unwrap();
        let _ = read_frame(&mut first, MAX_ROUTER_FRAME, None).await;
        drop(first);
        let (mut second, _) = listener.accept().await.unwrap();
        read_frame(&mut second, MAX_ROUTER_FRAME, None).await.unwrap();
        let _ = asked_tx.send(());
        std::future::pending::<()>().await;
        drop(second);
    });
    let (uid, _) = own_ids();
    let clock = TestClock::at(0);
    let client =
        HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap().with_timer(Arc::new(clock.clone()));
    let client = Arc::new(client);
    let reconnect = {
        let client = Arc::clone(&client);
        ferrobase_spawn::spawn(async move { client.reconnect().await })
    };
    // After the new `Hello` came, the drain has ended and its wait is dropped: the one wait left is that of the `Hello`.
    tokio::time::timeout(HANG_GUARD, asked).await.expect("the new Hello came").unwrap();
    tokio::time::timeout(HANG_GUARD, clock.sleeping(1)).await.expect("the Hello waits on the timer");
    clock.advance(ferrobase_router::privileged::HELPER_WAIT);
    let answer = tokio::time::timeout(HANG_GUARD, reconnect).await.expect("the reconnect ended").unwrap();
    assert!(matches!(answer, Err(PrivError::Lost(_))), "{answer:?}");
    fake.abort();
}

/// The `Hello` answer of a fake helper for `fields`, with the session 1.
fn fake_hello(fields: &HelloFields) -> ferrobase_router::helper::wire::Answer {
    ferrobase_router::helper::wire::Answer::Hello {
        session: 1,
        uid_base: fields.uid_base,
        uid_range: fields.uid_range,
        router_uid: fields.router_uid,
        router_gid: fields.router_gid,
        binary_sha256: fields.binary_sha256.clone(),
        cgroup_root: None,
        reaped: vec![],
    }
}

/// A9 (final review, a): a helper that starts again gives sessions and child ids from 1 again, so the id of a child of
/// an older epoch can name a child of the new session. `Privileged::signal` sends nothing for a child of another epoch
/// and gives `not_owned`. The twin: the same id of the current epoch goes out. The fake helper answers each `Hello`
/// with the session 1, as a new helper process does.
#[tokio::test]
async fn k2d_a_signal_of_an_older_epoch_goes_to_no_child() {
    use ferrobase_router::helper::wire::{Answer, write_frame};
    let parent = private_dir();
    let root = parent.path().join("root");
    std::fs::create_dir_all(root.join("helper")).unwrap();
    let bin = parent.path().join("bin");
    std::fs::write(&bin, "a binary").unwrap();
    let fields = test_fields(&bin);
    let listener = tokio::net::UnixListener::bind(root.join("helper/helper.sock")).unwrap();
    let hello = fake_hello(&fields);
    let (seen_tx, mut seen) = tokio::sync::mpsc::unbounded_channel::<Value>();
    // The fake helper: each connection gets the `Hello` of session 1; each later request is recorded and gets `Done`.
    let fake = ferrobase_spawn::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
            write_frame(&mut stream, &hello, MAX_HELPER_FRAME).await.unwrap();
            let seen_tx = seen_tx.clone();
            ferrobase_spawn::spawn(async move {
                while let Ok(body) = read_frame(&mut stream, MAX_ROUTER_FRAME, None).await {
                    let _ = seen_tx.send(serde_json::from_slice(&body).unwrap());
                    write_frame(&mut stream, &Answer::Done {}, MAX_HELPER_FRAME).await.unwrap();
                }
            });
        }
    });
    let (uid, _) = own_ids();
    let client = HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
    let privileged = Privileged::Helper(client);
    let Privileged::Helper(client) = &privileged else { panic!("a helper client") };
    tokio::time::timeout(HANG_GUARD, client.reconnect()).await.expect("the reconnect ended").unwrap();
    assert_eq!(client.epoch(), 2);
    let old = ferrobase_router::privileged::ChildId { epoch: 1, id: 1 };
    assert_eq!(privileged.signal(old, Sig::Kill).await, Err(PrivError::Code(Code::NotOwned)), "a child of the old epoch");
    let current = ferrobase_router::privileged::ChildId { epoch: 2, id: 1 };
    assert_eq!(tokio::time::timeout(HANG_GUARD, privileged.signal(current, Sig::Term)).await.expect("the signal ended"), Ok(()));
    let first = seen.try_recv().unwrap();
    assert_eq!((first["op"].as_str(), first["sig"].as_str()), (Some("signal"), Some("term")), "only the twin went out: {first}");
    assert!(seen.try_recv().is_err(), "one request in all");
    fake.abort();
}

/// A9 (final review, b): the rest of an answer of the helper after its first byte must come in `BODY_TIME` on the
/// client's timer; a helper that stops in the middle of a frame is lost, and the request does not wait for ever.
#[tokio::test]
async fn k2e_an_answer_cut_after_its_first_byte_gives_lost() {
    let parent = private_dir();
    let root = parent.path().join("root");
    std::fs::create_dir_all(root.join("helper")).unwrap();
    let bin = parent.path().join("bin");
    std::fs::write(&bin, "a binary").unwrap();
    let fields = test_fields(&bin);
    let listener = tokio::net::UnixListener::bind(root.join("helper/helper.sock")).unwrap();
    let hello = fake_hello(&fields);
    // The fake helper: the `Hello`, then two bytes of the answer of the next request, and nothing more.
    let fake = ferrobase_spawn::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
        ferrobase_router::helper::wire::write_frame(&mut stream, &hello, MAX_HELPER_FRAME).await.unwrap();
        read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut stream, &[0, 0]).await.unwrap();
        std::future::pending::<()>().await;
        drop(stream);
    });
    let (uid, _) = own_ids();
    let clock = TestClock::at(0);
    let client =
        HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap().with_timer(Arc::new(clock.clone()));
    let mut first_bytes = client.first_bytes_seen();
    let privileged = Arc::new(Privileged::Helper(client));
    let listing = {
        let privileged = Arc::clone(&privileged);
        ferrobase_spawn::spawn(async move { privileged.list_builds().await })
    };
    // After the first byte, the one wait is that of the rest of the frame (re-review M2).
    tokio::time::timeout(HANG_GUARD, first_bytes.wait_for(|count| *count >= 1)).await.expect("the first byte came").unwrap();
    tokio::time::timeout(HANG_GUARD, clock.sleeping(1)).await.expect("the rest of the answer waits on the timer");
    clock.advance(ferrobase_router::helper::wire::BODY_TIME);
    let answer = tokio::time::timeout(HANG_GUARD, listing).await.expect("the request ended").unwrap();
    assert!(matches!(answer, Err(PrivError::Lost(_))), "{answer:?}");
    let Privileged::Helper(client) = &*privileged else { panic!("a helper client") };
    assert!(client.is_lost(), "the helper is marked lost");
    fake.abort();
}

/// A fake helper of `root` for `fields` that answers its one `Hello`, reads the next request, and then writes the frames
/// that the test sends on the channel (a `None` ends the writes and keeps the connection open). Gives the sender and
/// the task.
fn fake_helper(
    root: &Path,
    fields: &HelloFields,
) -> (tokio::sync::mpsc::UnboundedSender<Option<ferrobase_router::helper::wire::Answer>>, tokio::task::JoinHandle<()>) {
    use ferrobase_router::helper::wire::write_frame;
    std::fs::create_dir_all(root.join("helper")).unwrap();
    let listener = tokio::net::UnixListener::bind(root.join("helper/helper.sock")).unwrap();
    let hello = fake_hello(fields);
    let (frames_tx, mut frames) = tokio::sync::mpsc::unbounded_channel();
    let task = ferrobase_spawn::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
        write_frame(&mut stream, &hello, MAX_HELPER_FRAME).await.unwrap();
        read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
        while let Some(Some(frame)) = frames.recv().await {
            write_frame(&mut stream, &frame, MAX_HELPER_FRAME).await.unwrap();
        }
        std::future::pending::<()>().await;
        drop(stream);
    });
    (frames_tx, task)
}

/// R-final-HB, 1: a slow request whose helper sends a progress frame before each `BODY_TIME` ends is never lost, and
/// gets its answer, far past `BODY_TIME`. Each step moves the clock 1 ms short of `BODY_TIME` after the last frame.
#[tokio::test]
async fn k2f_a_request_with_progress_frames_is_not_lost_past_body_time() {
    use ferrobase_router::helper::wire::{Answer, BODY_TIME};
    let parent = private_dir();
    let root = parent.path().join("root");
    let bin = parent.path().join("bin");
    std::fs::write(&bin, "a binary").unwrap();
    let fields = test_fields(&bin);
    let (frames, fake) = fake_helper(&root, &fields);
    let (uid, _) = own_ids();
    let clock = TestClock::at(0);
    let client =
        HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap().with_timer(Arc::new(clock.clone()));
    let mut seen = client.progress_seen();
    let privileged = Arc::new(Privileged::Helper(client));
    let mut listing = {
        let privileged = Arc::clone(&privileged);
        ferrobase_spawn::spawn(async move { privileged.list_builds().await })
    };
    for step in 1..=7_u64 {
        tokio::time::timeout(HANG_GUARD, clock.sleeping(1)).await.expect("the request waits for a frame");
        clock.advance(BODY_TIME - Duration::from_millis(1));
        frames.send(Some(Answer::Progress {})).unwrap();
        tokio::select! {
            counted = tokio::time::timeout(HANG_GUARD, seen.wait_for(|count| *count >= step)) => {
                counted.expect("the progress frame came").unwrap();
            }
            ended = &mut listing => panic!("step {step}: the request ended before its answer: {ended:?}"),
        }
    }
    frames.send(Some(Answer::Builds { names: vec![] })).unwrap();
    let answer = tokio::time::timeout(HANG_GUARD, listing).await.expect("the request ended").unwrap();
    assert_eq!(answer.map(|names| names.len()), Ok(0), "the answer came after 7 × BODY_TIME less 7 ms");
    let Privileged::Helper(client) = &*privileged else { panic!("a helper client") };
    assert!(!client.is_lost());
    fake.abort();
}

/// R-final-HB, 2: a helper that sends nothing while a request waits (no progress, no answer) is lost at `BODY_TIME`,
/// and not before: 1 ms short of it the wait still runs.
#[tokio::test]
async fn k2g_a_helper_with_no_frame_is_lost_at_body_time_and_not_before() {
    use ferrobase_router::helper::wire::BODY_TIME;
    let parent = private_dir();
    let root = parent.path().join("root");
    let bin = parent.path().join("bin");
    std::fs::write(&bin, "a binary").unwrap();
    let fields = test_fields(&bin);
    let (_frames, fake) = fake_helper(&root, &fields);
    let (uid, _) = own_ids();
    let clock = TestClock::at(0);
    let client =
        HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap().with_timer(Arc::new(clock.clone()));
    let privileged = Arc::new(Privileged::Helper(client));
    let listing = {
        let privileged = Arc::clone(&privileged);
        ferrobase_spawn::spawn(async move { privileged.list_builds().await })
    };
    tokio::time::timeout(HANG_GUARD, clock.sleeping(1)).await.expect("the request waits for a frame");
    clock.advance(BODY_TIME - Duration::from_millis(1));
    let Privileged::Helper(client) = &*privileged else { panic!("a helper client") };
    assert_eq!(clock.waits(), 1, "1 ms before BODY_TIME the wait still runs");
    assert!(!client.is_lost() && !listing.is_finished(), "not lost before BODY_TIME");
    clock.advance(Duration::from_millis(1));
    let answer = tokio::time::timeout(HANG_GUARD, listing).await.expect("the request ended").unwrap();
    assert!(matches!(answer, Err(PrivError::Lost(_))), "{answer:?}");
    assert!(client.is_lost(), "lost at BODY_TIME");
    fake.abort();
}

/// A fake helper of `root` for `fields` that answers its one `Hello`, reads the next request, and then writes the raw
/// bytes that the test sends on the channel. Gives the sender and the task.
fn fake_raw_helper(root: &Path, fields: &HelloFields) -> (tokio::sync::mpsc::UnboundedSender<Vec<u8>>, tokio::task::JoinHandle<()>) {
    std::fs::create_dir_all(root.join("helper")).unwrap();
    let listener = tokio::net::UnixListener::bind(root.join("helper/helper.sock")).unwrap();
    let hello = fake_hello(fields);
    let (bytes_tx, mut bytes) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let task = ferrobase_spawn::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
        ferrobase_router::helper::wire::write_frame(&mut stream, &hello, MAX_HELPER_FRAME).await.unwrap();
        read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
        while let Some(part) = bytes.recv().await {
            tokio::io::AsyncWriteExt::write_all(&mut stream, &part).await.unwrap();
        }
        std::future::pending::<()>().await;
        drop(stream);
    });
    (bytes_tx, task)
}

/// The bytes of one frame of the helper that holds `answer`.
fn frame_bytes(answer: &ferrobase_router::helper::wire::Answer) -> Vec<u8> {
    let body = serde_json::to_vec(answer).unwrap();
    let mut frame = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
    frame.extend_from_slice(&body);
    frame
}

/// Re-review M2: the wait for a frame covers only its first byte, and the rest has its own `BODY_TIME` from that byte.
/// A frame whose first byte comes 1 ms before `BODY_TIME` and whose rest comes 1 ms before its own bound is read, and
/// the request gets its answer.
#[tokio::test]
async fn k2j_a_frame_that_starts_just_before_body_time_is_read() {
    use ferrobase_router::helper::wire::{Answer, BODY_TIME};
    let parent = private_dir();
    let root = parent.path().join("root");
    let bin = parent.path().join("bin");
    std::fs::write(&bin, "a binary").unwrap();
    let fields = test_fields(&bin);
    let (bytes, fake) = fake_raw_helper(&root, &fields);
    let (uid, _) = own_ids();
    let clock = TestClock::at(0);
    let client =
        HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap().with_timer(Arc::new(clock.clone()));
    let mut first_bytes = client.first_bytes_seen();
    let privileged = Arc::new(Privileged::Helper(client));
    let listing = {
        let privileged = Arc::clone(&privileged);
        ferrobase_spawn::spawn(async move { privileged.list_builds().await })
    };
    let frame = frame_bytes(&Answer::Builds { names: vec![] });
    tokio::time::timeout(HANG_GUARD, clock.sleeping(1)).await.expect("the request waits for a frame");
    clock.advance(BODY_TIME - Duration::from_millis(1));
    bytes.send(frame[..2].to_vec()).unwrap();
    tokio::time::timeout(HANG_GUARD, first_bytes.wait_for(|count| *count >= 1)).await.expect("the first byte came").unwrap();
    // Past the bound of the wait for the first byte, and 1 ms short of the bound of the rest.
    clock.advance(Duration::from_millis(1));
    clock.advance(BODY_TIME - Duration::from_millis(2));
    bytes.send(frame[2..].to_vec()).unwrap();
    let answer = tokio::time::timeout(HANG_GUARD, listing).await.expect("the request ended").unwrap();
    assert_eq!(answer.map(|names| names.len()), Ok(0), "the frame that started before BODY_TIME is read");
    fake.abort();
}

/// Re-review I2: after a request is lost (no frame in `BODY_TIME`), its connection is discarded under its lock. A
/// request that waited for the lock gets `Lost` and writes nothing on the old connection, so it never reads the late
/// answer of the lost request (answers carry no id). After a reconnect the next request goes over the new connection.
#[tokio::test]
async fn k2i_a_late_answer_of_a_lost_request_is_never_read_by_the_next() {
    use ferrobase_router::helper::wire::{Answer, BODY_TIME, write_frame};
    let parent = private_dir();
    let root = parent.path().join("root");
    std::fs::create_dir_all(root.join("helper")).unwrap();
    let bin = parent.path().join("bin");
    std::fs::write(&bin, "a binary").unwrap();
    let fields = test_fields(&bin);
    let listener = tokio::net::UnixListener::bind(root.join("helper/helper.sock")).unwrap();
    let hello = fake_hello(&fields);
    let (late_tx, late) = tokio::sync::oneshot::channel::<()>();
    let (after_tx, after) = tokio::sync::oneshot::channel::<Result<Value, String>>();
    let (second_tx, second) = tokio::sync::oneshot::channel::<Value>();
    // The fake helper: the first connection gets the late answer of its request on the test's word, then reports what
    // came next on it; the second connection (after the reconnect) answers one request.
    let fake = ferrobase_spawn::spawn(async move {
        let (mut first, _) = listener.accept().await.unwrap();
        read_frame(&mut first, MAX_ROUTER_FRAME, None).await.unwrap();
        write_frame(&mut first, &hello, MAX_HELPER_FRAME).await.unwrap();
        read_frame(&mut first, MAX_ROUTER_FRAME, None).await.unwrap();
        late.await.unwrap();
        let _ = write_frame(&mut first, &Answer::Builds { names: vec![] }, MAX_HELPER_FRAME).await;
        let next = read_frame(&mut first, MAX_ROUTER_FRAME, None).await;
        let _ = after_tx.send(next.map(|body| serde_json::from_slice(&body).unwrap()).map_err(|error| error.to_string()));
        let (mut again, _) = listener.accept().await.unwrap();
        read_frame(&mut again, MAX_ROUTER_FRAME, None).await.unwrap();
        write_frame(&mut again, &hello, MAX_HELPER_FRAME).await.unwrap();
        let body = read_frame(&mut again, MAX_ROUTER_FRAME, None).await.unwrap();
        let _ = second_tx.send(serde_json::from_slice(&body).unwrap());
        write_frame(&mut again, &Answer::Builds { names: vec![] }, MAX_HELPER_FRAME).await.unwrap();
        std::future::pending::<()>().await;
    });
    let (uid, _) = own_ids();
    let clock = TestClock::at(0);
    let client =
        HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid }).await.unwrap().with_timer(Arc::new(clock.clone()));
    let privileged = Arc::new(Privileged::Helper(client));
    let Privileged::Helper(client) = &*privileged else { panic!("a helper client") };
    let first_request = {
        let privileged = Arc::clone(&privileged);
        ferrobase_spawn::spawn(async move { privileged.list_builds().await })
    };
    tokio::time::timeout(HANG_GUARD, clock.sleeping(1)).await.expect("the first request waits for a frame");
    // The second request takes the session's connection and waits at the gate, behind the first one.
    let (reached_tx, mut reached) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    client.hold_next_request(reached_tx, Arc::clone(&gate));
    let second_request = {
        let privileged = Arc::clone(&privileged);
        ferrobase_spawn::spawn(async move { privileged.list_builds().await })
    };
    tokio::time::timeout(HANG_GUARD, reached.recv()).await.expect("the second request reached the gate");
    clock.advance(BODY_TIME);
    let lost = tokio::time::timeout(HANG_GUARD, first_request).await.expect("the first request ended").unwrap();
    assert!(matches!(lost, Err(PrivError::Lost(_))), "the first request is lost: {lost:?}");
    late_tx.send(()).unwrap();
    gate.add_permits(1);
    let next = tokio::time::timeout(HANG_GUARD, second_request).await.expect("the second request ended").unwrap();
    assert!(matches!(next, Err(PrivError::Lost(_))), "the second request is lost, not the late answer: {next:?}");
    let after = tokio::time::timeout(HANG_GUARD, after).await.expect("the fake read on").unwrap();
    assert!(after.is_err(), "the old connection is closed, and no request came on it: {after:?}");
    tokio::time::timeout(HANG_GUARD, client.reconnect()).await.expect("the reconnect ended").unwrap();
    let third = tokio::time::timeout(HANG_GUARD, privileged.list_builds()).await.expect("the third request ended");
    assert_eq!(third.map(|names| names.len()), Ok(0));
    let on_new = tokio::time::timeout(HANG_GUARD, second).await.expect("the new connection got a request").unwrap();
    assert_eq!(on_new["op"], "listBuilds", "the third request went over the new connection");
    fake.abort();
}

/// Re-review I2, the panic twin: an exchange that panics after its request went out discards the connection too (a
/// drop guard), so the next request gets `Lost` and writes nothing on the old connection.
#[tokio::test]
async fn k2k_a_panic_of_an_exchange_discards_its_connection() {
    use ferrobase_router::helper::wire::write_frame;
    let parent = private_dir();
    let root = parent.path().join("root");
    std::fs::create_dir_all(root.join("helper")).unwrap();
    let bin = parent.path().join("bin");
    std::fs::write(&bin, "a binary").unwrap();
    let fields = test_fields(&bin);
    let listener = tokio::net::UnixListener::bind(root.join("helper/helper.sock")).unwrap();
    let hello = fake_hello(&fields);
    let (after_tx, after) = tokio::sync::oneshot::channel::<Result<Value, String>>();
    // The fake helper: the `Hello`, the request of the exchange that panics (no answer), then what comes next.
    let fake = ferrobase_spawn::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
        write_frame(&mut stream, &hello, MAX_HELPER_FRAME).await.unwrap();
        read_frame(&mut stream, MAX_ROUTER_FRAME, None).await.unwrap();
        let next = read_frame(&mut stream, MAX_ROUTER_FRAME, None).await;
        let _ = after_tx.send(next.map(|body| serde_json::from_slice(&body).unwrap()).map_err(|error| error.to_string()));
        std::future::pending::<()>().await;
    });
    let (uid, _) = own_ids();
    let client = HelperClient::connect_as(&root, &fields, Expect { dir_uid: uid, peer_uid: uid })
        .await
        .unwrap()
        .with_timer(Arc::new(TestClock::at(0)));
    client.panic_next_exchange();
    let privileged = Arc::new(Privileged::Helper(client));
    let first = tokio::time::timeout(HANG_GUARD, privileged.list_builds()).await.expect("the first request ended");
    assert!(matches!(first, Err(PrivError::Lost(_))), "a panic of the exchange is Lost: {first:?}");
    let second = {
        let privileged = Arc::clone(&privileged);
        ferrobase_spawn::spawn(async move { privileged.list_builds().await })
    };
    let after = tokio::time::timeout(HANG_GUARD, after).await.expect("the fake read on").unwrap();
    assert!(after.is_err(), "the old connection is closed, and no request came on it: {after:?}");
    let second = tokio::time::timeout(HANG_GUARD, second).await.expect("the second request ended").unwrap();
    assert!(matches!(second, Err(PrivError::Lost(_))), "{second:?}");
    fake.abort();
}

/// R-final-HB, 3: the real helper sends a progress frame every `PROGRESS_EVERY` while a request runs (here a give
/// that the test holds), and then the answer.
#[tokio::test]
async fn k2h_the_helper_sends_progress_while_a_request_runs() {
    use ferrobase_router::helper::wire::PROGRESS_EVERY;
    let (hold_tx, hold) = tokio::sync::watch::channel(true);
    let running = Running::start(Some("exit 0"), |config, _| config.with_give_hold(hold)).await;
    std::fs::create_dir_all(running.root.join("orgs/a")).unwrap();
    let (mut control, _) = running.session().await;
    let before = running.clock.waits();
    control.send(&json!({"op": "give", "target": {"org": "a"}, "to": "router"})).await;
    tokio::time::timeout(HANG_GUARD, running.clock.sleeping(before + 1)).await.expect("the request waits for its progress time");
    for _ in 0..2 {
        running.clock.advance(PROGRESS_EVERY);
        let frame = tokio::time::timeout(HANG_GUARD, control.recv()).await.expect("a frame");
        assert_eq!(frame, json!({"answer": "progress"}), "a progress frame while the give is held");
        tokio::time::timeout(HANG_GUARD, running.clock.sleeping(before + 1)).await.expect("the next progress time");
    }
    hold_tx.send_replace(false);
    let answer = tokio::time::timeout(HANG_GUARD, control.recv()).await.expect("the answer");
    assert_ne!(answer["answer"], "progress", "the answer comes after the hold: {answer}");
}

// ---------------------------------------------------------------------------------------------------------------------
// H17 descriptors.

#[tokio::test]
async fn h17_the_socket_file_is_0600() {
    let running = Running::start(Some("exit 0"), |config, _| config).await;
    assert_eq!(mode_of(&running.root.join("helper/helper.sock")), 0o600);
    for (dir, mode) in
        [("", 0o711), ("helper", 0o711), ("builds", 0o711), ("control", 0o700), ("orgs", 0o711), ("run", 0o711), ("shards", 0o711)]
    {
        assert_eq!(mode_of(&running.root.join(dir)), mode, "{dir}");
    }
}

/// H17b: a child of the helper holds only the descriptors 0, 1 and 2, and 0 is `/dev/null`. `ls` lists its own open
/// descriptors: 0, 1, 2, and 3 for the directory that it reads; an inherited descriptor would be a fifth entry.
///
/// It runs in an fd child, which first closes the descriptors that the test process inherited from CI's runner, as a
/// clean launcher would not pass them (ruling R-6-D1b).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn h17b_a_child_holds_only_stdin_stdout_and_stderr() {
    crate::common::run_fd_child("helper::fd_child_h17b").await;
}

/// The fd child of [`h17b_a_child_holds_only_stdin_stdout_and_stderr`]: the helper leaks none of its own descriptors
/// (ruling R-6-D1b).
#[cfg(target_os = "linux")]
#[test]
#[ignore = "an fd child: run_fd_child starts it"]
fn fd_child_h17b() {
    crate::common::fd_child_runtime().block_on(h17b_body());
}

/// The body of H17b.
#[cfg(target_os = "linux")]
async fn h17b_body() {
    let running = Running::start(Some("if [ -n \"$TMPDIR\" ]; then exec ls /proc/self/fd; fi"), |config, _| config).await;
    running.org_dirs("a");
    let (_control, session) = running.session().await;
    let (mut conn, answer) = running.spawn(session, &build_form("a", Some(0))).await;
    assert_eq!(answer["answer"], "spawned");
    let (frames, _) = conn.until_exit().await;
    let fds: BTreeSet<String> = frames.iter().filter_map(|frame| frame["text"].as_str().map(str::to_string)).collect();
    assert_eq!(fds, ["0", "1", "2", "3"].into_iter().map(str::to_string).collect::<BTreeSet<_>>());
    let null = Running::start(Some("exec readlink /proc/self/fd/0"), |config, _| config).await;
    null.org_dirs("a");
    let (_control, session) = null.session().await;
    let (mut conn, _) = null.spawn(session, &build_form("a", Some(0))).await;
    let (frames, _) = conn.until_exit().await;
    assert_eq!(frames[0]["text"], "/dev/null");
}

// ---------------------------------------------------------------------------------------------------------------------
// P1: the root and the cgroup root are opened by descriptors from `/`, with no follow of a link at any component.

/// True when `result` is an error whose text names `link`.
fn names_link<T>(result: &Result<T, String>, link: &Path) -> bool {
    result.as_ref().err().is_some_and(|text| text.contains(&format!("{} is a symbolic link", link.display())))
}

/// P1 (Task 2 of plan 9-3, the controller's item): a root or a cgroup root below a symbolic link (`<parent>/via` is a
/// link to `<parent>`) is refused by `Direct` and by the helper, with an error that names the link; a root that is a
/// link itself too; a path with `..` is refused. The twins: the same directories by a path with no link open, and
/// the helper serves.
#[tokio::test]
async fn p1_a_root_below_a_link_is_refused_with_the_name_of_the_link() {
    let parent = private_dir();
    let base = parent.path().to_path_buf();
    std::fs::create_dir(base.join("root")).unwrap();
    std::fs::create_dir(base.join("cgroup")).unwrap();
    std::os::unix::fs::symlink(&base, base.join("via")).unwrap();
    std::os::unix::fs::symlink(base.join("root"), base.join("link-root")).unwrap();
    let bin = Path::new("/usr/local/bin/ferrobase");
    let clock = || -> Arc<dyn Timer> { Arc::new(TestClock::at(0)) };
    let direct = |root: &Path, cgroup: Option<&Path>| Direct::with(root, bin, cgroup, clock()).map(drop).map_err(|error| error.to_string());

    assert!(names_link(&direct(&base.join("via/root"), None), &base.join("via")), "{:?}", direct(&base.join("via/root"), None));
    assert!(names_link(&direct(&base.join("link-root"), None), &base.join("link-root")), "the root is a link itself");
    let cgroup_below = direct(&base.join("root"), Some(&base.join("via/cgroup")));
    assert!(names_link(&cgroup_below, &base.join("via")), "the cgroup root: {cgroup_below:?}");
    let up = ferrobase_router::fsat::open_dir_path(&base.join("root/../root")).map(drop).map_err(|error| error.to_string());
    assert!(up.as_ref().is_err_and(|text| text.contains("`..`")), "{up:?}");
    let relative = ferrobase_router::fsat::open_dir_path(Path::new("root")).map(drop).map_err(|error| error.to_string());
    assert!(relative.as_ref().is_err_and(|text| text.contains("is not absolute")), "{relative:?}");
    // A component that is not a directory at its open is named (fix round 1, M4).
    std::fs::write(base.join("root/file"), "x").unwrap();
    let through = ferrobase_router::fsat::open_dir_path(&base.join("root/file/x")).map(drop).map_err(|error| error.to_string());
    let named = format!("{} is not a directory", base.join("root/file").display());
    assert!(through.as_ref().is_err_and(|text| text.contains(&named)), "{through:?}");
    std::fs::remove_file(base.join("root/file")).unwrap();
    let config = HelperConfig::for_test(&base.join("via/root"), bin);
    let served = tokio::time::timeout(HANG_GUARD, helper::serve(config, clock())).await.expect("the start ends");
    let served = served.map_err(|error| error.to_string());
    assert!(names_link(&served, &base.join("via")), "the helper: {served:?}");

    // The twins.
    assert_eq!(direct(&base.join("root"), Some(&base.join("cgroup"))), Ok(()));
    assert!(ferrobase_router::fsat::open_dir_path(&base.join("root")).is_ok());
    let running = Running::start_in(parent, Some("exit 0"), |config, _| config).await;
    let (_control, session) = running.session().await;
    assert!(session > 0, "the helper of the root with no link serves");
}

// ---------------------------------------------------------------------------------------------------------------------
// A8: bounded directory reads (plan 9-3, ruling 36). Each test has a directory of BIG entries (more than three batches)
// and checks that the result is the same set as before and that no read gave more than LIST_BATCH names; the counts
// come from a `ReadStats` that the test owns.

/// The entries of the large directory of each A8 test: three batches and a part of one.
const BIG: usize = 3 * LIST_BATCH + 7;

/// `engine::MAX_LIST` (a private module): the most names that `ListBuilds` gives.
const MAX_LIST: usize = 10_000;

/// The map of `Direct` mode with the test's own ids.
fn own_direct_ids() -> UidMap {
    let (uid, gid) = own_ids();
    UidMap { root_uid: uid, router_uid: uid, router_gid: gid, range: None, own: Some((uid, gid)) }
}

/// The names of the directory `dir`.
fn names_in(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

/// The names `<prefix><n><suffix>` for `n` in `0..count`.
fn numbered(prefix: &str, count: usize, suffix: &str) -> BTreeSet<String> {
    (0..count).map(|n| format!("{prefix}{n}{suffix}")).collect()
}

/// Makes an empty file for each name of `names` in `dir`.
fn files_in(dir: &Path, names: &BTreeSet<String>) {
    std::fs::create_dir_all(dir).unwrap();
    for name in names {
        std::fs::write(dir.join(name), "").unwrap();
    }
}

/// The twin of the A8 bug of ruling 36: a `Batches` that is read past its first batch gives the next names, not the
/// first ones again, and each name comes once.
#[test]
fn a8_batches_give_the_next_names_after_the_first_batch() {
    let parent = private_dir();
    let dir = parent.path().join("big");
    let want = numbered("f", BIG, "");
    files_in(&dir, &want);
    let fd = std::os::fd::OwnedFd::from(std::fs::File::open(&dir).unwrap());
    let stats = ReadStats::default();
    let mut batches = Batches::open(&fd, Some(&stats)).unwrap();
    let mut sizes = Vec::new();
    let mut all = Vec::new();
    // A bound on the count of reads: a stream that gives the first batch again never ends.
    for _ in 0..8 {
        let batch = batches.next_batch().unwrap();
        sizes.push(batch.len());
        if batch.is_empty() {
            break;
        }
        all.extend(batch.iter().map(|name| name.to_string_lossy().into_owned()));
    }
    assert_eq!(sizes, vec![LIST_BATCH, LIST_BATCH, LIST_BATCH, 7, 0]);
    assert_eq!(all.len(), BIG, "each name once");
    assert_eq!(all.into_iter().collect::<BTreeSet<_>>(), want);
    assert_eq!(stats.max_read_seen(), LIST_BATCH);
    assert_eq!(stats.names_seen(), BIG);
    // A read of at most 3 names gives 3; the next full batch goes on after them.
    let mut short = Batches::open(&fd, None).unwrap();
    assert_eq!(short.next_at_most(3).unwrap().len(), 3);
    assert_eq!(short.next_at_most(usize::MAX).unwrap().len(), LIST_BATCH, "never more than LIST_BATCH");
}

/// G40 (ruling 36): the give reads a large directory in batches and changes each entry once (the same set and the
/// same digest as the plan), and it applies the plan of each directory before it reads the next one. Tree `b`: `one/f`
/// and `two/p` (a FIFO, which the walk refuses). The seam removes `two/p` at the change of `f`: the walk of `two`
/// comes after the apply of `one`, so the give passes. The twin: with `p` in place the give is `bad_path`, and `one`
/// was applied first.
#[test]
fn g40_give_applies_each_directory_before_the_next() {
    let parent = private_dir();
    let root = parent.path().join("root");
    let want_files = numbered("f", BIG, "");
    files_in(&root.join("orgs/a/big"), &want_files);
    let root_fd = ferrobase_router::privileged::open_root(&root).unwrap();
    let stats = ReadStats::default();
    let mut given = BTreeSet::new();
    let target = GiveTarget::Org("a".into());
    let plan = uids::give_racing(&root_fd, &target, Owner::Router, &own_direct_ids(), Some(&stats), &mut |name| {
        assert!(given.insert(name.to_string_lossy().into_owned()), "each entry is changed once");
    })
    .unwrap();
    let mut want = want_files;
    want.insert("big".into());
    assert_eq!(given, want);
    assert_eq!(plan.entries, u64::try_from(BIG + 1).unwrap());
    assert_eq!(plan.digest, uids::digest(&uids::plan(&root_fd, &target, &own_direct_ids()).unwrap()), "the digest of the same walk");
    assert_eq!(stats.max_read_seen(), LIST_BATCH, "no read gave more than LIST_BATCH names");

    let org = root.join("orgs/b");
    files_in(&org.join("one"), &["f".to_string()].into_iter().collect());
    std::fs::create_dir(org.join("two")).unwrap();
    let fifo = org.join("two/p");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let target = GiveTarget::Org("b".into());
    let mut seen = Vec::new();
    let refused = uids::give_racing(&root_fd, &target, Owner::Router, &own_direct_ids(), None, &mut |name| {
        seen.push(name.to_string_lossy().into_owned());
    });
    assert_eq!(refused.map(|_| ()), Err(PrivError::Code(Code::BadPath)), "the twin: the FIFO stops the walk");
    assert_eq!(seen, ["f", "one"], "the twin: the first directory was applied before the plan of the second");
    let mut seen = Vec::new();
    let given = uids::give_racing(&root_fd, &target, Owner::Router, &own_direct_ids(), None, &mut |name| {
        seen.push(name.to_string_lossy().into_owned());
        if name == "f" {
            std::fs::remove_file(&fifo).unwrap();
        }
    })
    .unwrap();
    assert_eq!(seen, ["f", "one", "two"]);
    assert_eq!(given.entries, 3);

    // In one batch the plan comes first: `c/a` (a file) is not changed when `c/z` (a FIFO) of the same batch stops the
    // walk. The twin above: the same file passes when the batch has no FIFO.
    let org = root.join("orgs/c");
    files_in(&org, &["a".to_string()].into_iter().collect());
    nix::unistd::mkfifo(&org.join("z"), nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let mut seen = Vec::new();
    let refused = uids::give_racing(&root_fd, &GiveTarget::Org("c".into()), Owner::Router, &own_direct_ids(), None, &mut |name| {
        seen.push(name.to_string_lossy().into_owned());
    });
    assert_eq!(refused.map(|_| ()), Err(PrivError::Code(Code::BadPath)));
    assert_eq!(seen, Vec::<String>::new(), "no entry of a refused batch is changed");
}

/// The group of `path` (with no follow of a link).
fn gid_of(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().gid()
}

/// A group of the test user that is not its own group: a change to it, and from it, needs no root. The test fails when
/// the user has none.
fn supplementary_gid() -> u32 {
    let groups = std::process::Command::new("id").arg("-G").output().unwrap();
    let groups = String::from_utf8(groups.stdout).unwrap();
    let own = own_ids().1;
    groups.split_whitespace().map(|gid| gid.parse().unwrap()).find(|gid| *gid != own).expect("a supplementary group")
}

/// G42 (fix round 1, I2): an entry that a slot uid swaps after the check of its batch and before its change is
/// `bad_path`, and the file or link that took its name does not change. The seam swaps the checked file `f` for a hard
/// link to a file of another org (another inode, two links), then the checked link `l` for another link. The twin:
/// with no swap the give passes, and it changes the group of each entry. A change shows in the group, not in the change
/// time, which can be equal for two changes of one clock tick: each entry has another group before the give.
#[test]
fn g42_an_entry_swapped_after_its_check_is_bad_path_and_changes_nothing() {
    let parent = private_dir();
    let root = parent.path().join("root");
    let data = root.join("orgs/a/data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("f"), "f").unwrap();
    std::os::unix::fs::symlink("f", data.join("l")).unwrap();
    std::fs::create_dir_all(root.join("orgs/b")).unwrap();
    let other = root.join("orgs/b/y");
    std::fs::write(&other, "y").unwrap();
    let root_fd = ferrobase_router::privileged::open_root(&root).unwrap();
    let target = GiveTarget::Org("a".into());
    let (own, foreign) = (own_ids().1, supplementary_gid());
    let entries = [data.clone(), data.join("f"), data.join("l")];
    for path in entries.iter().chain([&other]) {
        std::os::unix::fs::lchown(path, None, Some(foreign)).unwrap();
    }
    let twin = uids::give_racing(&root_fd, &target, Owner::Router, &own_direct_ids(), None, &mut |_| {});
    assert_eq!(twin.map(|plan| plan.entries), Ok(3), "the twin: data, f and l");
    assert_eq!(entries.each_ref().map(|path| gid_of(path)), [own; 3], "the twin: the give changed the group of each entry");

    let raced = uids::give_racing(&root_fd, &target, Owner::Router, &own_direct_ids(), None, &mut |name| {
        if name == "f" {
            std::fs::remove_file(data.join("f")).unwrap();
            std::fs::hard_link(&other, data.join("f")).unwrap();
        }
    });
    assert_eq!(raced.map(|_| ()), Err(PrivError::Code(Code::BadPath)), "a file swapped for a hard link");
    assert_eq!(gid_of(&other), foreign, "the file of the other org did not change");

    std::fs::remove_file(data.join("f")).unwrap();
    std::fs::write(data.join("f"), "f").unwrap();
    let raced = uids::give_racing(&root_fd, &target, Owner::Router, &own_direct_ids(), None, &mut |name| {
        if name == "l" {
            // The new link is made while the checked one still exists, so it has another inode: a file system can give
            // the inode of a removed link to the next new one at once.
            let next = root.join("orgs/l.next");
            std::os::unix::fs::symlink("elsewhere", &next).unwrap();
            std::os::unix::fs::lchown(&next, None, Some(foreign)).unwrap();
            std::fs::rename(&next, data.join("l")).unwrap();
        }
    });
    assert_eq!(raced.map(|_| ()), Err(PrivError::Code(Code::BadPath)), "a link swapped for another link");
    assert_eq!(gid_of(&data.join("l")), foreign, "the new link did not change");
}

/// The key of the tree of S1 with the code of the seal before its read in batches (fix round 1, I3): the read in
/// batches must give the same key for an equal tree.
const S1_KEY: &str = "7899683f195a08174aee4e57f97c9d790152d99b4723b8d271044e4ed800bd26-5dca082aaa874b71";

/// S1 (fix round 1, I3): the seal reads each directory in batches of at most LIST_BATCH names and gives the same key
/// as before for an equal tree. The tree has a large directory, and the names `a/b` and `a-c`, whose order in the
/// hash (the order of the whole paths: `-` is below `/`) is not the order of a walk that takes `a` and its tree first.
#[tokio::test]
async fn s1_the_seal_reads_in_batches_and_keeps_the_key() {
    let stats = Arc::new(ReadStats::default());
    let with = Arc::clone(&stats);
    let running = Running::start(Some("exit 0"), move |config, _| config.with_read_stats(with)).await;
    let builds = running.root.join("builds");
    let (mut control, _) = running.session().await;
    assert_eq!(control.ask(json!({"op": "makeBuildDir", "n": 1, "slot": 0})).await["answer"], "done");
    let out = out_dir(&builds, 1);
    write_build_json(&out, &json!({"schema": [1]}));
    std::fs::create_dir(out.join("a")).unwrap();
    std::fs::write(out.join("a/b"), "1").unwrap();
    std::fs::write(out.join("a-c"), "2").unwrap();
    files_in(&out.join("big"), &numbered("f", BIG, ""));
    std::fs::write(out.join("z"), "z").unwrap();
    let sealed = control.ask(json!({"op": "sealBuild", "n": 1, "maxMb": 2048})).await;
    assert_eq!(sealed["answer"], "sealed", "{sealed}");
    let key = sealed["key"].as_str().unwrap().to_string();
    assert_eq!(stats.max_read_seen(), LIST_BATCH, "no read gave more than LIST_BATCH names (the key: {key})");
    assert_eq!(key, S1_KEY, "the key of the code before the read in batches");
}

/// G41 (ruling 36): the removal of the sockets of a give reads in batches and removes each socket of a large directory;
/// the file stays.
#[test]
fn g41_remove_sockets_in_batches() {
    let parent = private_dir();
    let root = parent.path().join("root");
    let generation = root.join("run").join(SHARD).join("5");
    std::fs::create_dir_all(&generation).unwrap();
    for name in numbered("s", BIG, "") {
        drop(std::os::unix::net::UnixListener::bind(generation.join(name)).unwrap());
    }
    std::fs::write(generation.join("data"), "x").unwrap();
    let root_fd = ferrobase_router::privileged::open_root(&root).unwrap();
    let stats = ReadStats::default();
    let target = GiveTarget::RunDir(SHARD.into(), 5);
    let plan = uids::give_racing(&root_fd, &target, Owner::Router, &own_direct_ids(), Some(&stats), &mut |_| {}).unwrap();
    assert_eq!(names_in(&generation), ["data".to_string()].into_iter().collect(), "each socket went, the file stays");
    assert_eq!(plan.entries, 1);
    assert_eq!(stats.max_read_seen(), LIST_BATCH, "no read gave more than LIST_BATCH names");
}

/// L1 (ruling 36): `ListBuilds` of the helper reads `builds/` in batches and gives each name of a large directory; a
/// directory of more than MAX_LIST entries is read only to MAX_LIST + 1 names, and MAX_LIST names are given.
#[tokio::test]
async fn l1_list_builds_reads_at_most_max_list_plus_one() {
    let stats = Arc::new(ReadStats::default());
    let with = Arc::clone(&stats);
    let running = Running::start(Some("exit 0"), move |config, _| config.with_read_stats(with)).await;
    let builds = running.root.join("builds");
    for n in 0..BIG {
        std::fs::create_dir(builds.join(format!("tmp-{n}"))).unwrap();
    }
    let (uid, _) = own_ids();
    let client = HelperClient::connect_as(&running.root, &test_fields(&running.bin), Expect { dir_uid: uid, peer_uid: uid }).await.unwrap();
    let helper = Privileged::Helper(client);
    let listed: BTreeSet<BuildName> = helper.list_builds().await.unwrap().into_iter().collect();
    let want: BTreeSet<BuildName> = (0..BIG).map(|n| BuildName::Tmp(u32::try_from(n).unwrap())).collect();
    assert_eq!(listed, want);
    assert_eq!(stats.max_read_seen(), LIST_BATCH, "no read gave more than LIST_BATCH names");

    for n in BIG..MAX_LIST + 7 {
        std::fs::create_dir(builds.join(format!("tmp-{n}"))).unwrap();
    }
    let before = stats.names_seen();
    let listed = helper.list_builds().await.unwrap();
    assert_eq!(stats.names_seen() - before, MAX_LIST + 1, "the read stops at MAX_LIST + 1 names");
    assert_eq!(listed.len(), MAX_LIST);
    assert_eq!(stats.max_read_seen(), LIST_BATCH);
}

/// R20 (ruling 36): the reap of the in-process helper at its start reads `run/` and `run/<shard>/` in batches: each
/// temp file of a pid file below a large directory goes, with the pid file and its generation directory, and each other
/// entry of `run/` stays.
#[tokio::test]
async fn r20_reap_batches() {
    let parent = private_dir();
    let root = root_with_run(parent.path(), 5);
    write_pid(&root, 5, 999_999_999);
    let junk = numbered("junk-", BIG, "");
    files_in(&root.join("run"), &junk);
    files_in(&root.join("run").join(SHARD), &numbered("", BIG, ".pid.tmp"));
    let stats = Arc::new(ReadStats::default());
    let with = Arc::clone(&stats);
    let _running = Running::start_in(parent, Some("exit 0"), move |config, _| config.with_read_stats(with)).await;
    assert_eq!(names_in(&root.join("run").join(SHARD)), BTreeSet::new(), "each temp file, the pid file and its directory went");
    let mut want = junk;
    want.insert(SHARD.into());
    assert_eq!(names_in(&root.join("run")), want);
    assert_eq!(stats.max_read_seen(), LIST_BATCH, "no read gave more than LIST_BATCH names");
}

/// J10 (ruling 36): the reap of leftover jobs of `Direct` mode reads `run/jobs/` in batches and removes each file of a
/// large directory (none is a job pid file).
#[tokio::test]
async fn j10_job_reap_batches() {
    let parent = private_dir();
    let root = parent.path().join("root");
    files_in(&root.join("run/jobs"), &numbered("x", BIG, ""));
    let stats = Arc::new(ReadStats::default());
    let direct = Direct::with(&root, Path::new("/usr/local/bin/ferrobase"), None, Arc::new(TestClock::at(0))).unwrap();
    let direct = Privileged::Direct(direct.with_read_stats(Arc::clone(&stats)));
    assert_eq!(direct.reap().await.unwrap(), Vec::<u32>::new());
    assert_eq!(names_in(&root.join("run/jobs")), BTreeSet::new(), "each file went");
    assert_eq!(stats.max_read_seen(), LIST_BATCH, "no read gave more than LIST_BATCH names");
}
