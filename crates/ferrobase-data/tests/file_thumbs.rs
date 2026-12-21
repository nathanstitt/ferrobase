//! Thumbnails in the files service (part 1e-5, Task 6): the thumbnail blob and its row, the failed decode, and the bounded
//! copy of a source blob.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure
//! reaches); no random input; each test has its own 0700 tempdir; a held store step is a `Notify` pair that the test
//! releases.
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::files::{
    BlobStore, BlobStream, ByteRange, FileLimits, FileRecord, FileUrlKey, Files, FilesAnswer, FilesOp, LocalBlobs, PresignGet, PutFile,
    SourceError, StoreFuture, StoreIdentity, TempBlob,
};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc};

/// The one wait that a failure reaches.
const HANG_GUARD: Duration = Duration::from_secs(60);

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

/// A store that counts each call, can hold its next `put`, and can answer the next `open` with other bytes.
#[derive(Debug)]
struct HeldStore {
    inner: LocalBlobs,
    calls: Mutex<Vec<(&'static str, String)>>,
    hold: AtomicBool,
    hold_before: AtomicBool,
    stall: Mutex<Option<mpsc::Receiver<io::Result<Bytes>>>>,
    reached: Notify,
    release: Notify,
    replace: Mutex<Option<Vec<u8>>>,
}

impl HeldStore {
    fn at(root: &Path) -> Arc<HeldStore> {
        Arc::new(HeldStore {
            inner: LocalBlobs::at(root).unwrap(),
            calls: Mutex::new(Vec::new()),
            hold: AtomicBool::new(false),
            hold_before: AtomicBool::new(false),
            stall: Mutex::new(None),
            reached: Notify::new(),
            release: Notify::new(),
            replace: Mutex::new(None),
        })
    }

    fn record(&self, name: &'static str, hash: &str) {
        self.calls.lock().unwrap().push((name, hash.to_string()));
    }

    fn count(&self, name: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|(call, _)| *call == name).count()
    }

    /// The next `put` stores the blob, then waits for `release`.
    fn hold_next_put(&self) {
        self.hold.store(true, Ordering::SeqCst);
    }

    /// The next `put` waits for `release` before it stores the blob.
    fn hold_next_put_before(&self) {
        self.hold_before.store(true, Ordering::SeqCst);
    }

    /// The next `open` gives a stream that the test feeds; the channel holds one chunk.
    fn stall_next_open(&self) -> mpsc::Sender<io::Result<Bytes>> {
        let (sender, receiver) = mpsc::channel(1);
        *self.stall.lock().unwrap() = Some(receiver);
        sender
    }

    async fn put_reached(&self) {
        tokio::time::timeout(HANG_GUARD, self.reached.notified()).await.expect("the put is reached");
    }

    fn release(&self) {
        self.release.notify_one();
    }

    /// The next `open` gives `bytes` whatever the blob holds.
    fn replace_next_open(&self, bytes: &[u8]) {
        *self.replace.lock().unwrap() = Some(bytes.to_vec());
    }
}

impl BlobStore for HeldStore {
    fn put<'a>(&'a self, hash: &'a str, temp: TempBlob) -> StoreFuture<'a, ()> {
        self.record("put", hash);
        Box::pin(async move {
            // Held with the temp file in hand: a cancel here drops the temp file.
            if self.hold_before.swap(false, Ordering::SeqCst) {
                self.reached.notify_one();
                self.release.notified().await;
            }
            BlobStore::put(&self.inner, hash, temp).await?;
            // Held after the blob is stored and before the caller writes its row.
            if self.hold.swap(false, Ordering::SeqCst) {
                self.reached.notify_one();
                self.release.notified().await;
            }
            Ok(())
        })
    }

    fn open<'a>(&'a self, hash: &'a str, range: Option<ByteRange>) -> StoreFuture<'a, BlobStream> {
        self.record("open", hash);
        let replacement = self.replace.lock().unwrap().take();
        let stalled = self.stall.lock().unwrap().take();
        Box::pin(async move {
            if let Some(receiver) = stalled {
                return Ok(BlobStream::from_chunks(receiver, None));
            }
            let Some(bytes) = replacement else { return BlobStore::open(&self.inner, hash, range).await };
            let (sender, receiver) = mpsc::channel(1);
            sender.send(Ok(Bytes::from(bytes))).await.map_err(io::Error::other)?;
            Ok(BlobStream::from_chunks(receiver, None))
        })
    }

    fn delete<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        self.record("delete", hash);
        BlobStore::delete(&self.inner, hash)
    }

    fn exists<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        self.record("exists", hash);
        BlobStore::exists(&self.inner, hash)
    }

    fn presign_get<'a>(&'a self, hash: &'a str, get: PresignGet<'a>) -> StoreFuture<'a, Option<String>> {
        BlobStore::presign_get(&self.inner, hash, get)
    }

    fn identity(&self) -> StoreIdentity {
        BlobStore::identity(&self.inner)
    }
}

