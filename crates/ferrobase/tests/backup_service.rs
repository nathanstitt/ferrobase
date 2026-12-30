//! Task 10 of part 1e-6: the scheduled service and the control ops (S1 to S8).
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure
//! reaches); the schedule runs on the `TestClock` that the test moves, and the test waits on `runs()`, a held step or a
//! count; no random input (a set id has a random part: the tests check its form); each directory is a 0700 tempdir; the
//! S3 cases use the test S3 server of the process; the child process reads its answers on the control socket.
use crate::common;

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use ferrobase::backup_service::{BackupGuard, BackupOps, BackupService, start_schedule};
use ferrobase::backup_settings::{BackupSettings, BackupTargetChoice};
use ferrobase_auth::control::{self, ExtraOps as _};
use ferrobase_auth::test_support::{SettingsPatch, TestAuth, process_home};
use ferrobase_backup::manifest::Kind;
use ferrobase_config::EnvValues;
use ferrobase_data::DbError;
use ferrobase_data::files::{
    BlobStore, BlobStream, ByteRange, FileLimits, FileRecord, FileUrlKey, Files, LocalBlobs, PresignGet, PutFile, StoreFuture,
    StoreIdentity, TempBlob,
};
use ferrobase_s3::test_server::S3Server;
use ferrobase_s3::{S3Config, S3Error, S3Secret};
use ferrobase_testlog::Capturing;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use zeroize::Zeroizing;

/// The one wait that a failure reaches.
const HANG_GUARD: Duration = Duration::from_secs(60);
/// 2025-12-14T03:00:00Z.
const AT_MS: i64 = 1_765_681_200_000;
const DAY_MS: i64 = 86_400_000;
const SCHEDULE: &str = "0 3 * * *";
/// The waits of the timers of an auth service on its clock.
const AUTH_TIMERS: usize = 3;

async fn guarded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the wait of the test passed HANG_GUARD")
}

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

/// A store that can hold its next `open`, and can give `NotFound` for one hash.
#[derive(Debug)]
struct HeldStore {
    inner: LocalBlobs,
    hold: AtomicBool,
    reached: Notify,
    release: Notify,
    missing: Mutex<Option<String>>,
}

impl HeldStore {
    fn at(root: &Path) -> Arc<HeldStore> {
        Arc::new(HeldStore {
            inner: LocalBlobs::at(root).unwrap(),
            hold: AtomicBool::new(false),
            reached: Notify::new(),
            release: Notify::new(),
            missing: Mutex::new(None),
        })
    }

    fn hold_next_open(&self) {
        self.hold.store(true, Ordering::SeqCst);
    }

    async fn open_reached(&self) {
        guarded(self.reached.notified()).await;
    }

    fn release(&self) {
        self.release.notify_one();
    }

    fn fail_open_of(&self, hash: &str) {
        *self.missing.lock().unwrap() = Some(hash.to_string());
    }
}

impl BlobStore for HeldStore {
    fn put<'a>(&'a self, hash: &'a str, temp: TempBlob) -> StoreFuture<'a, ()> {
        BlobStore::put(&self.inner, hash, temp)
    }

    fn open<'a>(&'a self, hash: &'a str, range: Option<ByteRange>) -> StoreFuture<'a, BlobStream> {
        Box::pin(async move {
            if self.hold.swap(false, Ordering::SeqCst) {
                self.reached.notify_one();
                self.release.notified().await;
            }
            if self.missing.lock().unwrap().as_deref() == Some(hash) {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            BlobStore::open(&self.inner, hash, range).await
        })
    }

    fn delete<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        BlobStore::delete(&self.inner, hash)
    }

    fn exists<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        BlobStore::exists(&self.inner, hash)
    }

    fn presign_get<'a>(&'a self, hash: &'a str, get: PresignGet<'a>) -> StoreFuture<'a, Option<String>> {
        BlobStore::presign_get(&self.inner, hash, get)
    }

    fn identity(&self) -> StoreIdentity {
        BlobStore::identity(&self.inner)
    }
}

fn private_subdir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn no_env() -> EnvValues {
    EnvValues::new(BTreeMap::new(), BTreeMap::new())
}

fn env_with_key(text: &str) -> EnvValues {
    EnvValues::new(BTreeMap::from([("FERROBASE_BACKUP_KEY".to_string(), text.to_string())]), BTreeMap::new())
}

