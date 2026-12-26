//! Task 5 of part 1e-6: the S3 target with encrypted sets and pool (E1 to E6, and the checks of the review).
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure
//! reaches); no random input (a set id and a nonce are random by design: the tests check their form); the test S3 server
//! binds `127.0.0.1:0` and its clock is a `TestClock`; each local directory is a 0700 tempdir.

use bytes::Bytes;
use ferrobase_backup::copy::open_source;
use ferrobase_backup::manifest::{Kind, Manifest, SetId, seal_text};
use ferrobase_backup::parts::{BackupParts, BackupSource};
use ferrobase_backup::s3_target::SETS_MAX_PAGES;
use ferrobase_backup::sealed::{HEADER_LEN, open_file};
use ferrobase_backup::target::{FileSum, LocalTarget, Target};
use ferrobase_backup::writer::{SetReport, SetSource, write_set};
use ferrobase_backup::{BackupError, BackupKey, S3Target};
use ferrobase_data::files::{FileLimits, FileRecord, FileUrlKey, Files, PutFile};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema, TestClock, database_file};
use ferrobase_s3::test_server::S3Server;
use ferrobase_s3::{S3Config, S3Error, S3Secret};
use ferrobase_testlog::Capturing;
use sha2::{Digest as _, Sha256};
use std::future::Future;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

/// The one wait that a failure reaches.
const HANG_GUARD: Duration = Duration::from_secs(60);
const SCHEMA: &str = r#"{"formatVersion": 7, "collections": {}}"#;
const ACCESS_KEY: &str = "AKIATESTBACKUP";
const SECRET: &str = "mk-secret-e5";
const REGION: &str = "eu-test-1";
const BUCKET: &str = "test-bucket";
const PREFIX: &str = "bk";
const AT_MS: i64 = 1_765_681_200_000;
/// The backup owner id of the deployment of the scene.
const OWNER: &str = "00112233445566778899aabbccddeeff";
/// The backup owner id of another deployment.
const FOREIGN: &str = "ffeeddccbbaa99887766554433221100";

async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the wait of the test passed HANG_GUARD")
}

struct FixedSecret;

impl S3Secret for FixedSecret {
    fn generation(&self) -> u64 {
        0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(Some(Zeroizing::new(SECRET.to_string())))
    }
}

/// A part that writes `probe-bytes`.
struct Probe;

impl BackupSource for Probe {
    fn place(&self) -> &Path {
        Path::new("probe/store.bin")
    }

    fn snapshot(&self, out: &mut std::fs::File) -> std::io::Result<()> {
        use std::io::Write as _;
        out.write_all(b"probe-bytes")
    }
}

fn probe_parts() -> BackupParts {
    let mut parts = BackupParts::default();
    parts.register("probe", Arc::new(Probe)).unwrap();
    parts
}

struct UrlKey;

impl FileUrlKey for UrlKey {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

fn key_text(n: u8) -> String {
    data_encoding::BASE64URL_NOPAD.encode(&[n; 32])
}

fn key(n: u8) -> Arc<BackupKey> {
    Arc::new(BackupKey::parse(&key_text(n)).unwrap())
}

/// The 64-byte marker of the first upload.
fn marker() -> Vec<u8> {
    let mut bytes = b"mk-e1".to_vec();
    bytes.resize(64, b'-');
    bytes
}

fn raw_hash(hex: &str) -> [u8; 32] {
    data_encoding::HEXLOWER.decode(hex.as_bytes()).unwrap().try_into().unwrap()
}

fn sha_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

struct Scene {
    _dir: tempfile::TempDir,
    data: PathBuf,
    files: Arc<Files>,
    server: S3Server,
    clock: TestClock,
    key: Arc<BackupKey>,
    target: S3Target,
}

impl Scene {
    async fn new() -> Scene {
        Scene::with_secret(SECRET).await
    }