struct Fx {
    files: Arc<Files>,
    held: Arc<HeldStore>,
    root: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fx {
    let dir = private_tempdir();
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let options = Options { durability: Durability::Off, ..Options::default() };
    let db = Arc::new(Database::open(&dir.path().join("data"), schema, options).unwrap());
    let root = dir.path().join("files");
    let limits = FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(60), unattached: Duration::from_secs(60) };
    let held = HeldStore::at(&root);
    let files = Files::open(&root, db, Arc::new(Key), limits, "https://a.example".into()).unwrap().with_store(held.clone());
    Fx { files: Arc::new(files), held, root, _dir: dir }
}

async fn upload(files: &Files, bytes: &'static [u8]) -> FileRecord {
    let (sender, body) = mpsc::channel(2);
    sender.try_send(Ok(Bytes::from_static(bytes))).unwrap();
    drop(sender);
    let put = PutFile { owner: None, name: "a.bin", claimed_type: None };
    files.put(put, body).await.unwrap()
}

fn temp_area_is_empty(root: &Path) -> bool {
    std::fs::read_dir(root.join("tmp")).unwrap().next().is_none()
}

fn trash(files: &Files) -> Vec<String> {
    match files.database().files(FilesOp::TrashPage { limit: 100 }).unwrap() {
        FilesAnswer::Hashes(hashes) => hashes,
        _ => panic!("no hashes"),
    }
}

/// U1: a thumbnail is a blob, and a row that names it.
#[tokio::test]
async fn a_thumb_is_stored_and_recorded() {
    let fx = fixture();
    let record = upload(&fx.files, b"src").await;
    let thumb_hash = sha256_hex(b"webp-bytes");

    let got = fx.files.put_thumb(&record.hash, "200x200", b"webp-bytes".to_vec()).await.unwrap();
    assert_eq!(got, Some((thumb_hash.clone(), 10)));
    assert_eq!(fx.files.thumb(&record.hash, "200x200").await.unwrap(), Some(Some((thumb_hash.clone(), 10))));
    assert!(fx.files.store().exists(&thumb_hash).await.unwrap());
    assert!(temp_area_is_empty(&fx.root));
}

/// U2: the thumbnail of a file that has no row is not recorded, and its blob goes at the sweep.
#[tokio::test]
async fn no_row_no_thumb() {
    let fx = fixture();
    let source = sha256_hex(b"no such file");
    let thumb_hash = sha256_hex(b"webp-bytes");

    assert_eq!(fx.files.put_thumb(&source, "200x200", b"webp-bytes".to_vec()).await.unwrap(), None);
    assert_eq!(fx.files.thumb(&source, "200x200").await.unwrap(), None);
    assert_eq!(trash(&fx.files), vec![thumb_hash.clone()]);
    assert!(fx.files.store().exists(&thumb_hash).await.unwrap());

    assert_eq!(fx.files.sweep().await.unwrap(), 1);
    assert!(!fx.files.store().exists(&thumb_hash).await.unwrap());
    assert!(temp_area_is_empty(&fx.root));
}

/// U3: a sweep cannot delete a thumbnail blob between its put and its row.
#[tokio::test]
async fn a_sweep_during_put_thumb_keeps_the_blob() {
    let fx = fixture();
    let record = upload(&fx.files, b"src").await;
    let thumb_hash = sha256_hex(b"webp-bytes");
    // An earlier `Intent` of the same bytes with no row: the hash is in the trash already.
    fx.files.database().files(FilesOp::Intent { hash: thumb_hash.clone() }).unwrap();

    fx.held.hold_next_put();
    let putting = ferrobase_spawn::spawn({
        let files = fx.files.clone();
        let hash = record.hash.clone();
        async move { files.put_thumb(&hash, "200x200", b"webp-bytes".to_vec()).await }
    });
    fx.held.put_reached().await;

    let sweeping = ferrobase_spawn::spawn({
        let files = fx.files.clone();
        async move { files.sweep().await }
    });
    // The blob is stored and the row is not written: only the pending guard holds the hash. The sweep skips it and ends.
    assert!(fx.files.store().exists(&thumb_hash).await.unwrap());
    assert_eq!(tokio::time::timeout(HANG_GUARD, sweeping).await.expect("the sweep ends").unwrap().unwrap(), 0);
    assert!(fx.files.store().exists(&thumb_hash).await.unwrap());
    assert_eq!(trash(&fx.files), vec![thumb_hash.clone()]);

    fx.held.release();
    let got = tokio::time::timeout(HANG_GUARD, putting).await.expect("the put ends").unwrap().unwrap();
    assert_eq!(got, Some((thumb_hash.clone(), 10)));
    assert!(fx.files.store().exists(&thumb_hash).await.unwrap());
    assert_eq!(fx.files.sweep().await.unwrap(), 0);
    assert!(fx.files.store().exists(&thumb_hash).await.unwrap());
}