fn settings(schedule: Option<&str>, dir: &Path, keep: usize) -> BackupSettings {
    BackupSettings {
        schedule: schedule.map(str::to_string),
        target: BackupTargetChoice::Local { dir: dir.to_path_buf() },
        keep,
        s3_keys_unused: false,
    }
}

struct Scene {
    auth: TestAuth,
    files: Arc<Files>,
    held: Arc<HeldStore>,
    target: tempfile::TempDir,
    service: Arc<BackupService>,
}

impl Scene {
    async fn new(schedule: Option<&str>, keep: usize) -> Scene {
        let auth = TestAuth::start(SettingsPatch::default()).await;
        // The three timers of `Auth::open` wait on the clock; the count of the other waits is stable from here on.
        guarded(auth.clock().sleeping(AUTH_TIMERS)).await;
        let root = auth.data_dir().join("files");
        let files = Files::open(&root, auth.database().clone(), Arc::new(Key), limits(), "https://a.example".into()).unwrap();
        let held = HeldStore::at(&root);
        let files = Arc::new(files.with_store(held.clone()));
        let target = ferrobase_testlog::private_tempdir();
        let service = BackupService::open(
            &settings(schedule, &target.path().join("sets"), keep),
            auth.data_dir(),
            auth.database().clone(),
            files.clone(),
            auth.auth(),
            &no_env(),
            Some("6".to_string()),
        )
        .unwrap();
        Scene { auth, files, held, target, service }
    }

    async fn upload(&self, bytes: &'static [u8]) -> FileRecord {
        let (sender, receiver) = mpsc::channel(2);
        sender.try_send(Ok(Bytes::from_static(bytes))).unwrap();
        drop(sender);
        let put = PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") };
        self.files.put(put, receiver).await.unwrap()
    }

    /// A new service on the same target: the next start of the server.
    fn reopen(&self) -> Arc<BackupService> {
        BackupService::open(
            &settings(None, &self.target.path().join("sets"), 7),
            self.auth.data_dir(),
            self.auth.database().clone(),
            self.files.clone(),
            self.auth.auth(),
            &no_env(),
            Some("6".to_string()),
        )
        .unwrap()
    }

    fn target_sets(&self) -> PathBuf {
        self.target.path().join("sets").join("sets")
    }

    /// The names of the set directories and whether each has a seal.
    fn sets_on_disk(&self) -> Vec<(String, bool)> {
        let mut found: Vec<(String, bool)> = std::fs::read_dir(self.target_sets())
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (path.file_name().unwrap().to_string_lossy().into_owned(), path.join("seal").is_file())
            })
            .collect();
        found.sort();
        found
    }

    /// Starts the schedule at 02:59 UTC and waits until its task sleeps. Gives the guard and the count of the other
    /// waits of the clock (the timers of auth).
    async fn schedule(&self) -> (BackupGuard, usize) {
        let clock = self.auth.clock().clone();
        clock.set(AT_MS - 60_000);
        let base = clock.waits();
        let guard = start_schedule(&self.service, Arc::new(clock.clone()));
        guarded(clock.sleeping(base + 1)).await;
        (guard, base)
    }

    async fn list(&self) -> Vec<Value> {
        self.service.list().await.unwrap()["sets"].as_array().unwrap().clone()
    }
}

fn limits() -> FileLimits {
    FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(60), unattached: Duration::from_secs(60) }
}

/// The longest run of lower-case hex characters in `text`.
fn longest_hex_run(text: &str) -> usize {
    text.split(|c: char| !(c.is_ascii_digit() || ('a'..='f').contains(&c))).map(str::len).max().unwrap_or(0)
}

/// S1: a set at the time of the schedule; none before it (the twin).
#[tokio::test]
async fn the_schedule_makes_a_set_at_its_time() {
    let scene = Scene::new(Some(SCHEDULE), 7).await;
    scene.upload(b"first file").await;
    scene.upload(b"second file").await;
    let mut runs = scene.service.runs();
    let (guard, _) = scene.schedule().await;
    assert_eq!(*runs.borrow(), 0, "no set before the time");
    assert!(scene.list().await.is_empty());
    scene.auth.clock().set(AT_MS);
    guarded(runs.wait_for(|count| *count == 1)).await.unwrap();
    let sets = scene.list().await;
    assert_eq!(sets.len(), 1, "{sets:?}");
    assert_eq!(sets[0]["kind"], "scheduled");
    assert_eq!(sets[0]["blobs"], 2);
    guard.end().await;
}

