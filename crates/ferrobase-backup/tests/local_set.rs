//! Task 3 of part 1e-6: the local target and the set writer.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure
//! reaches); no random input (a set id has a random part: the tests check its form); each root is a 0700 tempdir; a held
//! store step is a `Notify` pair that the test releases.

use bytes::Bytes;
use ferrobase_backup::BackupError;
use ferrobase_backup::copy::{Pacer, open_source};
use ferrobase_backup::manifest::{Kind, Manifest, SetId, seal_text};
use ferrobase_backup::parts::{BackupParts, BackupSource};
use ferrobase_backup::target::{FileSum, LocalTarget, Target};
use ferrobase_backup::writer::{SetReport, SetSource, write_set};
use ferrobase_data::files::{
    BlobStore, BlobStream, ByteRange, FileLimits, FileRecord, FileUrlKey, Files, LocalBlobs, PresignGet, PutFile, StoreFuture,
    StoreIdentity, TempBlob,
};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema, database_file};
use sha2::{Digest as _, Sha256};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};

/// The one wait that a failure reaches.
const HANG_GUARD: Duration = Duration::from_secs(60);
const SCHEMA: &str = r#"{"formatVersion": 6, "collections": {}}"#;
const AT_MS: i64 = 1_765_681_200_000;
/// The backup owner id of the deployment of the scene.
const OWNER: &str = "00112233445566778899aabbccddeeff";
/// The backup owner id of another deployment.
const FOREIGN: &str = "ffeeddccbbaa99887766554433221100";

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

struct NoPause;

impl Pacer for NoPause {
    fn busy_wait(&self) {}
}

/// A store that counts each `open`, can hold its next `open`, and can give `NotFound` for one hash.
#[derive(Debug)]
struct HeldStore {
    inner: LocalBlobs,
    opens: Mutex<Vec<String>>,
    hold: AtomicBool,
    reached: Notify,
    release: Notify,
    missing: Mutex<Option<String>>,
}

impl HeldStore {
    fn at(root: &Path) -> Arc<HeldStore> {
        Arc::new(HeldStore {
            inner: LocalBlobs::at(root).unwrap(),
            opens: Mutex::new(Vec::new()),
            hold: AtomicBool::new(false),
            reached: Notify::new(),
            release: Notify::new(),
            missing: Mutex::new(None),
        })
    }

    fn open_count(&self) -> usize {
        self.opens.lock().unwrap().len()
    }

    fn hold_next_open(&self) {
        self.hold.store(true, Ordering::SeqCst);
    }

