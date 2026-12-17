//! Task 5 of part 4c: a database set with the blobs of a list (`write_db_set_with_blobs_blocking`).
//!
//! Test rules: no sleep, no poll, no time bound, no random input; each root is a 0700 tempdir. The blocking write runs on a
//! `spawn_blocking` thread, as the writer of the operation does, and its `BlobSource` reads the files service on the runtime.

use bytes::Bytes;
use ferrobase_backup::BackupError;
use ferrobase_backup::copy::{Pacer, open_source};
use ferrobase_backup::manifest::{Kind, Manifest};
use ferrobase_backup::target::{BlobSource, LocalTarget, Target};
use ferrobase_backup::writer::SetReport;
use ferrobase_data::files::{FileLimits, FileRecord, FileUrlKey, Files, PutFile};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema, database_file};
use sha2::{Digest as _, Sha256};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

const SCHEMA: &str = r#"{"formatVersion": 6, "collections": {}}"#;
const AT_MS: i64 = 1_765_681_200_000;
const OWNER: &str = "00112233445566778899aabbccddeeff";
/// A hash that no blob has.
const NO_BLOB: &str = "abababababababababababababababababababababababababababababababab";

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

/// The files service as a `BlobSource`: the read path of the service's own store, driven from a blocking thread.
struct StoreSource {
    files: Arc<Files>,
    handle: tokio::runtime::Handle,
    reads: Mutex<Vec<String>>,
}

impl BlobSource for StoreSource {
    fn read_blob(&self, hash: &str) -> Result<Option<Vec<u8>>, String> {
        self.reads.lock().unwrap().push(hash.to_string());
        self.handle.block_on(async {
            let mut stream = match self.files.store().open(hash, None).await {
                Ok(stream) => stream,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.to_string()),
            };
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next_chunk().await.map_err(|error| error.to_string())? {
                bytes.extend_from_slice(&chunk);
            }
            Ok(Some(bytes))
        })
    }
}

/// A source with a fixed answer for each hash.
struct Fixed(Result<Option<Vec<u8>>, String>);