/// U4: a failed decode is recorded.
#[tokio::test]
async fn a_failed_decode() {
    let fx = fixture();
    let record = upload(&fx.files, b"src").await;
    fx.files.thumb_failed(&record.hash, "64x64").await.unwrap();
    assert_eq!(fx.files.thumb(&record.hash, "64x64").await.unwrap(), Some(None));
    assert_eq!(fx.files.thumb(&record.hash, "32x32").await.unwrap(), None);
}

/// U5: a source copy is bounded by the row and by the bytes.
#[tokio::test]
async fn a_source_copy() {
    let fx = fixture();
    let record = upload(&fx.files, b"src").await;

    let mut copy = fx.files.source_copy(&record, 1024).await.unwrap();
    let mut text = String::new();
    copy.file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "src");
    drop(copy);
    assert!(temp_area_is_empty(&fx.root));

    let opens = fx.held.count("open");
    assert_eq!(fx.files.source_copy(&record, 2).await.unwrap_err(), SourceError::TooLarge);
    assert_eq!(fx.held.count("open"), opens);

    assert!(fx.files.store().delete(&record.hash).await.unwrap());
    assert_eq!(fx.files.source_copy(&record, 1024).await.unwrap_err(), SourceError::Missing);
    assert!(temp_area_is_empty(&fx.root));
}

/// U6: a store that ends the body early is a store error, and the temp file goes.
#[tokio::test]
async fn a_short_source_is_a_store_error() {
    let fx = fixture();
    let record = upload(&fx.files, b"src").await;
    fx.held.replace_next_open(b"sr");
    let error = fx.files.source_copy(&record, 1024).await.unwrap_err();
    assert_eq!(error, SourceError::Store(ErrorKind::UnexpectedEof));
    assert!(temp_area_is_empty(&fx.root));
}

/// U7: a store that gives other bytes of the right length is a store error (the hash of the copy is the hash of the row).
#[tokio::test]
async fn other_bytes_are_a_store_error() {
    let fx = fixture();
    let record = upload(&fx.files, b"src").await;
    fx.held.replace_next_open(b"srd");
    let error = fx.files.source_copy(&record, 1024).await.unwrap_err();
    assert_eq!(error, SourceError::Store(ErrorKind::InvalidData));
    assert!(temp_area_is_empty(&fx.root));
}

/// U8: a store that gives more bytes than the row says is stopped, and the copy is not made.
#[tokio::test]
async fn a_long_source_is_refused() {
    let fx = fixture();
    let record = upload(&fx.files, b"src").await;
    fx.held.replace_next_open(b"srcs");
    let error = fx.files.source_copy(&record, 1024).await.unwrap_err();
    assert_eq!(error, SourceError::Store(ErrorKind::InvalidData));
    // A body over the limit of the caller is still a store that lies: the row is within the limit.
    let record = upload(&fx.files, b"abcdef").await;
    fx.held.replace_next_open(&[b'a'; 40]);
    assert_eq!(fx.files.source_copy(&record, 8).await.unwrap_err(), SourceError::Store(ErrorKind::InvalidData));
    assert!(temp_area_is_empty(&fx.root));
}

/// U9: a cancelled `source_copy` leaves no temp file.
#[tokio::test]
async fn a_cancelled_source_copy_leaves_no_temp_file() {
    let fx = fixture();
    let record = upload(&fx.files, b"src").await;
    let feed = fx.held.stall_next_open();
    let copying = ferrobase_spawn::spawn({
        let files = fx.files.clone();
        async move { files.source_copy(&record, 1024).await }
    });
    // The channel holds one chunk: the second send ends only after the copy took the first, so the temp file exists.
    feed.send(Ok(Bytes::from_static(b"s"))).await.unwrap();
    feed.send(Ok(Bytes::from_static(b"r"))).await.unwrap();
    copying.abort();
    assert!(copying.await.unwrap_err().is_cancelled());
    assert!(temp_area_is_empty(&fx.root));
}

/// U10: a cancelled `put_thumb` leaves no temp file.
#[tokio::test]
async fn a_cancelled_put_thumb_leaves_no_temp_file() {
    let fx = fixture();
    let record = upload(&fx.files, b"src").await;
    fx.held.hold_next_put_before();
    let putting = ferrobase_spawn::spawn({
        let files = fx.files.clone();
        let hash = record.hash.clone();
        async move { files.put_thumb(&hash, "200x200", b"webp-bytes".to_vec()).await }
    });
    fx.held.put_reached().await;
    assert!(!temp_area_is_empty(&fx.root));
    putting.abort();
    assert!(putting.await.unwrap_err().is_cancelled());
    assert!(temp_area_is_empty(&fx.root));
}