    async fn open_reached(&self) {
        tokio::time::timeout(HANG_GUARD, self.reached.notified()).await.expect("the open is reached");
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
        self.opens.lock().unwrap().push(hash.to_string());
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

/// A part that writes `probe-bytes`.
struct Probe;

impl BackupSource for Probe {
    fn place(&self) -> &Path {
        Path::new("probe/store.bin")
    }

    fn snapshot(&self, out: &mut std::fs::File) -> io::Result<()> {
        use std::io::Write as _;
        out.write_all(b"probe-bytes")
    }
}

/// A part that fails.
struct Failing;

impl BackupSource for Failing {
    fn place(&self) -> &Path {
        Path::new("failing.bin")
    }

    fn snapshot(&self, _out: &mut std::fs::File) -> io::Result<()> {
        Err(io::Error::other("a path /secret/place"))
    }
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn private_subdir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

struct Scene {
    dir: tempfile::TempDir,
    data: PathBuf,
    files: Arc<Files>,
    held: Arc<HeldStore>,
    target: LocalTarget,
}

impl Scene {
    fn new() -> Scene {
        let dir = private_dir();
        let data = dir.path().join("data");
        let db_dir = data.join("db");
        private_subdir(&db_dir);
        let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
        let options = Options { durability: Durability::Off, ..Options::default() };
        let db = Arc::new(Database::open(&db_dir, schema, options).unwrap());
        let limits = FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(60), unattached: Duration::from_secs(60) };
        let files_root = data.join("files");
        let files = Files::open(&files_root, db, Arc::new(Key), limits, "https://a.example".into()).unwrap();
        let held = HeldStore::at(&files_root);
        let files = Arc::new(files.with_store(held.clone()));
        let target = LocalTarget::open(&dir.path().join("target")).unwrap();
        Scene { dir, data, files, held, target }
    }

    fn target_root(&self) -> PathBuf {
        self.dir.path().join("target")
    }

    async fn upload(&self, bytes: &'static [u8]) -> FileRecord {
        let (sender, receiver) = mpsc::channel(2);
        sender.try_send(Ok(Bytes::from_static(bytes))).unwrap();
        drop(sender);
        let put = PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") };
        self.files.put(put, receiver).await.unwrap()
    }

    fn source<'a>(&'a self, parts: &'a BackupParts) -> SetSource<'a> {
        let database = open_source(&database_file(&self.data.join("db"))).unwrap();
        SetSource {
            database,
            files: Some(&self.files),
            parts,
            kind: Kind::Manual,
            at_ms: AT_MS,
            binary: "0.1.0-test",
            schema_version: Some("6"),
            key_check: None,
            owner: OWNER,
        }
    }

    async fn write(&self, parts: &BackupParts) -> Result<SetReport, BackupError> {
        let cancel = Arc::new(AtomicBool::new(false));
        write_set(&self.target, self.source(parts), &cancel).await
    }
}

fn probe_parts() -> BackupParts {
    let mut parts = BackupParts::default();
    parts.register("probe", Arc::new(Probe)).unwrap();
    parts
}

fn sha_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

/// Each path below `root` (files only), relative, sorted; and the modes of each entry.
fn walk(root: &Path) -> Vec<String> {
    fn visit(dir: &Path, root: &Path, out: &mut Vec<String>, modes: &mut Vec<(String, u32, bool)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let relative = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            modes.push((relative.clone(), meta.permissions().mode() & 0o777, meta.is_dir()));
            if meta.is_dir() {
                visit(&path, root, out, modes);
            } else {
                out.push(relative);
            }
        }
    }
    let mut out = Vec::new();
    let mut modes = Vec::new();
    visit(root, root, &mut out, &mut modes);
    for (relative, mode, is_dir) in modes {
        let want = if is_dir { 0o700 } else { 0o600 };
        assert_eq!(mode, want, "mode of {relative}");
    }
    out.sort();
    out
}

async fn only_set(target: &LocalTarget) -> (SetId, bool) {
    let sets = target.sets().await.unwrap();
    assert_eq!(sets.len(), 1, "{sets:?}");
    sets.into_iter().next().unwrap()
}

fn expected_set_files(id: &SetId, hashes: &[&str]) -> Vec<String> {
    let id = id.as_str();
    let mut expected = vec![
        "lock".to_string(),
        "owner".to_string(),
        format!("sets/{id}/db.sqlite"),
        format!("sets/{id}/blobs.txt"),
        format!("sets/{id}/manifest.json"),
        format!("sets/{id}/parts/probe"),
        format!("sets/{id}/seal"),
    ];
    for hash in hashes {
        expected.push(format!("blobs/sha256/{}/{}/{hash}", &hash[0..2], &hash[2..4]));
    }
    expected.sort();
    expected
}

fn sorted_hashes(records: &[&FileRecord]) -> Vec<String> {
    let mut hashes: Vec<String> = records.iter().map(|record| record.hash.clone()).collect();
    hashes.sort();
    hashes.dedup();
    hashes
}

/// W1: a set holds the database, the blobs and the parts, each with its hash, and the seal comes from the stored manifest.
#[tokio::test]
async fn a_set_holds_the_database_the_blobs_and_the_parts() {
    let scene = Scene::new();
    let first = scene.upload(b"first blob").await;
    let second = scene.upload(b"second blob, other").await;
    let twin = scene.upload(b"first blob").await;
    assert_eq!(first.hash, twin.hash);

    let report = scene.write(&probe_parts()).await.unwrap();
    assert_eq!((report.blobs, report.blobs_copied, report.blobs_present), (2, 2, 0));
    assert_eq!(report.set.kind(), Kind::Manual);
    assert!(report.set.as_str().starts_with("20251214T030000Z-manual-"));

    let hashes = sorted_hashes(&[&first, &second]);
    let hash_refs: Vec<&str> = hashes.iter().map(String::as_str).collect();
    let files = walk(&scene.target_root());
    assert_eq!(files, expected_set_files(&report.set, &hash_refs));
    assert_eq!(only_set(&scene.target).await, (report.set.clone(), true));

    let set_dir = scene.target_root().join("sets").join(report.set.as_str());
    assert_eq!(std::fs::read_to_string(set_dir.join("blobs.txt")).unwrap(), format!("{}\n{}\n", hashes[0], hashes[1]));
    for (record, bytes) in [(&first, &b"first blob"[..]), (&second, &b"second blob, other"[..])] {
        let pool = scene.target_root().join("blobs/sha256").join(&record.hash[0..2]).join(&record.hash[2..4]).join(&record.hash);
        assert_eq!(std::fs::read(pool).unwrap(), bytes);
    }

    let stored = std::fs::read(set_dir.join("manifest.json")).unwrap();
    let manifest = Manifest::parse(&stored).unwrap();
    assert_eq!(manifest.id, report.set);
    assert_eq!(manifest.kind, Kind::Manual);
    assert_eq!(manifest.at, AT_MS);
    assert_eq!(manifest.binary, "0.1.0-test");
    assert_eq!(manifest.schema_version.as_deref(), Some("6"));
    assert!(!manifest.encrypted);
    assert_eq!(manifest.key_check, None);
    assert_eq!(manifest.database_id.len(), 16);
    assert_eq!(manifest.owner, OWNER);
    let names: Vec<&str> = manifest.parts.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, vec!["db.sqlite", "blobs.txt", "parts/probe"]);
    for entry in &manifest.parts {
        let bytes = std::fs::read(set_dir.join(&entry.name)).unwrap();
        assert_eq!(entry.sha256, sha_hex(&bytes), "{}", entry.name);
        assert_eq!(entry.bytes, bytes.len() as u64, "{}", entry.name);
    }
    assert_eq!(manifest.part("blobs.txt").unwrap().count, Some(2));
    assert_eq!(std::fs::read(set_dir.join("parts/probe")).unwrap(), b"probe-bytes");
    assert_eq!(std::fs::read_to_string(set_dir.join("seal")).unwrap(), seal_text(&stored));
    assert_eq!(manifest.blob_bytes, (b"first blob".len() + b"second blob, other".len()) as u64);