/// S2: the next set copies only the new blobs.
#[tokio::test]
async fn the_next_set_copies_only_new_blobs() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let scene = Scene::new(Some(SCHEDULE), 7).await;
    scene.upload(b"first file").await;
    scene.upload(b"second file").await;
    let mut runs = scene.service.runs();
    let (guard, base) = scene.schedule().await;
    scene.auth.clock().set(AT_MS);
    guarded(runs.wait_for(|count| *count == 1)).await.unwrap();
    scene.upload(b"third file").await;
    guarded(scene.auth.clock().sleeping(base + 1)).await;
    scene.auth.clock().set(AT_MS + DAY_MS);
    guarded(runs.wait_for(|count| *count == 2)).await.unwrap();
    let done = log.named("backup_set_done");
    assert_eq!(done.len(), 2, "{done:?}");
    assert_eq!((done[0].field("copied"), done[0].field("present")), (Some("2"), Some("0")));
    assert_eq!((done[1].field("copied"), done[1].field("present")), (Some("1"), Some("2")));
    guard.end().await;
}

/// S3: one set at a time, and `backup.now` of the second is refused while the first runs.
#[tokio::test]
async fn one_set_at_a_time() {
    let scene = Scene::new(None, 7).await;
    scene.upload(b"first file").await;
    scene.held.hold_next_open();
    let service = scene.service.clone();
    let first = ferrobase_log::spawn(async move { service.run_now(Kind::Manual).await });
    scene.held.open_reached().await;
    let refused = scene.service.run_now(Kind::Manual).await.unwrap_err();
    assert_eq!((refused.code, refused.status), ("backup_running", 409));
    let listing = scene.service.list().await.unwrap_err();
    assert_eq!(listing.code, "backup_running");
    scene.held.release();
    let answer = guarded(first).await.unwrap().unwrap();
    assert_eq!(answer["kind"], "manual");
    assert_eq!(answer["blobsCopied"], 1);
    // The twin: with no set that runs, the next one is made.
    scene.service.run_now(Kind::Manual).await.unwrap();
}

/// S4: `keep = 2` and four runs leave two sealed sets.
#[tokio::test]
async fn keep_n() {
    let scene = Scene::new(None, 2).await;
    scene.upload(b"first file").await;
    for _ in 0..4 {
        scene.service.run_now(Kind::Manual).await.unwrap();
        scene.auth.clock().advance(Duration::from_secs(1));
    }
    let sealed: Vec<_> = scene.sets_on_disk().into_iter().filter(|(_, sealed)| *sealed).collect();
    assert_eq!(sealed.len(), 2, "{sealed:?}");
    assert_eq!(scene.list().await.len(), 2);
}

/// Ruling 1 of the final review: the target belongs to the backup owner id, not to the database id. A new database id
/// (a data step, an unclean stop, `ferrobase data new-id`) keeps the target, and the prune still deletes the older sets.
#[tokio::test]
async fn a_new_database_id_keeps_the_target() {
    let scene = Scene::new(None, 1).await;
    scene.upload(b"first file").await;
    scene.service.run_now(Kind::Manual).await.unwrap();
    let before = scene.auth.database().database_id().unwrap();
    scene.auth.database().with_writer(|conn| ferrobase_data::replace_database_id(conn).unwrap()).unwrap();
    assert_ne!(scene.auth.database().database_id().unwrap(), before);
    scene.auth.clock().advance(Duration::from_secs(1));
    let second = scene.service.run_now(Kind::Manual).await;
    assert!(second.is_ok(), "a new database id keeps the target: {second:?}");
    assert_eq!(second.unwrap()["pruned"], 1, "the set of the old database id is this deployment's own");
    let sealed: Vec<_> = scene.sets_on_disk().into_iter().filter(|(_, sealed)| *sealed).collect();
    assert_eq!(sealed.len(), 1, "{sealed:?}");
    assert_eq!(scene.list().await.len(), 1);
}

/// Lets each task that is ready run (the runtime of a test has one thread).
async fn let_tasks_run() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

