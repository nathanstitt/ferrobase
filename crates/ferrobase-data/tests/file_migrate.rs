//! The copy of the blobs between two stores (part 1e-5, Task 11): each blob is copied and checked, the recorded store
//! changes only after the last copy, and nothing is deleted.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time; no random input; each test has its own 0700
//! tempdir; a fault is a switch of the test store.
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::files::{
    BlobStore, BlobStream, ByteRange, CopyError, CopyReport, FileLimits, FileRecord, FileUrlKey, Files, FilesAnswer, FilesOp, LocalBlobs,
    PresignGet, PutFile, StoreFuture, StoreIdentity, TempBlob, copy_blobs,
};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

const SCHEMA: &str = r#"{"formatVersion": 6, "collections": {}}"#;

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// A local store with the identity of an S3 store, counts of its calls, and a switch that fails its next `put` calls.
#[derive(Debug)]
struct TestStore {
    inner: LocalBlobs,
    identity: StoreIdentity,
    puts: AtomicUsize,
    deletes: AtomicUsize,
    /// The `put` with this number (from 1) fails, while `fail` is on.
    fail_at: AtomicUsize,
    fail: AtomicBool,
}

impl TestStore {
    fn at(root: &Path, identity: StoreIdentity) -> Arc<TestStore> {
        Arc::new(TestStore {
            inner: LocalBlobs::at(root).unwrap(),
            identity,
            puts: AtomicUsize::new(0),
            deletes: AtomicUsize::new(0),
            fail_at: AtomicUsize::new(0),
            fail: AtomicBool::new(false),
        })
    }

    fn fail_put(&self, number: usize) {
        self.fail_at.store(number, Ordering::SeqCst);
        self.fail.store(true, Ordering::SeqCst);
    }

    fn heal(&self) {
        self.fail.store(false, Ordering::SeqCst);
        self.puts.store(0, Ordering::SeqCst);
    }

    fn deletes(&self) -> usize {
        self.deletes.load(Ordering::SeqCst)
    }
}

impl BlobStore for TestStore {
    fn put<'a>(&'a self, hash: &'a str, temp: TempBlob) -> StoreFuture<'a, ()> {
        let number = self.puts.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail.load(Ordering::SeqCst) && number == self.fail_at.load(Ordering::SeqCst) {
            return Box::pin(async move {
                temp.discard().await;
                Err(io::Error::other("the target failed"))
            });
        }
        BlobStore::put(&self.inner, hash, temp)
    }

    fn open<'a>(&'a self, hash: &'a str, range: Option<ByteRange>) -> StoreFuture<'a, BlobStream> {
        BlobStore::open(&self.inner, hash, range)
    }

    fn delete<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        BlobStore::delete(&self.inner, hash)
    }

    fn exists<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        BlobStore::exists(&self.inner, hash)
    }

    fn presign_get<'a>(&'a self, hash: &'a str, get: PresignGet<'a>) -> StoreFuture<'a, Option<String>> {
        BlobStore::presign_get(&self.inner, hash, get)
    }

    fn identity(&self) -> StoreIdentity {
        self.identity.clone()
    }
}

struct Fx {
    files: Arc<Files>,
    from: Arc<TestStore>,
    to: Arc<TestStore>,
    root: PathBuf,
    from_root: PathBuf,
    _dir: tempfile::TempDir,
}

fn target_identity() -> StoreIdentity {
    StoreIdentity::s3("http://127.0.0.1:9", "b-1", "")
}

fn fixture() -> Fx {
    let dir = private_tempdir();
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let options = Options { durability: Durability::Off, ..Options::default() };
    let db = Arc::new(Database::open(&dir.path().join("data"), schema, options).unwrap());
    let root = dir.path().join("files");
    let from_root = dir.path().join("from");
    let from = TestStore::at(&from_root, StoreIdentity::local());
    let to = TestStore::at(&dir.path().join("to"), target_identity());
    let limits = FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(60), unattached: Duration::from_secs(60) };
    let files = Files::open(&root, db, Arc::new(Key), limits, "https://a.example".into()).unwrap().with_store(from.clone());
    Fx { files: Arc::new(files), from, to, root, from_root, _dir: dir }
}