    let copy = open_source(&set_dir.join("db.sqlite")).unwrap();
    let rows: i64 = copy.query_row("SELECT COUNT(*) FROM _files", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 3);
    assert!(std::fs::read_dir(scene.target.work_dir()).unwrap().next().is_none());
}

/// W2: a second set copies only the new blob.
#[tokio::test]
async fn only_new_blobs_are_copied() {
    let scene = Scene::new();
    scene.upload(b"one").await;
    scene.upload(b"two").await;
    let first = scene.write(&probe_parts()).await.unwrap();
    assert_eq!(first.blobs_copied, 2);
    assert_eq!(scene.held.open_count(), 2);

    scene.upload(b"three").await;
    let second = scene.write(&probe_parts()).await.unwrap();
    assert_eq!((second.blobs, second.blobs_copied, second.blobs_present), (3, 1, 2));
    assert_eq!(scene.held.open_count(), 3);
    assert_ne!(first.set, second.set);
    let mut want = vec![(first.set.clone(), true), (second.set.clone(), true)];
    want.sort();
    assert_eq!(scene.target.sets().await.unwrap(), want);
}

/// W3: the sweep waits for the set, so no blob that the copy names goes while the set reads blobs.
#[tokio::test]
async fn the_sweep_waits_for_the_set() {
    let scene = Scene::new();
    let first = scene.upload(b"alpha blob").await;
    let second = scene.upload(b"beta blob, other").await;
    let mut ordered = [first, second];
    ordered.sort_by(|left, right| left.hash.cmp(&right.hash));
    let [early, late] = ordered;

    scene.held.hold_next_open();
    let parts = probe_parts();
    let set = {
        let cancel = Arc::new(AtomicBool::new(false));
        let source = scene.source(&parts);
        let target = &scene.target;
        let writing = write_set(target, source, &cancel);
        tokio::pin!(writing);
        // Run the set until the first blob read is held.
        tokio::select! {
            () = scene.held.open_reached() => {}
            ended = &mut writing => panic!("the set ended before the hold: {ended:?}"),
        }
        scene.files.delete_unattached(&late.id).unwrap();
        let mut waits = scene.files.sweep_waits();
        let sweeper = ferrobase_spawn::spawn({
            let files = scene.files.clone();
            async move { files.sweep().await }
        });
        // The sweep reports that it waits for the hold; the blob is still in the store at that point.
        tokio::time::timeout(HANG_GUARD, waits.wait_for(|count| *count == 1)).await.expect("the sweep waits").unwrap();
        assert!(scene.held.inner.exists(&late.hash).await.unwrap());
        scene.held.release();
        let report = tokio::time::timeout(HANG_GUARD, &mut writing).await.expect("the set ends").unwrap();
        let swept = tokio::time::timeout(HANG_GUARD, sweeper).await.expect("the sweep ends").unwrap().unwrap();
        assert_eq!(swept, 1);
        report
    };
    assert_eq!(set.blobs, 2);
    for record in [&early, &late] {
        let pool = scene.target_root().join("blobs/sha256").join(&record.hash[0..2]).join(&record.hash[2..4]).join(&record.hash);
        assert!(pool.is_file(), "{}", record.hash);
    }
    assert!(!scene.held.inner.exists(&late.hash).await.unwrap());
    assert!(scene.held.inner.exists(&early.hash).await.unwrap());
}

/// The owner is checked again just before the seal: a target that another database took while the set copied its blobs gets
/// no seal from this set.
#[tokio::test]
async fn the_owner_is_checked_again_before_the_seal() {
    let scene = Scene::new();
    scene.upload(b"alpha blob").await;
    scene.held.hold_next_open();
    let parts = probe_parts();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = scene.source(&parts);
    let writing = write_set(&scene.target, source, &cancel);
    tokio::pin!(writing);
    tokio::select! {
        () = scene.held.open_reached() => {}
        ended = &mut writing => panic!("the set ended before the hold: {ended:?}"),
    }
    std::fs::write(scene.target_root().join("owner"), FOREIGN).unwrap();
    scene.held.release();
    let error = tokio::time::timeout(HANG_GUARD, &mut writing).await.expect("the set ends").unwrap_err();
    assert!(matches!(error, BackupError::OtherOwner), "{error:?}");
    assert!(!only_set(&scene.target).await.1, "the set has no seal");
}