/// S5: the stop waits for the set that the schedule runs, and the set is cut at its next blob: it has no seal. A set after
/// the stop is refused. The next service (a next start) deletes the leftover.
#[tokio::test]
async fn the_stop_ends_a_set() {
    let scene = Scene::new(Some(SCHEDULE), 7).await;
    scene.upload(b"first file").await;
    scene.upload(b"second file").await;
    let (guard, _) = scene.schedule().await;
    scene.held.hold_next_open();
    scene.auth.clock().set(AT_MS);
    scene.held.open_reached().await;
    let end = ferrobase_log::spawn(guard.end());
    let_tasks_run().await;
    assert!(!end.is_finished(), "the stop waits for the set that runs");
    scene.held.release();
    guarded(end).await.unwrap();
    let left = scene.sets_on_disk();
    assert_eq!(left.len(), 1, "the set that was cut is on the disk: {left:?}");
    assert!(!left[0].1, "it has no seal: {left:?}");
    assert!(scene.list().await.is_empty(), "no list shows it");
    let refused = scene.service.run_now(Kind::Manual).await.unwrap_err();
    assert_eq!(refused.code, "stopping");
    let next = scene.reopen();
    let answer = next.run_now(Kind::Manual).await.unwrap();
    assert_eq!(answer["pruned"], 1, "the next run deletes the leftover: {answer}");
    let after = scene.sets_on_disk();
    assert_eq!(after.len(), 1, "{after:?}");
    assert!(after[0].1);
    assert_ne!(after[0].0, left[0].0);
}

/// A set that the socket started (`run_now`) is waited for by the stop too, and a `backup.now` after the stop is refused.
#[tokio::test]
async fn the_stop_waits_for_a_socket_set() {
    let scene = Scene::new(None, 7).await;
    scene.upload(b"first file").await;
    scene.upload(b"second file").await;
    let clock: Arc<dyn ferrobase_data::Clock> = Arc::new(scene.auth.clock().clone());
    let guard = start_schedule(&scene.service, clock);
    scene.held.hold_next_open();
    let service = scene.service.clone();
    let socket = ferrobase_log::spawn(async move { BackupOps(service).run(&socket_actor(), "backup.now", json!({})).await });
    scene.held.open_reached().await;
    let end = ferrobase_log::spawn(guard.end());
    let_tasks_run().await;
    assert!(!end.is_finished(), "the stop waits for the set of the socket");
    scene.held.release();
    guarded(end).await.unwrap();
    let cut = guarded(socket).await.unwrap().unwrap_err();
    assert_eq!(cut.code, "backup_failed");
    assert!(scene.sets_on_disk().iter().all(|(_, sealed)| !sealed), "no sealed set");
    let late = BackupOps(scene.service.clone()).run(&socket_actor(), "backup.now", json!({})).await.unwrap_err();
    assert_eq!(late.code, "stopping", "a backup.now after the stop");
}

fn socket_actor() -> ferrobase_auth::Actor {
    ferrobase_auth::Actor::Cli { uid: control::own_uid() }
}

/// A clock whose first wait ends at once, before its time (the contract of `Clock::sleep_until` lets a wait wake early).
struct EarlyWake {
    inner: ferrobase_sync::test_support::TestClock,
    early: AtomicBool,
    /// One permit for each wait that really waits.
    waited: Notify,
}

impl ferrobase_data::Clock for EarlyWake {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn sleep_until(&self, at_ms: i64) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        if self.early.swap(false, Ordering::SeqCst) {
            return Box::pin(async {});
        }
        self.waited.notify_one();
        self.inner.sleep_until(at_ms)
    }
}

/// The schedule reads the clock again after a wait: an early wake makes no set, and the time makes exactly one.
#[tokio::test]
async fn an_early_wake_makes_no_set() {
    let scene = Scene::new(Some(SCHEDULE), 7).await;
    scene.upload(b"first file").await;
    let clock = scene.auth.clock().clone();
    clock.set(AT_MS - 60_000);
    let mut runs = scene.service.runs();
    let early = Arc::new(EarlyWake { inner: clock.clone(), early: AtomicBool::new(true), waited: Notify::new() });
    let guard = start_schedule(&scene.service, early.clone());
    // The task waits again after the early wake: a set before this point would show in the count.
    guarded(early.waited.notified()).await;
    assert_eq!(*runs.borrow(), 0, "an early wake makes no set");
    clock.set(AT_MS);
    guarded(runs.wait_for(|count| *count == 1)).await.unwrap();
    guarded(early.waited.notified()).await;
    assert_eq!(*runs.borrow(), 1, "one set for the time");
    guard.end().await;
}