impl BlobSource for Fixed {
    fn read_blob(&self, _hash: &str) -> Result<Option<Vec<u8>>, String> {
        self.0.clone()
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
    target: Arc<LocalTarget>,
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
        let files = Arc::new(Files::open(&data.join("files"), db, Arc::new(Key), limits, "https://a.example".into()).unwrap());
        let target = Arc::new(LocalTarget::open(&dir.path().join("target")).unwrap());
        Scene { dir, data, files, target }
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

    fn store_source(&self) -> Arc<StoreSource> {
        Arc::new(StoreSource { files: self.files.clone(), handle: tokio::runtime::Handle::current(), reads: Mutex::new(Vec::new()) })
    }

    /// Writes a set of the listed hashes on a blocking thread.
    async fn write(&self, blobs: &[&str], source: Arc<dyn BlobSource>) -> Result<SetReport, BackupError> {
        let (target, db_file) = (self.target.clone(), database_file(&self.data.join("db")));
        let blobs: Vec<String> = blobs.iter().map(|hash| (*hash).to_string()).collect();
        tokio::task::spawn_blocking(move || {
            let database = open_source(&db_file).unwrap();
            let cancel = AtomicBool::new(false);
            target.write_db_set_with_blobs_blocking(
                &database,
                OWNER,
                AT_MS,
                Kind::PreMigration,
                "0.1.0-test",
                &blobs,
                &*source,
                &cancel,
                &NoPause,
            )
        })
        .await
        .unwrap()
    }

    fn set_dir(&self, report: &SetReport) -> PathBuf {
        self.target_root().join("sets").join(report.set.as_str())
    }

    fn pool_file(&self, hash: &str) -> PathBuf {
        self.target_root().join("blobs/sha256").join(&hash[0..2]).join(&hash[2..4]).join(hash)
    }
}

fn sha_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

fn manifest_of(scene: &Scene, report: &SetReport) -> Manifest {
    Manifest::parse(&std::fs::read(scene.set_dir(report).join("manifest.json")).unwrap()).unwrap()
}

/// Q5 (fact B5): the read path of the files service gives the bytes of the blob of the hash of a file record, and a hash with
/// no blob is a `NotFound` that is not the error of a failed read.
#[tokio::test(flavor = "multi_thread")]
async fn a_set_with_blobs_holds_the_files_of_its_list() {
    let scene = Scene::new();
    let record = scene.upload(b"the bytes of a file").await;
    assert_eq!(record.hash, sha_hex(b"the bytes of a file"));

    let source = scene.store_source();
    let read = {
        let (source, hash) = (source.clone(), record.hash.clone());
        tokio::task::spawn_blocking(move || source.read_blob(&hash)).await.unwrap()
    };
    assert_eq!(read, Ok(Some(b"the bytes of a file".to_vec())));
    let unknown = {
        let source = source.clone();
        tokio::task::spawn_blocking(move || source.read_blob(NO_BLOB)).await.unwrap()
    };
    assert_eq!(unknown, Ok(None));
    let refused = scene.files.store().open("not a hash", None).await;
    assert_ne!(refused.err().map(|error| error.kind()), Some(io::ErrorKind::NotFound));
}

/// BS1: the set holds the listed blob with equal bytes, and not the other blob.
#[tokio::test(flavor = "multi_thread")]
async fn the_set_holds_the_listed_blobs() {
    let scene = Scene::new();
    let listed = scene.upload(b"first blob").await;
    let other = scene.upload(b"second blob, other").await;

    let report = scene.write(&[&listed.hash], scene.store_source()).await.unwrap();
    assert_eq!((report.blobs, report.blobs_copied, report.blobs_present), (1, 1, 0));

    let sets = scene.target.sets().await.unwrap();
    assert_eq!(sets, vec![(report.set.clone(), true)]);
    let set_dir = scene.set_dir(&report);
    assert_eq!(std::fs::read_to_string(set_dir.join("blobs.txt")).unwrap(), format!("{}\n", listed.hash));
    assert_eq!(std::fs::read(scene.pool_file(&listed.hash)).unwrap(), b"first blob");
    assert!(!scene.pool_file(&other.hash).exists());
    assert!(!set_dir.join("missing.txt").exists());

    let manifest = manifest_of(&scene, &report);
    assert_eq!(manifest.kind, Kind::PreMigration);
    assert_eq!(manifest.part("blobs.txt").and_then(|entry| entry.count), Some(1));
    assert_eq!(manifest.blob_bytes, b"first blob".len() as u64);
    assert!(manifest.part("missing.txt").is_none());
    assert_eq!(std::fs::read_dir(scene.target_root().join("blobs/tmp")).unwrap().count(), 0);
}

/// BS1b: a blob that the target holds already is listed and not read again.
#[tokio::test(flavor = "multi_thread")]
async fn a_blob_in_the_target_is_not_copied_again() {
    let scene = Scene::new();
    let listed = scene.upload(b"first blob").await;
    let first_source = scene.store_source();
    scene.write(&[&listed.hash], first_source.clone()).await.unwrap();
    assert_eq!(first_source.reads.lock().unwrap().len(), 1);

    let second_source = scene.store_source();
    let report = scene.write(&[&listed.hash], second_source.clone()).await;
    // The second set has the same second of time: the id differs by its random part.
    let report = report.unwrap();
    assert_eq!((report.blobs, report.blobs_copied, report.blobs_present), (1, 0, 1));
    assert!(second_source.reads.lock().unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(scene.set_dir(&report).join("blobs.txt")).unwrap(), format!("{}\n", listed.hash));
}

/// BS2: a hash with no blob is listed in `missing.txt`, not in `blobs.txt`, and the set is sealed.
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_blob_is_listed_and_the_set_is_sealed() {
    let scene = Scene::new();
    let present = scene.upload(b"first blob").await;
    let mut list = vec![present.hash.as_str(), NO_BLOB];
    list.sort_unstable();

    let report = scene.write(&list, scene.store_source()).await.unwrap();
    assert_eq!((report.blobs, report.blobs_copied), (1, 1));
    assert_eq!(scene.target.sets().await.unwrap(), vec![(report.set.clone(), true)]);
    let set_dir = scene.set_dir(&report);
    assert!(set_dir.join("seal").is_file());
    assert_eq!(std::fs::read_to_string(set_dir.join("missing.txt")).unwrap(), format!("{NO_BLOB}\n"));
    assert_eq!(std::fs::read_to_string(set_dir.join("blobs.txt")).unwrap(), format!("{}\n", present.hash));
    assert!(!scene.pool_file(NO_BLOB).exists());

    let manifest = manifest_of(&scene, &report);
    let entry = manifest.part("missing.txt").unwrap();
    assert_eq!(entry.sha256, sha_hex(format!("{NO_BLOB}\n").as_bytes()));
    assert_eq!(entry.bytes, 65);
}

/// BS2b: a failed read fails the set, and no seal is written.
#[tokio::test(flavor = "multi_thread")]
async fn an_io_error_fails_the_set_with_no_seal() {
    let scene = Scene::new();
    let listed = scene.upload(b"first blob").await;

    let result = scene.write(&[&listed.hash], Arc::new(Fixed(Err("disk gone".to_string())))).await;
    assert!(matches!(result, Err(BackupError::Store(_))), "{result:?}");
    let sets = scene.target.sets().await.unwrap();
    assert!(sets.iter().all(|(_, sealed)| !sealed), "{sets:?}");
    assert!(!scene.pool_file(&listed.hash).exists());
}

/// BS2c: bytes that do not have the hash of the list are `BlobCorrupt`, nothing is placed in the pool, and no seal is
/// written.
#[tokio::test(flavor = "multi_thread")]
async fn bytes_of_another_hash_fail_the_set() {
    let scene = Scene::new();
    let listed = scene.upload(b"first blob").await;

    let result = scene.write(&[&listed.hash], Arc::new(Fixed(Ok(Some(b"other bytes".to_vec()))))).await;
    assert!(matches!(result, Err(BackupError::BlobCorrupt { .. })), "{result:?}");
    let sets = scene.target.sets().await.unwrap();
    assert!(sets.iter().all(|(_, sealed)| !sealed), "{sets:?}");
    assert!(!scene.pool_file(&listed.hash).exists());
    assert_eq!(std::fs::read_dir(scene.target_root().join("blobs/tmp")).unwrap().count(), 0);
}

/// BS2d: an entry of the list that is not a hash is refused before any file of the set is made.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_is_not_a_hash_is_refused() {
    let scene = Scene::new();
    let result = scene.write(&["../etc/passwd"], Arc::new(Fixed(Ok(None)))).await;
    assert!(matches!(result, Err(BackupError::BadName)), "{result:?}");
    assert!(scene.target.sets().await.unwrap().iter().all(|(_, sealed)| !sealed));
}