    async fn with_secret(secret: &str) -> Scene {
        let dir = ferrobase_testlog::private_tempdir();
        let data = dir.path().join("data");
        let db_dir = data.join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        std::fs::set_permissions(&db_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
        let options = Options { durability: Durability::Off, ..Options::default() };
        let db = Arc::new(Database::open(&db_dir, schema, options).unwrap());
        let limits = FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(60), unattached: Duration::from_secs(60) };
        let files = Arc::new(Files::open(&data.join("files"), db, Arc::new(UrlKey), limits, "https://a.example".into()).unwrap());
        let clock = TestClock::at(AT_MS);
        let server = S3Server::start(Arc::new(clock.clone()), BUCKET, REGION, ACCESS_KEY, secret).await;
        let key = key(3);
        let target = Scene::target_of(&server, &clock, &key, &dir.path().join("work"));
        Scene { _dir: dir, data, files, server, clock, key, target }
    }

    fn target_of(server: &S3Server, clock: &TestClock, key: &Arc<BackupKey>, work: &Path) -> S3Target {
        let config = S3Config::new(&server.endpoint(), REGION, BUCKET, PREFIX, true, ACCESS_KEY).unwrap();
        S3Target::new(config, Arc::new(FixedSecret), Arc::new(clock.clone()), key.clone(), work).unwrap()
    }

    async fn upload(&self, bytes: &[u8]) -> FileRecord {
        let (sender, receiver) = mpsc::channel(2);
        sender.try_send(Ok(Bytes::copy_from_slice(bytes))).unwrap();
        drop(sender);
        let put = PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") };
        self.files.put(put, receiver).await.unwrap()
    }

    fn source<'a>(&'a self, parts: &'a BackupParts, at_ms: i64, key_check: Option<String>) -> SetSource<'a> {
        let database = open_source(&database_file(&self.data.join("db"))).unwrap();
        SetSource {
            database,
            files: Some(&self.files),
            parts,
            kind: Kind::Manual,
            at_ms,
            binary: "0.1.0-test",
            schema_version: Some("6"),
            key_check,
            owner: OWNER,
        }
    }

    async fn write_at(&self, at_ms: i64) -> Result<SetReport, BackupError> {
        let parts = probe_parts();
        let cancel = Arc::new(AtomicBool::new(false));
        write_set(&self.target, self.source(&parts, at_ms, Some(self.key.check_hex())), &cancel).await
    }

    async fn write(&self) -> SetReport {
        self.write_at(AT_MS).await.unwrap()
    }

    fn work_files(&self) -> Vec<PathBuf> {
        files_below(self.target.work_dir())
    }

    fn object(&self, key: &str) -> Bytes {
        self.server.object(key).unwrap_or_else(|| panic!("the object {key} exists"))
    }

    fn pool_key(&self, hash: &str) -> String {
        let name = self.key.pool_name(&raw_hash(hash));
        format!("{PREFIX}/blobs/sha256/{}/{}/{name}", &name[0..2], &name[2..4])
    }