async fn upload(files: &Files, bytes: &'static [u8]) -> FileRecord {
    let (sender, body) = mpsc::channel(2);
    sender.try_send(Ok(Bytes::from_static(bytes))).unwrap();
    drop(sender);
    let put = PutFile { owner: None, name: "a.bin", claimed_type: None };
    files.put(put, body).await.unwrap()
}

fn recorded(files: &Files) -> Option<String> {
    match files.database().files(FilesOp::StoreGet).unwrap() {
        FilesAnswer::Store(text) => text,
        other => panic!("not a store answer: {other:?}"),
    }
}

fn temp_area_is_empty(root: &Path) -> bool {
    std::fs::read_dir(root.join("tmp")).unwrap().next().is_none()
}

/// Three blobs: two uploads of other bytes, and one thumbnail (the two uploads of the same bytes are one blob).
async fn three_blobs(fx: &Fx) -> Vec<String> {
    let one = upload(&fx.files, b"one").await;
    let same = upload(&fx.files, b"one").await;
    let two = upload(&fx.files, b"two").await;
    assert_eq!(one.hash, same.hash);
    let thumb = fx.files.put_thumb(&two.hash, "200x200", b"webp-bytes".to_vec()).await.unwrap().unwrap();
    let mut hashes = vec![one.hash, two.hash, thumb.0];
    hashes.sort();
    hashes
}

/// M1: each blob that a row names (file blobs and thumbnails) is copied; the source keeps each; the store switches.
#[tokio::test]
async fn each_blob_is_copied_then_the_store_switches() {
    let fx = fixture();
    let hashes = three_blobs(&fx).await;
    assert_eq!(recorded(&fx.files), None);

    let report = copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap();

    assert_eq!(report, CopyReport { copied: 3, present: 0 });
    for hash in &hashes {
        assert!(fx.to.exists(hash).await.unwrap(), "the target has {hash}");
        assert!(fx.from.exists(hash).await.unwrap(), "the source keeps {hash}");
    }
    assert_eq!(recorded(&fx.files).as_deref(), Some(target_identity().as_str()));
    assert!(temp_area_is_empty(&fx.root));
}

/// M2: a failure of the target keeps the old store and the source; a second copy ends the work.
#[tokio::test]
async fn a_failure_keeps_the_old_store() {
    let fx = fixture();
    let hashes = three_blobs(&fx).await;
    fx.to.fail_put(2);

    let error = copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap_err();

    assert!(matches!(error, CopyError::Store { .. }), "{error:?}");
    assert_eq!(recorded(&fx.files), None, "the store is unchanged");
    for hash in &hashes {
        assert!(fx.from.exists(hash).await.unwrap(), "the source is untouched");
    }
    assert!(temp_area_is_empty(&fx.root), "no temp file is left");

    fx.to.heal();
    let report = copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap();
    assert_eq!(report, CopyReport { copied: 2, present: 1 });
    assert_eq!(recorded(&fx.files).as_deref(), Some(target_identity().as_str()));
    for hash in &hashes {
        assert!(fx.to.exists(hash).await.unwrap());
    }
}

/// M3: a blob of the source with changed bytes stops the copy: the error names the hash, the target does not get the
/// blob, no switch, no temp file.
#[tokio::test]
async fn changed_bytes_stop_the_copy() {
    let fx = fixture();
    let hashes = three_blobs(&fx).await;
    let changed = hashes[1].clone();
    let path = fx.from_root.join("sha256").join(&changed[0..2]).join(&changed[2..4]).join(&changed);
    std::fs::write(&path, b"other bytes").unwrap();

    let error = copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap_err();

    match error {
        CopyError::Corrupt { hash } => assert_eq!(hash, changed),
        other => panic!("not Corrupt: {other:?}"),
    }
    assert_eq!(recorded(&fx.files), None);
    assert!(!fx.to.exists(&changed).await.unwrap(), "the target does not have the changed blob");
    assert!(temp_area_is_empty(&fx.root));
}