/// The twin of W3: with no set, the same delete and sweep remove the blob.
#[tokio::test]
async fn the_sweep_runs_without_a_set() {
    let scene = Scene::new();
    let record = scene.upload(b"alone").await;
    scene.files.delete_unattached(&record.id).unwrap();
    let waits = scene.files.sweep_waits();
    assert_eq!(tokio::time::timeout(HANG_GUARD, scene.files.sweep()).await.expect("the sweep ends").unwrap(), 1);
    assert!(!scene.held.inner.exists(&record.hash).await.unwrap());
    // The twin of the wait of W3: with no hold the sweep did not wait.
    assert_eq!(*waits.borrow(), 0);
}

/// A directory of the root that is a link is refused at the open, and a set directory or `parts/` that became a link is
/// refused at each use, so no file is written or read outside the root.
#[tokio::test]
async fn a_linked_directory_is_refused() {
    let dir = private_dir();
    let outside = dir.path().join("outside");
    private_subdir(&outside);
    for name in ["sets", "blobs"] {
        let root = dir.path().join(format!("root-{name}"));
        private_subdir(&root);
        std::os::unix::fs::symlink(&outside, root.join(name)).unwrap();
        assert!(matches!(LocalTarget::open(&root), Err(BackupError::UnsafeTarget)), "{name}");
    }
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none());

    let root = dir.path().join("target");
    let target = LocalTarget::open(&root).unwrap();
    let id = SetId::new(AT_MS, Kind::Manual).unwrap();
    let from = target.work_dir().join("from");
    std::fs::write(&from, b"content").unwrap();
    let sum = FileSum { sha256: sha_hex(b"content"), bytes: 7 };
    target.put_set_file(&id, "db.sqlite", &from, &sum).await.unwrap();

    std::os::unix::fs::symlink(&outside, root.join("sets").join(id.as_str()).join("parts")).unwrap();
    assert!(matches!(target.put_set_file(&id, "parts/x", &from, &sum).await, Err(BackupError::UnsafeTarget)));
    let to = target.work_dir().join("to");
    assert!(matches!(target.get_set_file(&id, "parts/x", &to, 100).await, Err(BackupError::UnsafeTarget)));
    // The twin: a real file of the set is still read.
    target.get_set_file(&id, "db.sqlite", &to, 100).await.unwrap();

    std::fs::remove_dir_all(root.join("sets").join(id.as_str())).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("sets").join(id.as_str())).unwrap();
    assert!(matches!(target.put_set_file(&id, "db.sqlite", &from, &sum).await, Err(BackupError::UnsafeTarget)));
    assert!(matches!(target.put_seal(&id, "sha256:abc\n").await, Err(BackupError::UnsafeTarget)));
    assert!(matches!(target.get_seal(&id).await, Err(BackupError::UnsafeTarget)));
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
}

/// W4: a failed set has no seal and leaves no work file.
#[tokio::test]
async fn a_failure_leaves_no_seal() {
    let scene = Scene::new();
    let first = scene.upload(b"alpha blob").await;
    let second = scene.upload(b"beta blob, other").await;
    let hashes = sorted_hashes(&[&first, &second]);
    scene.held.fail_open_of(&hashes[1]);
    let failure = scene.write(&probe_parts()).await.unwrap_err();
    assert!(matches!(&failure, BackupError::BlobMissing { hash12 } if *hash12 == hashes[1][..12]), "{failure:?}");
    let (_, sealed) = only_set(&scene.target).await;
    assert!(!sealed);
    assert!(std::fs::read_dir(scene.target.work_dir()).unwrap().next().is_none());

    let scene = Scene::new();
    let first = scene.upload(b"alpha blob").await;
    let second = scene.upload(b"beta blob, other").await;
    let hashes = sorted_hashes(&[&first, &second]);
    let path = scene.held.inner.path_of(&hashes[0]).unwrap();
    std::fs::write(path, b"other bytes").unwrap();
    let failure = scene.write(&probe_parts()).await.unwrap_err();
    assert!(matches!(&failure, BackupError::BlobCorrupt { hash12 } if *hash12 == hashes[0][..12]), "{failure:?}");
    let (_, sealed) = only_set(&scene.target).await;
    assert!(!sealed);
    assert!(std::fs::read_dir(scene.target.work_dir()).unwrap().next().is_none());
    // The corrupt blob never entered the pool.
    let pool = scene.target_root().join("blobs/sha256").join(&hashes[0][0..2]).join(&hashes[0][2..4]).join(&hashes[0]);
    assert!(!pool.exists());
}