/// The rule of `backup.dir` holds at each run: a directory that became a link into the live data is refused, and nothing
/// is written there.
#[tokio::test]
async fn a_dir_that_became_a_link_is_refused_at_the_run() {
    let scene = Scene::new(None, 7).await;
    // `<link>/sets`: the link is a parent of the directory, so the check of the root of the target does not see it.
    let link = scene.target.path().join("link");
    let elsewhere = scene.target.path().join("elsewhere");
    private_subdir(&elsewhere);
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    let service = BackupService::open(
        &settings(None, &link.join("sets"), 7),
        scene.auth.data_dir(),
        scene.auth.database().clone(),
        scene.files.clone(),
        scene.auth.auth(),
        &no_env(),
        Some("6".to_string()),
    )
    .unwrap();
    service.run_now(Kind::Manual).await.unwrap();
    assert!(elsewhere.join("sets").is_dir(), "the twin: the set goes where the link led at the start");
    let db = scene.auth.data_dir().join("db");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&db, &link).unwrap();
    let refused = service.run_now(Kind::Manual).await.unwrap_err();
    assert_eq!(refused.code, "backup_failed");
    assert!(!db.join("sets").exists() && !db.join("lock").exists(), "nothing was written in the live db directory");
}

/// `backup.list` of an S3 target works while a set runs (it reads sealed sets only).
#[tokio::test]
async fn an_s3_list_works_while_a_set_runs() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let scene = Scene::new(None, 7).await;
    scene.upload(b"first file").await;
    let server = S3Server::start(Arc::new(scene.auth.clock().clone()), BUCKET, REGION, ACCESS_KEY, S3_SECRET).await;
    let key_text = data_encoding::BASE64URL_NOPAD.encode(&[9_u8; 32]);
    let service = open_s3(&scene, &server, env_with_key(&key_text), &log).await.unwrap();
    let hold = server.hold("PUT");
    let running = service.clone();
    let run = ferrobase_log::spawn(async move { running.run_now(Kind::Manual).await });
    guarded(hold.reached()).await;
    let listed = service.list().await.expect("a list while a set runs");
    assert_eq!(listed["sets"].as_array().unwrap().len(), 0, "the set that runs is not sealed: {listed}");
    hold.release();
    guarded(run).await.unwrap().unwrap();
    assert_eq!(service.list().await.unwrap()["sets"].as_array().unwrap().len(), 1);
}

/// S6: a failed set is one `error` line with the event, the kind and the code, and the next time runs again.
#[tokio::test]
async fn a_failed_set_is_one_error_line() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let scene = Scene::new(Some(SCHEDULE), 7).await;
    let record = scene.upload(b"first file").await;
    scene.held.fail_open_of(&record.hash);
    let mut runs = scene.service.runs();
    let (guard, base) = scene.schedule().await;
    scene.auth.clock().set(AT_MS);
    guarded(runs.wait_for(|count| *count == 1)).await.unwrap();
    let errors: Vec<_> = log.all().into_iter().filter(|event| event.level == tracing::Level::ERROR).collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].message, "a backup failed");
    assert_eq!(errors[0].field("event"), Some("backup_failed"));
    assert_eq!(errors[0].field("kind"), Some("scheduled"));
    assert_eq!(errors[0].field("code"), Some("blob_missing"));
    guarded(scene.auth.clock().sleeping(base + 1)).await;
    scene.auth.clock().set(AT_MS + DAY_MS);
    guarded(runs.wait_for(|count| *count == 2)).await.unwrap();
    for event in log.all() {
        let texts = std::iter::once(event.message.as_str()).chain(event.fields.values().map(String::as_str));
        for text in texts {
            assert!(longest_hex_run(text) <= 12, "a long hash in a log line: {text}");
            assert!(!text.contains(&record.hash));
        }
    }
    let errors = log.all().into_iter().filter(|event| event.level == tracing::Level::ERROR).count();
    assert_eq!(errors, 2, "the second time fails and logs again");
    guard.end().await;
}

const REGION: &str = "eu-test-1";
const BUCKET: &str = "bk-bucket-s7";
const ACCESS_KEY: &str = "AKIAS7TESTID";
const S3_SECRET: &str = "mk-secret-s7-value";

struct FixedSecret;

impl S3Secret for FixedSecret {
    fn generation(&self) -> u64 {
        0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(Some(Zeroizing::new(S3_SECRET.to_string())))
    }
}

/// No S3 secret.
struct NoSecret;

impl S3Secret for NoSecret {
    fn generation(&self) -> u64 {
        0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(None)
    }
}