    fn set_key(&self, set: &SetId, file: &str) -> String {
        format!("{PREFIX}/sets/{}/{file}", set.as_str())
    }
}

/// Each plain file below `root`.
fn files_below(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// E1: each object of an S3 set but the seal is sealed, holds no plain byte, and the pool names hide the hashes.
#[tokio::test]
async fn an_s3_set_is_encrypted() {
    let scene = Scene::new().await;
    let first = scene.upload(&marker()).await;
    let second = scene.upload(b"second blob, other").await;
    let report = scene.write().await;
    assert_eq!((report.blobs, report.blobs_copied, report.blobs_present), (2, 2, 0));

    let mut expected: Vec<String> =
        ["db.sqlite", "blobs.txt", "parts/probe", "manifest.json", "seal"].iter().map(|file| scene.set_key(&report.set, file)).collect();
    expected.push(scene.pool_key(&first.hash));
    expected.push(scene.pool_key(&second.hash));
    // The owner of the target (the database id), sealed like the other objects.
    expected.push(format!("{PREFIX}/owner"));
    expected.sort();
    assert_eq!(scene.server.keys(), expected);
    assert!(!expected.is_empty());

    for object_key in &expected {
        let bytes = scene.object(object_key);
        if object_key.ends_with("/seal") {
            continue;
        }
        assert_eq!(&bytes[..4], b"FBBK", "{object_key}");
        assert!(bytes.len() > HEADER_LEN, "{object_key}");
        for plain in [marker().as_slice(), b"mk-e1".as_slice(), b"format".as_slice(), b"second blob".as_slice()] {
            assert!(!contains(&bytes, plain), "{object_key} holds plain bytes");
        }
    }
    // The bucket owner cannot test for a known file: no key holds the plain hash.
    for hash in [&first.hash, &second.hash] {
        assert!(!expected.iter().any(|object_key| object_key.contains(hash.as_str())));
    }

    let stored_manifest = scene.object(&scene.set_key(&report.set, "manifest.json"));
    let seal = scene.object(&scene.set_key(&report.set, "seal"));
    assert_eq!(std::str::from_utf8(&seal).unwrap(), seal_text(&stored_manifest));

    let work = ferrobase_testlog::private_tempdir();
    let sealed = work.path().join("manifest.sealed");
    let plain = work.path().join("manifest.json");
    std::fs::write(&sealed, &stored_manifest).unwrap();
    open_file(&scene.key, &format!("{}/manifest.json", report.set.as_str()), &sealed, &plain, 65_536).unwrap();
    let manifest = Manifest::parse(&std::fs::read(&plain).unwrap()).unwrap();
    assert!(manifest.encrypted);
    assert_eq!(manifest.key_check, Some(scene.key.check_hex()));
    assert!(scene.work_files().is_empty());
}

/// A bucket prefix belongs to the database of its first set: a second database id cannot write there, and the refusal
/// changes no object.
#[tokio::test]
async fn a_second_database_cannot_write() {
    let scene = Scene::new().await;
    scene.upload(b"one").await;
    let first = scene.write().await;
    let objects = scene.server.keys();
    let owner = scene.target.get_owner().await.unwrap().expect("the first set recorded its owner");
    assert_eq!(owner, OWNER);

    let error = ferrobase_backup::target::claim_owner(&scene.target, FOREIGN).await.unwrap_err();
    assert!(matches!(error, BackupError::OtherOwner), "{error:?}");
    assert_eq!(scene.server.keys(), objects);

    // A target that another database owns refuses a set before the first object of it.
    let other = Scene::new().await;
    other.upload(b"one").await;
    ferrobase_backup::target::claim_owner(&other.target, FOREIGN).await.unwrap();
    let error = other.write_at(AT_MS).await.unwrap_err();
    assert!(matches!(error, BackupError::OtherOwner), "{error:?}");
    assert_eq!(other.server.keys(), vec![format!("{PREFIX}/owner")]);
    assert!(other.work_files().is_empty());
    // The twin: the first scene writes again.
    let second = scene.write_at(AT_MS + 1_000).await.unwrap();
    assert_ne!(first.set, second.set);
}

/// E2: a second set puts only the new blob and the set files.
#[tokio::test]
async fn only_new_blobs_go_up() {
    let scene = Scene::new().await;
    scene.upload(b"one").await;
    scene.upload(b"two").await;
    let first = scene.write().await;
    assert_eq!(first.blobs_copied, 2);

    scene.upload(b"three").await;
    let before = scene.server.count("PUT");
    let second = scene.write_at(AT_MS + 1_000).await.unwrap();
    assert_eq!((second.blobs, second.blobs_copied, second.blobs_present), (3, 1, 2));
    // One blob, and db.sqlite, blobs.txt, the probe part, manifest.json and seal.
    assert_eq!(scene.server.count("PUT") - before, 1 + 5);
    assert_ne!(first.set, second.set);
}

/// E3: another key, a moved set object and a moved pool blob do not open.
#[tokio::test]
async fn another_key_does_not_open() {
    let scene = Scene::new().await;
    let first = scene.upload(&marker()).await;
    let second = scene.upload(b"second blob, other").await;
    let report = scene.write().await;
    let work = ferrobase_testlog::private_tempdir();

    // The twin: the right key opens both.
    let plain = work.path().join("db.plain");
    let (hash, length) = scene.target.get_set_file(&report.set, "db.sqlite", &plain, 1 << 20).await.unwrap();
    let opened = std::fs::read(&plain).unwrap();
    assert_eq!((hash, length), (sha_hex(&opened), opened.len() as u64));
    assert!(opened.starts_with(b"SQLite format 3"));
    let pool_plain = work.path().join("pool.plain");
    scene.target.pool_get(&first.hash, &pool_plain, 1 << 20).await.unwrap();
    assert_eq!(std::fs::read(&pool_plain).unwrap(), marker());

    // Another key stops at the check value, before any plain byte.
    let other_work = ferrobase_testlog::private_tempdir();
    let other = Scene::target_of(&scene.server, &scene.clock, &key(4), other_work.path());
    let refused = work.path().join("db.refused");
    let error = other.get_set_file(&report.set, "db.sqlite", &refused, 1 << 20).await.unwrap_err();
    assert!(matches!(error, BackupError::WrongKey), "{error:?}");
    assert!(!refused.exists());
    assert!(files_below(other.work_dir()).is_empty());

    // An object of another set, moved to this set's name.
    let other_set = SetId::new(AT_MS + 5_000, Kind::Manual).unwrap();
    scene.server.insert(&scene.set_key(&other_set, "db.sqlite"), scene.object(&scene.set_key(&report.set, "db.sqlite")));
    let moved = work.path().join("db.moved");
    let error = scene.target.get_set_file(&other_set, "db.sqlite", &moved, 1 << 20).await.unwrap_err();
    assert!(matches!(error, BackupError::Tampered), "{error:?}");
    assert!(!moved.exists());

    // A pool blob moved to the key of another hash.
    scene.server.insert(&scene.pool_key(&second.hash), scene.object(&scene.pool_key(&first.hash)));
    let swapped = work.path().join("pool.swapped");
    let error = scene.target.pool_get(&second.hash, &swapped, 1 << 20).await.unwrap_err();
    assert!(matches!(error, BackupError::Tampered), "{error:?}");
    assert!(!swapped.exists());
    assert!(scene.work_files().is_empty());
}

/// Runs a set whose first pool blob PUT answers 500 (the PUTs before it, of the owner and of `db.sqlite`, pass).
async fn failed_set(scene: &Scene) -> BackupError {
    scene.upload(b"first blob").await;
    scene.upload(b"second blob, other").await;
    let owner = scene.server.hold("PUT");
    let database = scene.server.hold("PUT");
    let blob = scene.server.hold("PUT");
    let writing = scene.write_at(AT_MS);
    tokio::pin!(writing);
    tokio::select! {
        () = guard(owner.reached()) => {}
        ended = &mut writing => panic!("the set ended before its owner PUT: {ended:?}"),
    }
    owner.release();
    tokio::select! {
        () = guard(database.reached()) => {}
        ended = &mut writing => panic!("the set ended before its first PUT: {ended:?}"),
    }
    database.release();
    tokio::select! {
        () = guard(blob.reached()) => {}
        ended = &mut writing => panic!("the set ended before its second PUT: {ended:?}"),
    }
    scene.server.fail_next("PUT", 500, 1, "mk-e4");
    blob.release();
    guard(&mut writing).await.unwrap_err()
}

/// E4: a failed put leaves a set with no seal and an empty work directory.
#[tokio::test]
async fn a_failed_put_leaves_no_seal() {
    let scene = Scene::new().await;
    let error = failed_set(&scene).await;
    assert!(matches!(error, BackupError::S3 { code: "status", status: Some(500) }), "{error:?}");
    let sets = scene.target.sets().await.unwrap();
    assert_eq!(sets.len(), 1);
    assert!(!sets[0].1, "the set has no seal");
    assert!(scene.server.keys().iter().all(|object_key| !object_key.ends_with("/seal")));
    assert!(!scene.server.keys().is_empty());
    assert!(scene.work_files().is_empty());
}

fn assert_clean(what: &str, text: &str) {
    for forbidden in ["mk-e4", "X-Amz-", SECRET, key_text(3).as_str(), ACCESS_KEY] {
        assert!(!text.contains(forbidden), "{what} holds {forbidden}: {text}");
    }
}

/// E5: no secret reaches an error, a `Debug` text or a log line.
#[tokio::test]
async fn no_secret_leaks() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let scene = Scene::new().await;
    let error = failed_set(&scene).await;
    assert_clean("the error text", &error.to_string());
    assert_clean("the error debug text", &format!("{error:?}"));
    assert_clean("the target debug text", &format!("{:?}", scene.target));
    assert_clean("the description", &scene.target.describe());
    // The twin: the credential is on the wire, so only the texts of the target are clean.
    assert!(scene.server.last_query().expect("a query").contains("X-Amz-"));
    let events = log.all();
    for event in &events {
        assert_clean("a log line", &format!("{event:?}"));
    }
}

/// E6: a set whose key check is not the check of the key of the target stops before any request.
#[tokio::test]
async fn no_key_no_request() {
    let scene = Scene::new().await;
    scene.upload(b"one").await;
    let parts = probe_parts();
    let cancel = Arc::new(AtomicBool::new(false));
    let other = key(4).check_hex();
    assert_ne!(other, scene.key.check_hex());
    let error = write_set(&scene.target, scene.source(&parts, AT_MS, Some(other)), &cancel).await.unwrap_err();
    assert!(matches!(error, BackupError::WrongKey), "{error:?}");
    assert_eq!(scene.server.count("PUT"), 0);
    assert!(scene.server.seen().is_empty());
}

/// The `keyCheck` of the manifest is the check of the key of the target, also when the caller gives none.
#[tokio::test]
async fn the_manifest_names_the_key_of_the_target() {
    let scene = Scene::new().await;
    scene.upload(b"one").await;
    assert_eq!(scene.target.key_check(), Some(scene.key.check_hex()));
    let parts = probe_parts();
    let cancel = Arc::new(AtomicBool::new(false));
    let report = write_set(&scene.target, scene.source(&parts, AT_MS, None), &cancel).await.unwrap();
    let work = ferrobase_testlog::private_tempdir();
    let (sealed, plain) = (work.path().join("m.sealed"), work.path().join("m.json"));
    std::fs::write(&sealed, scene.object(&scene.set_key(&report.set, "manifest.json"))).unwrap();
    open_file(&scene.key, &format!("{}/manifest.json", report.set.as_str()), &sealed, &plain, 65_536).unwrap();
    let manifest = Manifest::parse(&std::fs::read(&plain).unwrap()).unwrap();
    assert_eq!(manifest.key_check, Some(scene.key.check_hex()));
    // The twin: a local target has no key.
    let local_dir = ferrobase_testlog::private_tempdir();
    assert_eq!(LocalTarget::open(&local_dir.path().join("t")).unwrap().key_check(), None);
}

/// Two targets on one `work` do not remove the temp files of each other; a spool whose owner is gone is removed; a
/// dropped target removes its own.
#[tokio::test]
async fn targets_share_a_work_directory_safely() {
    let scene = Scene::new().await;
    let work = scene._dir.path().join("work");
    let first_file = scene.target.work_dir().join("in-flight.tmp");
    std::fs::write(&first_file, b"temp of the first target").unwrap();

    // A spool that a dead process left: its lock file is not held.
    let stale_id = "0".repeat(24);
    std::fs::create_dir_all(work.join(&stale_id).join("spool")).unwrap();
    std::fs::write(work.join(&stale_id).join("old.tmp"), b"old").unwrap();
    std::fs::write(work.join(format!("{stale_id}.lock")), b"").unwrap();

    let second = Scene::target_of(&scene.server, &scene.clock, &scene.key, &work);
    assert_ne!(second.work_dir(), scene.target.work_dir());
    assert!(first_file.exists(), "the second target removed a file of the first");
    assert!(!work.join(&stale_id).exists(), "a stale spool stays");
    assert!(!work.join(format!("{stale_id}.lock")).exists());

    let second_dir = second.work_dir().to_path_buf();
    assert!(second_dir.is_dir());
    drop(second);
    assert!(!second_dir.exists(), "a dropped target leaves its spool");
    assert!(first_file.exists());
}

/// A service that lists for ever ends in an error after a bounded number of pages.
#[tokio::test]
async fn an_endless_list_ends_in_an_error() {
    let scene = Scene::new().await;
    scene.server.endless_list(|n| format!("{PREFIX}/sets/20250101T000000Z-manual-{n:08x}/seal"));
    let error = guard(scene.target.sets()).await.unwrap_err();
    assert!(matches!(error, BackupError::S3 { code: "bad_answer", .. }), "{error:?}");
    assert_eq!(scene.server.count("LIST"), SETS_MAX_PAGES);
}

/// A page of only stray names is not the end of the pool.
#[tokio::test]
async fn a_page_of_strays_is_not_the_end_of_the_pool() {
    let scene = Scene::new().await;
    let first = scene.upload(b"one").await;
    let second = scene.upload(b"two").await;
    scene.write().await;
    for n in 0..1_000 {
        scene.server.insert(&format!("{PREFIX}/blobs/sha256/00/00/x{n:04}"), Bytes::from_static(b"1"));
    }
    let mut names = vec![scene.key.pool_name(&raw_hash(&first.hash)), scene.key.pool_name(&raw_hash(&second.hash))];
    names.sort();
    assert!(names.iter().all(|name| &name[0..4] != "0000"));
    assert_eq!(scene.target.pool_page(None).await.unwrap(), names);
}

/// A missing manifest is the same error on both targets.
#[tokio::test]
async fn a_missing_manifest_is_the_same_error_on_both_targets() {
    let scene = Scene::new().await;
    let missing = SetId::new(AT_MS + 9_000, Kind::Manual).unwrap();
    let local_dir = ferrobase_testlog::private_tempdir();
    let local = LocalTarget::open(&local_dir.path().join("t")).unwrap();
    let on_s3 = scene.target.get_manifest_stored(&missing).await.unwrap_err();
    let on_disk = local.get_manifest_stored(&missing).await.unwrap_err();
    assert!(matches!(on_disk, BackupError::Io(std::io::ErrorKind::NotFound)), "{on_disk:?}");
    assert!(matches!(on_s3, BackupError::Io(std::io::ErrorKind::NotFound)), "{on_s3:?}");
}

/// A file that changed after its hash was taken is not stored (the carried rule of the local target).
#[tokio::test]
async fn a_changed_file_is_not_stored() {
    let scene = Scene::new().await;
    let work = ferrobase_testlog::private_tempdir();
    let from = work.path().join("probe.bin");
    std::fs::write(&from, b"probe-bytes").unwrap();
    let set = SetId::new(AT_MS, Kind::Manual).unwrap();
    let wrong = FileSum { sha256: sha_hex(b"other bytes"), bytes: 11 };
    let error = scene.target.put_set_file(&set, "blobs.txt", &from, &wrong).await.unwrap_err();
    assert!(matches!(error, BackupError::FileChanged), "{error:?}");
    let short = FileSum { sha256: sha_hex(b"probe-bytes"), bytes: 3 };
    let error = scene.target.put_set_file(&set, "blobs.txt", &from, &short).await.unwrap_err();
    assert!(matches!(error, BackupError::FileChanged), "{error:?}");
    assert_eq!(scene.server.count("PUT"), 0);
    assert!(scene.work_files().is_empty());
    // The twin: the right facts store it.
    let right = FileSum { sha256: sha_hex(b"probe-bytes"), bytes: 11 };
    scene.target.put_set_file(&set, "blobs.txt", &from, &right).await.unwrap();
    assert_eq!(scene.server.count("PUT"), 1);
}

/// Ruling 2 of the final review: a new backup key on the prefix of the old one is refused with a clear message (a new key
/// needs a new prefix), and writes nothing.
#[tokio::test]
async fn a_new_key_on_the_old_prefix_is_refused() {
    let scene = Scene::new().await;
    scene.upload(b"one").await;
    scene.write().await;
    let objects = scene.server.keys();
    let other_work = ferrobase_testlog::private_tempdir();
    let other = Scene::target_of(&scene.server, &scene.clock, &key(4), other_work.path());
    let parts = probe_parts();
    let cancel = Arc::new(AtomicBool::new(false));
    let error = write_set(&other, scene.source(&parts, AT_MS + 1_000, Some(key(4).check_hex())), &cancel).await.unwrap_err();
    assert!(matches!(error, BackupError::OtherKey), "{error:?}");
    assert_eq!(error.to_string(), "this target was sealed with another backup key; use the old key or a new prefix");
    assert_eq!(scene.server.keys(), objects);
    // The twin: the old key writes again.
    scene.write_at(AT_MS + 2_000).await.unwrap();
}

/// Ruling 6 of the final review: a blob upload reads the stop flag between its chunks; a set flag stores nothing.
#[tokio::test]
async fn a_blob_upload_stops_at_the_flag() {
    let scene = Scene::new().await;
    let work = ferrobase_testlog::private_tempdir();
    let from = work.path().join("blob.bin");
    let bytes = vec![7_u8; 200 * 1024];
    std::fs::write(&from, &bytes).unwrap();
    let hash = sha_hex(&bytes);
    let stop = Arc::new(AtomicBool::new(true));
    let error = scene.target.pool_put(&hash, &from, &stop).await.unwrap_err();
    assert!(matches!(error, BackupError::Cancelled), "{error:?}");
    assert!(!scene.target.pool_has(&hash).await.unwrap());
    assert!(scene.work_files().is_empty());
    // The twin: with no stop the blob is stored.
    scene.target.pool_put(&hash, &from, &Arc::new(AtomicBool::new(false))).await.unwrap();
    assert!(scene.target.pool_has(&hash).await.unwrap());
}

/// The lists: sets with their seals, the pool names (not hashes) in order, a name that is not ours is skipped, and a
/// delete takes the seal first.
#[tokio::test]
async fn lists_and_deletes_by_name() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let scene = Scene::new().await;
    let first = scene.upload(b"one").await;
    let second = scene.upload(b"two").await;
    let report = scene.write().await;
    scene.server.insert(&format!("{PREFIX}/sets/not-a-set/x"), Bytes::from_static(b"1"));
    scene.server.insert(&format!("{PREFIX}/blobs/sha256/aa/bb/not-a-hash"), Bytes::from_static(b"1"));
    scene.server.insert(&format!("{PREFIX}/blobs/sha256/aa/cc/{}", "d".repeat(64)), Bytes::from_static(b"1"));