/// A part that fails gives `PartFailed` with its name, and no text of the I/O error.
#[tokio::test]
async fn a_failing_part_has_no_seal() {
    let scene = Scene::new();
    scene.upload(b"alpha blob").await;
    let mut parts = BackupParts::default();
    parts.register("failing", Arc::new(Failing)).unwrap();
    let failure = scene.write(&parts).await.unwrap_err();
    assert!(matches!(&failure, BackupError::PartFailed { name } if name == "failing"), "{failure:?}");
    assert!(!failure.to_string().contains("/secret"));
    let (_, sealed) = only_set(&scene.target).await;
    assert!(!sealed);
    assert!(std::fs::read_dir(scene.target.work_dir()).unwrap().next().is_none());
}

/// A stop of the server before the blobs ends the set with `Cancelled`, with no seal.
#[tokio::test]
async fn a_cancelled_set_has_no_seal() {
    let scene = Scene::new();
    scene.upload(b"alpha blob").await;
    let cancel = Arc::new(AtomicBool::new(true));
    let failure = write_set(&scene.target, scene.source(&probe_parts()), &cancel).await.unwrap_err();
    assert!(matches!(failure, BackupError::Cancelled), "{failure:?}");
    assert!(scene.target.sets().await.unwrap().iter().all(|(_, sealed)| !sealed));
    assert!(std::fs::read_dir(scene.target.work_dir()).unwrap().next().is_none());
}

/// W5: a set holds nothing else than the database, the named blobs and the registered parts.
#[tokio::test]
async fn a_set_holds_nothing_else() {
    let scene = Scene::new();
    let marker = b"mk-w5-secret";
    for name in ["secret.key", ".env", "ferrobase.toml", "captured-mail.jsonl"] {
        std::fs::write(scene.data.join(name), marker).unwrap();
    }
    std::fs::write(scene.data.join("db/logs.sqlite"), marker).unwrap();
    std::fs::create_dir_all(scene.data.join("build")).unwrap();
    std::fs::write(scene.data.join("build/x"), marker).unwrap();
    let first = scene.upload(b"alpha blob").await;
    let second = scene.upload(b"beta blob, other").await;

    let report = scene.write(&probe_parts()).await.unwrap();
    let hashes = sorted_hashes(&[&first, &second]);
    let hash_refs: Vec<&str> = hashes.iter().map(String::as_str).collect();
    let files = walk(&scene.target_root());
    assert_eq!(files, expected_set_files(&report.set, &hash_refs));
    for relative in &files {
        let bytes = std::fs::read(scene.target_root().join(relative)).unwrap();
        assert!(!bytes.windows(marker.len()).any(|window| window == marker), "{relative}");
    }
}

/// W6: the root rules.
#[tokio::test]
async fn the_root_rules() {
    let dir = private_dir();
    let loose = dir.path().join("loose");
    std::fs::create_dir(&loose).unwrap();
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(matches!(LocalTarget::open(&loose), Err(BackupError::UnsafeTarget)));
    let open = dir.path().join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o702)).unwrap();
    assert!(matches!(LocalTarget::open(&open), Err(BackupError::UnsafeTarget)));

    let real = dir.path().join("real");
    private_subdir(&real);
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(matches!(LocalTarget::open(&link), Err(BackupError::UnsafeTarget)));

    let root = dir.path().join("target");
    let first = LocalTarget::open(&root).unwrap();
    assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
    // A work file of the holder stays: the refused open does not empty its work directory.
    std::fs::write(first.work_dir().join("held"), b"x").unwrap();
    assert!(matches!(LocalTarget::open(&root), Err(BackupError::Running)));
    assert!(first.work_dir().join("held").exists());
    drop(first);
    let second = LocalTarget::open(&root).unwrap();
    // The open empties the work directory.
    assert!(std::fs::read_dir(second.work_dir()).unwrap().next().is_none());
    assert!(second.describe().starts_with("local "));
    assert!(!second.encrypted());
}

/// A target belongs to the database of its first set. A second database id cannot write a set (the async writer and the
/// blocking writer) and changes nothing; the owner writes again.
#[tokio::test]
async fn a_second_database_cannot_write() {
    let scene = Scene::new();
    scene.upload(b"alpha blob").await;
    let first = scene.write(&probe_parts()).await.unwrap();
    let owner = scene.target.get_owner().await.unwrap().expect("the first set recorded its owner");
    assert_eq!(owner, OWNER);
    let before = walk(&scene.target_root());

    // Another database: the id of the owner is taken away from the target, and a target of another owner is used.
    let other = ferrobase_backup::target::claim_owner(&scene.target, FOREIGN).await.unwrap_err();
    assert!(matches!(other, BackupError::OtherOwner), "{other:?}");
    assert_eq!(walk(&scene.target_root()), before);
    assert_eq!(only_set(&scene.target).await, (first.set.clone(), true));

    // The twin: the owner's own database writes a second set.
    let second = scene.write(&probe_parts()).await.unwrap();
    assert_ne!(first.set, second.set);
}