/// `open_with_secret` on a blocking thread (the probe needs the runtime of the test for the S3 server), with the log of
/// `log` and the S3 target of `server`.
async fn open_s3(scene: &Scene, server: &S3Server, env: EnvValues, log: &Capturing) -> anyhow::Result<Arc<BackupService>> {
    open_s3_with(scene, server, env, log, Some(SCHEDULE), Arc::new(FixedSecret)).await
}

async fn open_s3_with(
    scene: &Scene,
    server: &S3Server,
    env: EnvValues,
    log: &Capturing,
    schedule: Option<&str>,
    secret: Arc<dyn S3Secret>,
) -> anyhow::Result<Arc<BackupService>> {
    let config = S3Config::new(&server.endpoint(), REGION, BUCKET, "pfx", true, ACCESS_KEY).unwrap();
    let settings = BackupSettings {
        schedule: schedule.map(str::to_string),
        target: BackupTargetChoice::S3(Box::new(config)),
        keep: 7,
        s3_keys_unused: false,
    };
    let (data, database, files) = (scene.auth.data_dir().to_path_buf(), scene.auth.database().clone(), scene.files.clone());
    let dispatch = log.dispatch().clone();
    let opening = ferrobase_log::spawn_blocking(move || {
        tracing::dispatcher::with_default(&dispatch, || {
            BackupService::open_with_secret(&settings, &data, database, files, secret, &env, Some("6".into()))
        })
    });
    opening.await.unwrap()
}

/// Ruling 7 of the final review: an S3 target with no schedule does not stop the start when the key or the secret is
/// missing; only `backup.now` and `backup.list` need them then, and they answer with the name of what is missing.
#[tokio::test]
async fn an_s3_target_with_no_schedule_starts_with_no_key() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let scene = Scene::new(None, 7).await;
    let server = S3Server::start(Arc::new(scene.auth.clock().clone()), BUCKET, REGION, ACCESS_KEY, S3_SECRET).await;
    let key_text = data_encoding::BASE64URL_NOPAD.encode(&[9_u8; 32]);

    let service = open_s3_with(&scene, &server, no_env(), &log, None, Arc::new(FixedSecret)).await;
    assert!(service.is_ok(), "no key and no schedule: the start goes on: {:?}", service.err());
    let refused = service.unwrap().run_now(Kind::Manual).await.unwrap_err();
    assert_eq!(refused.code, "backup_not_ready");
    assert!(refused.message.contains("FERROBASE_BACKUP_KEY"), "{}", refused.message);

    let service = open_s3_with(&scene, &server, env_with_key(&key_text), &log, None, Arc::new(NoSecret)).await;
    assert!(service.is_ok(), "no secret and no schedule: the start goes on: {:?}", service.err());
    let refused = service.unwrap().list().await.unwrap_err();
    assert_eq!(refused.code, "backup_not_ready");
    assert!(refused.message.contains("backup.s3.secretAccessKey"), "{}", refused.message);
    assert!(server.keys().is_empty(), "nothing was written");

    // The twin: with a schedule, the missing secret stops the start.
    let error = open_s3_with(&scene, &server, env_with_key(&key_text), &log, Some(SCHEDULE), Arc::new(NoSecret)).await.err();
    assert!(error.is_some_and(|error| format!("{error:#}").contains("backup.s3.secretAccessKey")));
}

/// The service of a start that refused the stored S3 secret: no schedule, and each set names what to do.
#[tokio::test]
async fn a_service_without_the_stored_secret_has_no_schedule() {
    let scene = Scene::new(None, 7).await;
    let config = S3Config::new("http://127.0.0.1:9", REGION, BUCKET, "pfx", true, ACCESS_KEY).unwrap();
    let settings = BackupSettings {
        schedule: Some(SCHEDULE.to_string()),
        target: BackupTargetChoice::S3(Box::new(config)),
        keep: 7,
        s3_keys_unused: false,
    };
    let env = env_with_key(&data_encoding::BASE64URL_NOPAD.encode(&[9_u8; 32]));
    let data = scene.auth.data_dir().to_path_buf();
    let database = scene.auth.database().clone();
    let service = BackupService::without_stored_secret(&settings, &data, database, scene.files.clone(), &env, None).unwrap();
    assert!(!service.has_schedule(), "scheduled backups are off");
    let refused = service.run_now(Kind::Manual).await.unwrap_err();
    assert_eq!(refused.code, "backup_not_ready");
    assert!(refused.message.contains("backup.s3.secretAccessKey"), "{}", refused.message);
}