/// M3 twin: bytes that fit their hash pass (the same blob, not changed).
#[tokio::test]
async fn unchanged_bytes_pass() {
    let fx = fixture();
    let hashes = three_blobs(&fx).await;
    let blob = sha256_hex(b"one");
    assert!(hashes.contains(&blob));
    let path = fx.from_root.join("sha256").join(&blob[0..2]).join(&blob[2..4]).join(&blob);
    std::fs::write(&path, b"one").unwrap();
    assert!(copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.is_ok());
}

/// M4: nothing is deleted on either store.
#[tokio::test]
async fn nothing_is_deleted() {
    let fx = fixture();
    let _hashes = three_blobs(&fx).await;
    let before = (fx.from.deletes(), fx.to.deletes());

    copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap();

    assert_eq!((fx.from.deletes(), fx.to.deletes()), before, "the copy deleted nothing");
    // The twin: the counter sees a delete.
    fx.to.delete(&sha256_hex(b"one")).await.unwrap();
    assert_eq!(fx.to.deletes(), before.1 + 1);
}

/// M5: a row whose blob is not in the source stops the copy.
#[tokio::test]
async fn a_missing_blob_stops_the_copy() {
    let fx = fixture();
    let record = upload(&fx.files, b"lost").await;
    fx.from.delete(&record.hash).await.unwrap();

    let error = copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap_err();

    match error {
        CopyError::Missing { hash } => assert_eq!(hash, record.hash),
        other => panic!("not Missing: {other:?}"),
    }
    assert_eq!(recorded(&fx.files), None);
}

/// M6: a blob of the target that has other bytes is not taken as copied: the copy stops and nothing switches.
#[tokio::test]
async fn a_changed_blob_of_the_target_stops_the_copy() {
    let fx = fixture();
    let record = upload(&fx.files, b"one").await;
    let hash = record.hash;
    let path = fx._dir.path().join("to/sha256").join(&hash[0..2]).join(&hash[2..4]).join(&hash);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"other bytes").unwrap();

    let error = copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap_err();

    assert!(matches!(error, CopyError::TargetCorrupt { .. }), "{error:?}");
    assert_eq!(recorded(&fx.files), None);
}

/// M7: more blobs than one page are all copied (the page is fixed and small).
#[tokio::test]
async fn blobs_past_one_page_are_copied() {
    let fx = fixture();
    let count = ferrobase_data::files::COPY_PAGE + 5;
    for number in 0..count {
        let bytes: &'static [u8] = Box::leak(format!("blob number {number}").into_bytes().into_boxed_slice());
        // The limit of the service allows these small bodies.
        upload(&fx.files, bytes).await;
    }

    let report = copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap();

    assert_eq!(report.copied, u64::try_from(count).unwrap());
    assert_eq!(recorded(&fx.files).as_deref(), Some(target_identity().as_str()));
}

/// M8: a thumbnail row whose blob is not in the source is dropped (it is made again at the next request); the copy goes
/// on and switches. The twin is M5: a missing blob of a file still stops the copy.
#[tokio::test]
async fn a_thumbnail_that_cannot_be_copied_is_dropped() {
    let fx = fixture();
    let two = upload(&fx.files, b"two").await;
    let thumb = fx.files.put_thumb(&two.hash, "200x200", b"webp-bytes".to_vec()).await.unwrap().unwrap();
    fx.from.delete(&thumb.0).await.unwrap();

    let report = copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap();

    assert_eq!(report, CopyReport { copied: 1, present: 0 });
    assert_eq!(fx.files.thumb(&two.hash, "200x200").await.unwrap(), None, "the row is gone");
    assert!(fx.to.exists(&two.hash).await.unwrap());
    assert_eq!(recorded(&fx.files).as_deref(), Some(target_identity().as_str()));
}

/// M9: the text of a store failure holds the text of the store error.
#[tokio::test]
async fn a_store_failure_has_its_cause() {
    let fx = fixture();
    let _hashes = three_blobs(&fx).await;
    fx.to.fail_put(1);
    let error = copy_blobs(&fx.files, fx.from.as_ref(), fx.to.as_ref()).await.unwrap_err();
    assert!(error.to_string().contains("the target failed"), "{error}");
}