/// A target that another database owns refuses a set before the first file of it.
#[tokio::test]
async fn a_target_of_another_database_refuses_a_set() {
    let scene = Scene::new();
    scene.upload(b"alpha blob").await;
    ferrobase_backup::target::claim_owner(&scene.target, FOREIGN).await.unwrap();
    let before = walk(&scene.target_root());

    let error = scene.write(&probe_parts()).await.unwrap_err();
    assert!(matches!(error, BackupError::OtherOwner), "{error:?}");
    assert!(scene.target.sets().await.unwrap().is_empty());
    assert_eq!(walk(&scene.target_root()), before);

    let source = open_source(&database_file(&scene.data.join("db"))).unwrap();
    let cancel = AtomicBool::new(false);
    let error =
        scene.target.write_db_only_set_blocking(&source, OWNER, AT_MS, Kind::PreMigration, "0.1.0-test", &cancel, &NoPause).unwrap_err();
    assert!(matches!(error, BackupError::OtherOwner), "{error:?}");
    assert_eq!(walk(&scene.target_root()), before);
}

/// Ruling 1 of the final review (its probe): the owner of a target is the backup owner id, which a new database id (a data
/// step, an unclean stop, `ferrobase data new-id`) does not change. The second set writes to the same target, and the
/// prune deletes the set of the old database id as the deployment's own.
#[tokio::test]
async fn a_new_database_id_keeps_the_target() {
    let scene = Scene::new();
    let file = database_file(&scene.data.join("db"));
    let mut conn = ferrobase_data::connection::open(&file).unwrap();
    let owner = ferrobase_data::ensure_backup_owner_id(&conn).unwrap();
    let target = LocalTarget::open(&scene.dir.path().join("pre")).unwrap();
    let source = open_source(&file).unwrap();
    let cancel = AtomicBool::new(false);
    let first = target.write_db_only_set_blocking(&source, &owner, AT_MS, Kind::PreMigration, "0.1.0-test", &cancel, &NoPause).unwrap();
    ferrobase_data::replace_database_id(&mut conn).unwrap();
    assert_eq!(ferrobase_data::ensure_backup_owner_id(&conn).unwrap(), owner, "a new database id keeps the backup owner id");
    let second =
        target.write_db_only_set_blocking(&source, &owner, AT_MS + 1_000, Kind::PreMigration, "0.1.0-test", &cancel, &NoPause).unwrap();
    let manifest_of = |set: &SetId| {
        Manifest::parse(&std::fs::read(scene.dir.path().join("pre/sets").join(set.as_str()).join("manifest.json")).unwrap()).unwrap()
    };
    let (old, new) = (manifest_of(&first.set), manifest_of(&second.set));
    assert_ne!(old.database_id, new.database_id);
    assert_eq!((old.owner.as_str(), new.owner.as_str()), (owner.as_str(), owner.as_str()));
    let pruned = target.prune_blocking(1, Some(&second.set), &owner).unwrap();
    assert_eq!(pruned.sets_deleted, 1);
    assert_eq!(only_set(&target).await, (second.set, true));
}

/// W7: a database-only set, with the blocking form.
#[tokio::test]
async fn a_db_only_set() {
    let scene = Scene::new();
    scene.upload(b"alpha blob").await;
    let source = open_source(&database_file(&scene.data.join("db"))).unwrap();
    let cancel = AtomicBool::new(false);
    // The target of the scene is not used: the pre-migration root is another root.
    let other = LocalTarget::open(&scene.dir.path().join("pre")).unwrap();
    let report = other.write_db_only_set_blocking(&source, OWNER, AT_MS, Kind::PreMigration, "0.1.0-test", &cancel, &NoPause).unwrap();
    assert_eq!((report.blobs, report.blobs_copied, report.blobs_present), (0, 0, 0));
    assert_eq!(report.set.kind(), Kind::PreMigration);

    let (id, sealed) = only_set(&other).await;
    assert!(sealed);
    assert_eq!(id, report.set);
    let stored = other.get_manifest_stored(&id).await.unwrap();
    let manifest = Manifest::parse(&stored).unwrap();
    assert_eq!(manifest.schema_version, None);
    assert!(!manifest.encrypted);
    let names: Vec<&str> = manifest.parts.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, vec!["db.sqlite", "blobs.txt"]);
    let blobs = manifest.part("blobs.txt").unwrap();
    assert_eq!((blobs.bytes, blobs.count), (0, Some(0)));
    assert_eq!(other.get_seal(&id).await.unwrap(), Some(seal_text(&stored)));
    let files = walk(&scene.dir.path().join("pre"));
    let set = id.as_str();
    let mut expected = vec![
        "lock".to_string(),
        "owner".to_string(),
        format!("sets/{set}/db.sqlite"),
        format!("sets/{set}/blobs.txt"),
        format!("sets/{set}/manifest.json"),
        format!("sets/{set}/seal"),
    ];
    expected.sort();
    assert_eq!(files, expected);
}

