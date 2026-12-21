//! The `BlobStore` trait over the local store, the chunk streams and the `Files` service over a given store (part 1e-5,
//! Task 1).
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure
//! reaches); no random input; each test has its own 0700 tempdir; a held store step is a `Notify` pair that the test
//! releases.
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::files::{
    BlobStore, BlobStream, ByteRange, FileLimits, FileRecord, FileUrlKey, Files, LocalBlobs, PresignGet, PutFile, StoreFuture,
    StoreIdentity, TempBlob,
};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, Semaphore, mpsc};

/// The one wait that a failure reaches.
const HANG_GUARD: Duration = Duration::from_secs(60);

const SCHEMA: &str = r#"{"formatVersion": 6, "collections": {}}"#;

/// The SHA-256 of `hello world`.
const HELLO_HASH: &str = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

struct Fx {
    files: Files,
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
    let files = Files::open(&root, db, Arc::new(Key), limits, "https://a.example".into()).unwrap();
    Fx { files, root, _dir: dir }
}

fn body(bytes: &'static [u8]) -> mpsc::Receiver<Result<Bytes, io::Error>> {
    let (sender, receiver) = mpsc::channel(2);
    sender.try_send(Ok(Bytes::from_static(bytes))).unwrap();
    receiver
}

async fn upload(files: &Files, bytes: &'static [u8]) -> FileRecord {
    let put = PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") };
    files.put(put, body(bytes)).await.unwrap()
}

async fn read_all(mut stream: BlobStream) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(chunk) = stream.next_chunk().await.unwrap() {
        out.extend_from_slice(&chunk);
    }
    out
}

/// A temp file of `bytes` in the temp area of `blobs`.
async fn temp_of(blobs: &LocalBlobs, bytes: &[u8]) -> TempBlob {
    let (temp, mut file) = blobs.temp().await.unwrap();
    file.write_all(bytes).await.unwrap();
    file.flush().await.unwrap();
    temp
}

/// A store that counts each call and can hold its next `delete`.
#[derive(Debug)]
struct HeldStore {
    inner: LocalBlobs,
    calls: Mutex<Vec<(&'static str, String)>>,
    hold: AtomicBool,
    reached: Notify,
    release: Notify,
}

impl HeldStore {
    fn at(root: &Path) -> Arc<HeldStore> {
        Arc::new(HeldStore {
            inner: LocalBlobs::at(root).unwrap(),
            calls: Mutex::new(Vec::new()),
            hold: AtomicBool::new(false),
            reached: Notify::new(),
            release: Notify::new(),
        })
    }

    fn record(&self, name: &'static str, hash: &str) {
        self.calls.lock().unwrap().push((name, hash.to_string()));
    }

    fn count(&self, name: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|(call, _)| *call == name).count()
    }

    fn names_for(&self, hash: &str) -> Vec<&'static str> {
        self.calls.lock().unwrap().iter().filter(|(_, called)| called == hash).map(|(call, _)| *call).collect()
    }

    fn hold_next_delete(&self) {
        self.hold.store(true, Ordering::SeqCst);
    }

    async fn delete_reached(&self) {
        tokio::time::timeout(HANG_GUARD, self.reached.notified()).await.expect("the delete is reached");
    }

    fn release(&self) {
        self.release.notify_one();
    }
}

impl BlobStore for HeldStore {
    fn put<'a>(&'a self, hash: &'a str, temp: TempBlob) -> StoreFuture<'a, ()> {
        self.record("put", hash);
        BlobStore::put(&self.inner, hash, temp)
    }

    fn open<'a>(&'a self, hash: &'a str, range: Option<ByteRange>) -> StoreFuture<'a, BlobStream> {
        self.record("open", hash);
        BlobStore::open(&self.inner, hash, range)
    }