/// S7: an S3 target needs the key; a 4xx probe stops the start (no value in the message); a 5xx probe warns.
#[tokio::test]
async fn an_s3_target_needs_the_key() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let scene = Scene::new(None, 7).await;
    let server = S3Server::start(Arc::new(scene.auth.clock().clone()), BUCKET, REGION, ACCESS_KEY, S3_SECRET).await;
    let key_text = data_encoding::BASE64URL_NOPAD.encode(&[9_u8; 32]);

    let error = open_s3(&scene, &server, no_env(), &log).await.err().expect("a start with no key stops");
    assert!(format!("{error:#}").contains("FERROBASE_BACKUP_KEY"), "{error:#}");

    server.fail_next("HEAD", 403, 1, "mk-s7-body");
    let error = open_s3(&scene, &server, env_with_key(&key_text), &log).await.err().expect("a refused bucket stops");
    let text = format!("{error:#}");
    for named in [BUCKET, "backup.s3.accessKeyId", "backup.s3.secretAccessKey"] {
        assert!(text.contains(named), "{named}: {text}");
    }
    for value in [S3_SECRET, ACCESS_KEY, key_text.as_str(), "mk-s7-body"] {
        assert!(!text.contains(value), "a value in the message: {text}");
    }
    assert!(log.named("backup_target_unreachable").is_empty(), "a 4xx is not an outage");

    server.fail_next("HEAD", 503, 1, "mk-s7-body");
    open_s3(&scene, &server, env_with_key(&key_text), &log).await.expect("an outage does not stop the start");
    let warned = log.named("backup_target_unreachable");
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0].level, tracing::Level::WARN);

    // The twin: a bucket that answers makes a service that opens with no warning more.
    open_s3(&scene, &server, env_with_key(&key_text), &log).await.expect("a bucket that answers");
    assert_eq!(log.named("backup_target_unreachable").len(), 1);
}

/// The ops of the service in process: the names, the arguments and the answers.
#[tokio::test]
async fn the_ops_run_the_service() {
    let scene = Scene::new(None, 7).await;
    scene.upload(b"first file").await;
    let ops = BackupOps(scene.service.clone());
    assert_eq!(ops.names(), ["backup.now", "backup.list"]);
    let actor = ferrobase_auth::Actor::Cli { uid: control::own_uid() };
    let bad = ops.run(&actor, "backup.now", json!({"x": 1})).await.unwrap_err();
    assert_eq!(bad.code, "invalid_request");
    let now = ops.run(&actor, "backup.now", json!({})).await.unwrap();
    assert_eq!(now["kind"], "manual");
    let list = ops.run(&actor, "backup.list", Value::Null).await.unwrap();
    assert_eq!(list["sets"][0]["id"], now["set"]);
}

/// One request on the control socket of the server on `data`.
async fn control_call(data: &Path, op: &str) -> Value {
    let path = control::socket_path_with(data, &process_home().short_dirs()).unwrap().expect("a control socket");
    let stream = std::os::unix::net::UnixStream::connect(path).unwrap();
    control::call(stream, &json!({"v": 1, "op": op, "args": {}})).await.unwrap()
}

/// S8: a child `serve` answers `backup.now` and `backup.list` on its control socket, and the set is on the disk.
#[tokio::test]
async fn the_control_op() {
    let data = ferrobase_testlog::private_tempdir();
    let target = ferrobase_testlog::private_tempdir();
    let dir = target.path().join("sets");
    let dir_text = dir.to_str().unwrap().to_string();
    let server = common::start_app_with(Path::new(common::EXAMPLE), data.path(), &["--set", &format!("backup.dir={dir_text}")]);
    let made = control_call(data.path(), "backup.now").await;
    assert_eq!(made["ok"], true, "{made}");
    assert_eq!(made["result"]["kind"], "manual", "{made}");
    let set = made["result"]["set"].as_str().unwrap().to_string();
    assert!(dir.join("sets").join(&set).join("seal").is_file(), "the set is sealed in the directory");
    let listed = control_call(data.path(), "backup.list").await;
    assert_eq!(listed["ok"], true, "{listed}");
    let ids: Vec<_> = listed["result"]["sets"].as_array().unwrap().iter().map(|entry| entry["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, vec![set]);
    drop(server);
}