/// The primitives of the local target: names are checked, a stray name is skipped, a delete removes the seal first.
#[tokio::test]
async fn the_local_target_primitives() {
    let dir = private_dir();
    let root = dir.path().join("target");
    let target = LocalTarget::open(&root).unwrap();
    let id = SetId::new(AT_MS, Kind::Manual).unwrap();
    let work = target.work_dir().to_path_buf();
    let from = work.join("from");
    std::fs::write(&from, b"content").unwrap();

    let sum = FileSum { sha256: sha_hex(b"content"), bytes: 7 };
    for bad in ["../x", "parts/../x", "/etc/passwd", "parts/a/b", "Seal", "", "parts/", "db.sqlite/../x", "parts/Up"] {
        assert!(matches!(target.put_set_file(&id, bad, &from, &sum).await, Err(BackupError::BadName)), "{bad:?}");
        assert!(matches!(target.get_set_file(&id, bad, &work.join("to"), 100).await, Err(BackupError::BadName)), "{bad:?}");
    }
    assert!(!work.join("to").exists());

    // A file that is not the one that the facts name is not stored, and leaves no work file (the twin: the same file
    // with its own facts is stored below).
    let wrong_hash = FileSum { sha256: sha_hex(b"other"), bytes: 7 };
    let wrong_length = FileSum { sha256: sha_hex(b"content"), bytes: 8 };
    for wrong in [&wrong_hash, &wrong_length] {
        assert!(matches!(target.put_set_file(&id, "parts/probe", &from, wrong).await, Err(BackupError::FileChanged)));
    }
    assert!(target.sets().await.unwrap().is_empty());
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 1, "only `from` is left");

    target.put_set_file(&id, "parts/probe", &from, &sum).await.unwrap();
    target.put_set_file(&id, "manifest.json", &from, &sum).await.unwrap();
    assert_eq!(target.sets().await.unwrap(), vec![(id.clone(), false)]);
    assert_eq!(target.get_seal(&id).await.unwrap(), None);
    target.put_seal(&id, "sha256:abc\n").await.unwrap();
    assert_eq!(target.get_seal(&id).await.unwrap().as_deref(), Some("sha256:abc\n"));
    assert_eq!(target.sets().await.unwrap(), vec![(id.clone(), true)]);

    let to = work.join("to");
    let (hash, length) = target.get_set_file(&id, "parts/probe", &to, 100).await.unwrap();
    assert_eq!((hash.as_str(), length), (sha_hex(b"content").as_str(), 7));
    assert_eq!(std::fs::read(&to).unwrap(), b"content");
    std::fs::remove_file(&to).unwrap();
    assert!(matches!(target.get_set_file(&id, "parts/probe", &to, 6).await, Err(BackupError::TooLarge)));
    assert!(!to.exists());
    assert_eq!(target.get_manifest_stored(&id).await.unwrap(), b"content");

    // Names that are not sets are skipped and never deleted.
    std::fs::create_dir(root.join("sets/stray")).unwrap();
    std::fs::write(root.join("sets/stray/keep"), b"x").unwrap();
    std::fs::write(root.join("sets/file.txt"), b"x").unwrap();
    assert_eq!(target.sets().await.unwrap(), vec![(id.clone(), true)]);
    target.delete_set(&id).await.unwrap();
    assert!(target.sets().await.unwrap().is_empty());
    assert!(root.join("sets/stray/keep").exists());
    assert!(!root.join("sets").join(id.as_str()).exists());

    // The pool.
    let hash_a = sha_hex(b"content");
    let hash_b = sha_hex(b"other");
    for bad in ["../x", "ABC", "", &hash_a[..63]] {
        assert!(matches!(target.pool_has(bad).await, Err(BackupError::BadName)), "{bad:?}");
        assert!(matches!(target.pool_put(bad, &from, &go()).await, Err(BackupError::BadName)), "{bad:?}");
        assert!(matches!(target.pool_get(bad, &work.join("to"), 100).await, Err(BackupError::BadName)), "{bad:?}");
        assert!(matches!(target.pool_delete(bad).await, Err(BackupError::BadName)), "{bad:?}");
    }
    assert!(matches!(target.pool_page(Some("../x")).await, Err(BackupError::BadName)));
    assert!(!target.pool_has(&hash_a).await.unwrap());
    // A set stop flag stores nothing (ruling 6 of the final review: the flag is read between the chunks).
    assert!(matches!(target.pool_put(&hash_a, &from, &Arc::new(AtomicBool::new(true))).await, Err(BackupError::Cancelled)));
    assert!(!target.pool_has(&hash_a).await.unwrap());
    target.pool_put(&hash_a, &from, &go()).await.unwrap();
    std::fs::write(&from, b"other").unwrap();
    target.pool_put(&hash_b, &from, &go()).await.unwrap();
    assert!(target.pool_has(&hash_a).await.unwrap());
    let mut want = vec![hash_a.clone(), hash_b.clone()];
    want.sort();
    assert_eq!(target.pool_page(None).await.unwrap(), want);
    assert_eq!(target.pool_page(Some(&want[0])).await.unwrap(), vec![want[1].clone()]);
    assert!(target.pool_page(Some(&want[1])).await.unwrap().is_empty());
    let (hash, length) = target.pool_get(&hash_a, &to, 100).await.unwrap();
    assert_eq!((hash.as_str(), length), (hash_a.as_str(), 7));
    target.pool_delete(&hash_a).await.unwrap();
    assert!(!target.pool_has(&hash_a).await.unwrap());
    assert_eq!(target.pool_page(None).await.unwrap(), vec![hash_b]);
}

