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
    fn read_blob(&self, hash: &str, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<bool, String> {
        self.reads.lock().unwrap().push(hash.to_string());
        let mut stream = match self.handle.block_on(self.files.store().open(hash, None)) {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.to_string()),
        };
        while let Some(chunk) = self.handle.block_on(stream.next_chunk()).map_err(|error| error.to_string())? {
            sink(&chunk)?;
        }
        Ok(true)
    }
}

/// A source with a fixed answer for each hash: the bytes go to the sink in chunks of `chunk` bytes. After the first chunk
/// it sets `stop`, as a stop of the server does.
struct Fixed {
    answer: Result<Option<Vec<u8>>, String>,
    chunk: usize,
    stop: Option<Arc<AtomicBool>>,
    chunks_given: Mutex<usize>,
}

impl Fixed {
    fn new(answer: Result<Option<Vec<u8>>, String>) -> Fixed {
        Fixed { answer, chunk: 1000, stop: None, chunks_given: Mutex::new(0) }
    }
}

impl BlobSource for Fixed {
    fn read_blob(&self, _hash: &str, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<bool, String> {
        let Some(bytes) = self.answer.clone()? else { return Ok(false) };
        for piece in bytes.chunks(self.chunk) {
            sink(piece)?;
            *self.chunks_given.lock().unwrap() += 1;
            if let Some(stop) = &self.stop {
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        Ok(true)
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
        self.write_stoppable(blobs, source, Arc::new(AtomicBool::new(false))).await
    }

    /// Like `write`, with the stop flag of the set.
    async fn write_stoppable(
        &self,
        blobs: &[&str],
        source: Arc<dyn BlobSource>,
        cancel: Arc<AtomicBool>,
    ) -> Result<SetReport, BackupError> {
        let (target, db_file) = (self.target.clone(), database_file(&self.data.join("db")));
        let blobs: Vec<String> = blobs.iter().map(|hash| (*hash).to_string()).collect();
        ferrobase_spawn::spawn_blocking(move || {
            let database = open_source(&db_file).unwrap();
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
        ferrobase_spawn::spawn_blocking(move || {
            let mut got = Vec::new();
            let found = source.read_blob(&hash, &mut |chunk| {
                got.extend_from_slice(chunk);
                Ok(())
            });
            (found, got)
        })
        .await
        .unwrap()
    };
    assert_eq!(read, (Ok(true), b"the bytes of a file".to_vec()));
    let unknown = {
        let source = source.clone();
        ferrobase_spawn::spawn_blocking(move || source.read_blob(NO_BLOB, &mut |_| Ok(()))).await.unwrap()
    };
    assert_eq!(unknown, Ok(false));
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

    let result = scene.write(&[&listed.hash], Arc::new(Fixed::new(Err("disk gone".to_string())))).await;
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

    let result = scene.write(&[&listed.hash], Arc::new(Fixed::new(Ok(Some(b"other bytes".to_vec()))))).await;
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
    let result = scene.write(&["../etc/passwd"], Arc::new(Fixed::new(Ok(None)))).await;
    assert!(matches!(result, Err(BackupError::BadName)), "{result:?}");
    assert!(scene.target.sets().await.unwrap().iter().all(|(_, sealed)| !sealed));
}

/// The bytes of a blob that is longer than three chunks of the source, and its hash.
fn long_blob() -> (Vec<u8>, String) {
    let bytes: Vec<u8> = (0..3_007_u32).map(|n| u8::try_from(n % 251).unwrap()).collect();
    let hash = sha_hex(&bytes);
    (bytes, hash)
}

/// BS5: a blob that comes in many chunks is written whole and with equal bytes, and the source gave it in chunks.
#[tokio::test(flavor = "multi_thread")]
async fn a_blob_of_many_chunks_is_streamed_into_the_pool() {
    let scene = Scene::new();
    let (bytes, hash) = long_blob();
    let source = Arc::new(Fixed::new(Ok(Some(bytes.clone()))));

    let report = scene.write(&[&hash], source.clone()).await.unwrap();
    assert_eq!((report.blobs, report.blobs_copied), (1, 1));
    assert_eq!(*source.chunks_given.lock().unwrap(), 4);
    assert_eq!(std::fs::read(scene.pool_file(&hash)).unwrap(), bytes);
    assert_eq!(manifest_of(&scene, &report).blob_bytes, bytes.len() as u64);
}

/// BS5b: bytes of the wrong hash after many chunks are refused: nothing is in the pool, no work file stays, no seal.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_hash_after_the_stream_places_nothing() {
    let scene = Scene::new();
    let (mut bytes, hash) = long_blob();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;

    let result = scene.write(&[&hash], Arc::new(Fixed::new(Ok(Some(bytes))))).await;
    assert!(matches!(result, Err(BackupError::BlobCorrupt { .. })), "{result:?}");
    assert!(!scene.pool_file(&hash).exists());
    assert_eq!(std::fs::read_dir(scene.target_root().join("blobs/tmp")).unwrap().count(), 0);
    assert!(scene.target.sets().await.unwrap().iter().all(|(_, sealed)| !sealed));
}

/// BS5c: the stop flag is read between the chunks: a stop after the first chunk ends the set with `Cancelled`, with no
/// more chunk read, nothing in the pool and no seal.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_between_chunks_ends_the_set() {
    let scene = Scene::new();
    let (bytes, hash) = long_blob();
    let stop = Arc::new(AtomicBool::new(false));
    let mut fixed = Fixed::new(Ok(Some(bytes)));
    fixed.stop = Some(stop.clone());
    let source = Arc::new(fixed);

    let result = scene.write_stoppable(&[&hash], source.clone(), stop).await;
    assert!(matches!(result, Err(BackupError::Cancelled)), "{result:?}");
    assert_eq!(*source.chunks_given.lock().unwrap(), 1, "the source stopped at the first chunk after the flag");
    assert!(!scene.pool_file(&hash).exists());
    assert_eq!(std::fs::read_dir(scene.target_root().join("blobs/tmp")).unwrap().count(), 0);
    assert!(scene.target.sets().await.unwrap().iter().all(|(_, sealed)| !sealed));
}

/// A source that gives a chunk and then says that the blob is gone.
struct GoneAfterOneChunk;

impl BlobSource for GoneAfterOneChunk {
    fn read_blob(&self, _hash: &str, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<bool, String> {
        sink(b"a part")?;
        Ok(false)
    }
}

/// BS5d: a blob that goes while it is read is a lost blob: it is listed as missing, the partial copy is removed, the set is
/// sealed.
#[tokio::test(flavor = "multi_thread")]
async fn a_blob_that_goes_mid_read_is_missing() {
    let scene = Scene::new();
    let report = scene.write(&[NO_BLOB], Arc::new(GoneAfterOneChunk)).await.unwrap();
    assert_eq!(report.blobs, 0);
    assert_eq!(std::fs::read_to_string(scene.set_dir(&report).join("missing.txt")).unwrap(), format!("{NO_BLOB}\n"));
    assert!(!scene.pool_file(NO_BLOB).exists());
    assert_eq!(std::fs::read_dir(scene.target_root().join("blobs/tmp")).unwrap().count(), 0);
}

/// BS6: the files and directories of the set and of the pool are private: 0600 and 0700.
#[tokio::test(flavor = "multi_thread")]
async fn the_set_and_the_pool_are_private() {
    let scene = Scene::new();
    let (bytes, hash) = long_blob();
    let report = scene.write(&[&hash], Arc::new(Fixed::new(Ok(Some(bytes))))).await.unwrap();

    let mut checked = 0;
    for root in [scene.set_dir(&report), scene.target_root().join("blobs/sha256")] {
        let mut stack = vec![root];
        while let Some(path) = stack.pop() {
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let want = if meta.is_dir() { 0o700 } else { 0o600 };
            assert_eq!(meta.permissions().mode() & 0o777, want, "{}", path.display());
            checked += 1;
            if meta.is_dir() {
                stack.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
            }
        }
    }
    // The set directory with its 4 files (db, blobs, manifest, seal) and the pool path of one blob (sha256, 2 levels, the
    // blob): 5 + 4.
    assert_eq!(checked, 9);
}