    assert_eq!(scene.target.sets().await.unwrap(), vec![(report.set.clone(), true)]);
    let mut names = vec![scene.key.pool_name(&raw_hash(&first.hash)), scene.key.pool_name(&raw_hash(&second.hash))];
    names.sort();
    assert_eq!(scene.target.pool_page(None).await.unwrap(), names);
    // One stray set name, and two stray pool names (not a hash, and parts that disagree with the hash): one summary line for
    // each list, with the count.
    let strays = log.named("backup_stray_name");
    assert_eq!(strays.len(), 2, "{strays:?}");
    assert_eq!((strays[0].field("count"), strays[1].field("count")), (Some("1"), Some("2")), "{strays:?}");
    for stray in &strays {
        let text = format!("{stray:?}");
        assert!(!text.contains("not-a-set") && !text.contains("not-a-hash") && !text.contains("dddd"), "{text}");
    }
    assert_eq!(scene.target.pool_page(Some(&names[0])).await.unwrap(), vec![names[1].clone()]);
    assert_eq!(scene.target.pool_name_of(&first.hash).unwrap(), scene.key.pool_name(&raw_hash(&first.hash)));
    assert!(scene.target.pool_has(&first.hash).await.unwrap());

    scene.target.pool_delete(&names[0]).await.unwrap();
    assert_eq!(scene.target.pool_page(None).await.unwrap(), vec![names[1].clone()]);