    fn delete<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        self.record("delete", hash);
        Box::pin(async move {
            if self.hold.swap(false, Ordering::SeqCst) {
                self.reached.notify_one();
                self.release.notified().await;
            }
            BlobStore::delete(&self.inner, hash).await
        })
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

/// T1: each method of the trait on the local store.
#[tokio::test]
async fn the_local_store_through_the_trait() {
    let dir = private_tempdir();
    let blobs = LocalBlobs::at(dir.path()).unwrap();
    let store: &dyn BlobStore = &blobs;

    let temp = temp_of(&blobs, b"hello world").await;
    assert!(temp.path().is_some());
    store.put(HELLO_HASH, temp).await.unwrap();
    assert!(store.exists(HELLO_HASH).await.unwrap());
    assert_eq!(read_all(store.open(HELLO_HASH, None).await.unwrap()).await, b"hello world");
    let range = Some(ByteRange { start: 6, len: 5 });
    assert_eq!(read_all(store.open(HELLO_HASH, range).await.unwrap()).await, b"world");
    let get = PresignGet { life: Duration::from_secs(60), content_type: "text/plain", disposition: "inline", cache_control: "private" };
    assert_eq!(store.presign_get(HELLO_HASH, get).await.unwrap(), None);
    assert_eq!(store.identity(), StoreIdentity::local());
    assert!(store.identity().is_local());

    assert!(store.delete(HELLO_HASH).await.unwrap());
    assert!(!store.delete(HELLO_HASH).await.unwrap());
    assert!(!store.exists(HELLO_HASH).await.unwrap());
    let missing = store.open(HELLO_HASH, None).await.unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::NotFound);

    let bad = "../../etc";
    let temp = temp_of(&blobs, b"x").await;
    assert_eq!(store.put(bad, temp).await.unwrap_err().kind(), ErrorKind::InvalidInput);
    assert_eq!(store.exists(bad).await.unwrap_err().kind(), ErrorKind::InvalidInput);
    assert_eq!(store.open(bad, None).await.err().map(|error| error.kind()), Some(ErrorKind::InvalidInput));
    assert_eq!(store.delete(bad).await.unwrap_err().kind(), ErrorKind::InvalidInput);
}

/// T2: a stream of chunks, an error item, and the permit.
#[tokio::test]
async fn a_stream_of_chunks() {
    let (sender, receiver) = mpsc::channel(4);
    sender.send(Ok(Bytes::from_static(b"a"))).await.unwrap();
    sender.send(Ok(Bytes::from_static(b"b"))).await.unwrap();
    drop(sender);
    let mut stream = BlobStream::from_chunks(receiver, None);
    assert_eq!(stream.next_chunk().await.unwrap(), Some(Bytes::from_static(b"a")));
    assert_eq!(stream.next_chunk().await.unwrap(), Some(Bytes::from_static(b"b")));
    assert_eq!(stream.next_chunk().await.unwrap(), None);

    let (sender, receiver) = mpsc::channel(4);
    sender.send(Ok(Bytes::from_static(b"a"))).await.unwrap();
    sender.send(Err(io::Error::from(ErrorKind::UnexpectedEof))).await.unwrap();
    let mut stream = BlobStream::from_chunks(receiver, None);
    assert_eq!(stream.next_chunk().await.unwrap(), Some(Bytes::from_static(b"a")));
    assert_eq!(stream.next_chunk().await.unwrap_err().kind(), ErrorKind::UnexpectedEof);
    // The error ended the stream.
    assert_eq!(stream.next_chunk().await.unwrap(), None);

    let slots = Arc::new(Semaphore::new(1));
    let (_sender, receiver) = mpsc::channel(1);
    let permit = slots.clone().try_acquire_owned().unwrap();
    let stream = BlobStream::from_chunks(receiver, Some(permit));
    assert!(slots.try_acquire().is_err());
    drop(stream);
    assert!(slots.try_acquire().is_ok());
}

/// T3: the service puts, opens and deletes through the store that it was given.
#[tokio::test]
async fn files_use_the_given_store() {
    let fx = fixture();
    let held = HeldStore::at(&fx.root);
    let files = fx.files.with_store(held.clone());

    let record = upload(&files, b"xyz").await;
    assert_eq!(held.count("put"), 1);
    assert_eq!(read_all(files.open_blob(&record, None).await.unwrap()).await, b"xyz");
    assert_eq!(held.count("open"), 1);

    files.delete_unattached(&record.id).unwrap();
    assert_eq!(files.sweep().await.unwrap(), 1);
    assert_eq!(held.count("delete"), 1);
    assert!(!held.inner.exists(&record.hash).await.unwrap());
}