/// A stop flag that is not set.
fn go() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

/// A private (0600) file, as the work area of a target has.
fn write_private(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// R1: a read-only view reads the sets while a writer holds the lock of the root; it empties no work directory and
/// writes nothing. The twin: the writer's own open of the same root is `Running`.
#[tokio::test]
async fn a_read_only_view_works_beside_a_writer() {
    let scene = Scene::new();
    scene.upload(b"read only blob").await;
    let report = scene.write(&probe_parts()).await.unwrap();
    let in_flight = scene.target.work_dir().join("in-flight");
    write_private(&in_flight, b"x");
    assert!(matches!(LocalTarget::open(&scene.target_root()), Err(BackupError::Running)));
    let before = walk(&scene.target_root());

    let opened = LocalTarget::open_read_only(&scene.target_root());
    assert!(opened.is_ok(), "{:?}", opened.as_ref().err());
    let view = opened.unwrap();
    let sets = view.sets().await.unwrap();
    assert_eq!(sets, vec![(report.set.clone(), true)]);
    let stored = view.get_manifest_stored(&report.set).await.unwrap();
    assert_eq!(view.get_seal(&report.set).await.unwrap(), Some(seal_text(&stored)));
    assert!(view.get_owner().await.unwrap().is_some());
    assert!(in_flight.exists(), "the work directory of the writer is not emptied");
    let pool = view.pool_page(None).await.unwrap();
    assert_eq!(pool.len(), 1);
    assert!(view.pool_has(&pool[0]).await.unwrap());

    // Each write is refused and changes nothing.
    let from = scene.target.work_dir().join("from");
    write_private(&from, b"x");
    let sum = FileSum { sha256: sha_hex(b"x"), bytes: 1 };
    assert!(view.put_seal(&report.set, "sha256:abc\n").await.is_err());
    assert!(view.put_set_file(&report.set, "parts/other", &from, &sum).await.is_err());
    assert!(view.put_owner(OWNER).await.is_err());
    assert!(view.pool_put(&sha_hex(b"x"), &from, &go()).await.is_err());
    assert!(view.delete_set(&report.set).await.is_err());
    assert!(view.pool_delete(&pool[0]).await.is_err());
    std::fs::remove_file(&from).unwrap();
    assert_eq!(walk(&scene.target_root()), before);
    assert_eq!(scene.target.sets().await.unwrap(), vec![(report.set, true)]);
}

/// R2: a root that does not exist is a target with no set, and the view makes nothing.
#[tokio::test]
async fn a_read_only_view_of_a_missing_root_makes_nothing() {
    let dir = private_dir();
    let root = dir.path().join("none");
    let opened = LocalTarget::open_read_only(&root);
    assert!(opened.is_ok(), "{:?}", opened.as_ref().err());
    let view = opened.unwrap();
    let id = SetId::new(AT_MS, Kind::Manual).unwrap();
    assert!(view.sets().await.unwrap().is_empty());
    assert_eq!(view.get_owner().await.unwrap(), None);
    assert_eq!(view.get_seal(&id).await.unwrap(), None);
    assert!(!root.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// R3: the root rules hold for the view: a loose root and a link are refused.
#[tokio::test]
async fn a_read_only_view_keeps_the_root_rules() {
    let dir = private_dir();
    let loose = dir.path().join("loose");
    std::fs::create_dir(&loose).unwrap();
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(matches!(LocalTarget::open_read_only(&loose), Err(BackupError::UnsafeTarget)));
    let real = dir.path().join("real");
    private_subdir(&real);
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(matches!(LocalTarget::open_read_only(&link), Err(BackupError::UnsafeTarget)));
    assert!(LocalTarget::open_read_only(&real).is_ok(), "the twin: a private real directory opens");
}