    let deletes_before = scene.server.seen().iter().filter(|seen| seen.method == "DELETE").count();
    scene.target.delete_set(&report.set).await.unwrap();
    let deleted: Vec<String> =
        scene.server.seen().into_iter().filter(|seen| seen.method == "DELETE").skip(deletes_before).map(|seen| seen.key).collect();
    assert_eq!(deleted.first().map(String::as_str), Some(scene.set_key(&report.set, "seal").as_str()));
    assert_eq!(deleted.len(), 5);
    assert!(scene.server.keys().iter().all(|object_key| !object_key.contains(report.set.as_str())));
    assert!(scene.target.sets().await.unwrap().is_empty());
    assert!(scene.target.get_seal(&report.set).await.unwrap().is_none());
}

/// The seal and the stored manifest are read as stored.
#[tokio::test]
async fn seal_and_manifest_read_back() {
    let scene = Scene::new().await;
    scene.upload(b"one").await;
    let report = scene.write().await;
    let stored = scene.target.get_manifest_stored(&report.set).await.unwrap();
    assert_eq!(stored, scene.object(&scene.set_key(&report.set, "manifest.json")).to_vec());
    assert_eq!(scene.target.get_seal(&report.set).await.unwrap(), Some(seal_text(&stored)));
    let missing = SetId::new(AT_MS + 9_000, Kind::Manual).unwrap();
    assert_eq!(scene.target.get_seal(&missing).await.unwrap(), None);
    assert!(scene.target.probe().await.is_ok());
    assert!(scene.target.encrypted());
    assert_eq!(scene.target.describe(), format!("s3 {} {BUCKET} {PREFIX}", scene.server.endpoint()));
}