/// The twin of T3: a second file with the same bytes keeps the blob.
#[tokio::test]
async fn a_kept_twin_keeps_the_blob() {
    let fx = fixture();
    let held = HeldStore::at(&fx.root);
    let files = fx.files.with_store(held.clone());

    let first = upload(&files, b"xyz").await;
    let second = upload(&files, b"xyz").await;
    assert_eq!(first.hash, second.hash);
    files.delete_unattached(&first.id).unwrap();
    assert_eq!(files.sweep().await.unwrap(), 0);
    assert_eq!(held.count("delete"), 0);
    assert!(held.inner.exists(&first.hash).await.unwrap());
}

/// T4: the mark of a sweep spans the delete of the store, so an upload of the same hash waits for it.
#[tokio::test]
async fn the_mark_spans_the_delete() {
    let fx = fixture();
    let held = HeldStore::at(&fx.root);
    let files = Arc::new(fx.files.with_store(held.clone()));

    let first = upload(&files, b"same").await;
    files.delete_unattached(&first.id).unwrap();
    let mut waits = files.mark_waits();
    assert_eq!(*waits.borrow(), 0);

    held.hold_next_delete();
    let sweeper = ferrobase_spawn::spawn({
        let files = files.clone();
        async move { files.sweep().await }
    });
    held.delete_reached().await;

    let mut uploader = ferrobase_spawn::spawn({
        let files = files.clone();
        async move { upload(&files, b"same").await }
    });
    // An upload that is not held by the mark ends at once: that is a failure, so the wait must not hang on it.
    tokio::time::timeout(HANG_GUARD, async {
        tokio::select! {
            waited = waits.wait_for(|count| *count == 1) => { waited.unwrap(); }
            ended = &mut uploader => panic!("the upload ended while the mark was held: {ended:?}"),
        }
    })
    .await
    .expect("the upload waits for the mark");
    assert_eq!(held.count("put"), 1);

    held.release();
    let swept = tokio::time::timeout(HANG_GUARD, sweeper).await.expect("the sweep ends").unwrap().unwrap();
    assert_eq!(swept, 1);
    let second = tokio::time::timeout(HANG_GUARD, uploader).await.expect("the upload ends").unwrap();

    let names = held.names_for(&first.hash);
    let tail: Vec<&str> = names.iter().rev().take(2).rev().copied().collect();
    assert_eq!(tail, vec!["delete", "put"], "{names:?}");
    assert!(held.inner.exists(&second.hash).await.unwrap());
    assert!(files.get(&second.id).unwrap().is_some());
    assert_eq!(held.count("put"), 2);
}

/// The twin of T4: an upload of other bytes does not wait for the held delete.
#[tokio::test]
async fn another_hash_does_not_wait_for_the_mark() {
    let fx = fixture();
    let held = HeldStore::at(&fx.root);
    let files = Arc::new(fx.files.with_store(held.clone()));

    let first = upload(&files, b"same").await;
    files.delete_unattached(&first.id).unwrap();
    let waits = files.mark_waits();

    held.hold_next_delete();
    let sweeper = ferrobase_spawn::spawn({
        let files = files.clone();
        async move { files.sweep().await }
    });
    held.delete_reached().await;

    let other = tokio::time::timeout(HANG_GUARD, upload(&files, b"other")).await.expect("the upload does not wait");
    assert_ne!(other.hash, first.hash);
    assert_eq!(*waits.borrow(), 0);

    held.release();
    let swept = tokio::time::timeout(HANG_GUARD, sweeper).await.expect("the sweep ends").unwrap().unwrap();
    assert_eq!(swept, 1);
}

/// T5: the identity texts.
#[test]
fn the_identity_texts() {
    let identity = StoreIdentity::s3("https://s3.example", "b-1", "");
    assert_eq!(identity.as_str(), "s3 https://s3.example b-1 ");
    assert!(!identity.is_local());
    assert_eq!(StoreIdentity::parse(identity.as_str()), Some(identity));
    let with_prefix = StoreIdentity::s3("https://s3.example", "b-1", "a/b");
    assert_eq!(with_prefix.as_str(), "s3 https://s3.example b-1 a/b");
    assert_eq!(StoreIdentity::parse(with_prefix.as_str()), Some(with_prefix));
    assert_eq!(StoreIdentity::parse("local"), Some(StoreIdentity::local()));
    assert_eq!(StoreIdentity::local().as_str(), "local");
    for bad in ["s3 x", "ftp a b c", "", "s3 a b c d", "s3  b c", "s3 a  c"] {
        assert_eq!(StoreIdentity::parse(bad), None, "{bad:?}");
    }
}
