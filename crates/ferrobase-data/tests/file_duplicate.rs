//! The files service for a package (plan dav-1b, Task 5): no space, a limit of the caller, and a duplicate row of a blob.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time; a body is a channel that the test fills; each test has its own
//! 0700 tempdir; the clock is a `TestClock`.
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::files::{
    BlobStore, BlobStream, ByteRange, FileLimits, FileRecord, FileUrlKey, Files, LocalBlobs, PresignGet, PutError, PutFile, StoreFuture,
    StoreIdentity, TempBlob,
};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema, TestClock};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

const SCHEMA: &str = r#"{"formatVersion": 6, "collections": {}}"#;

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

/// A store whose `put` fails with `kind`, or that works as the local store when `kind` is `None`.
#[derive(Debug)]
struct FailingStore {
    inner: LocalBlobs,
    kind: Option<io::ErrorKind>,
}

impl BlobStore for FailingStore {
    fn put<'a>(&'a self, hash: &'a str, temp: TempBlob) -> StoreFuture<'a, ()> {
        match self.kind {
            // The temp file goes with the value, as for a store that fails after it took the file.
            Some(kind) => Box::pin(async move { Err(io::Error::from(kind)) }),
            None => BlobStore::put(&self.inner, hash, temp),
        }
    }

    fn open<'a>(&'a self, hash: &'a str, range: Option<ByteRange>) -> StoreFuture<'a, BlobStream> {
        BlobStore::open(&self.inner, hash, range)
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

struct Fx {
    db: Arc<Database>,
    files: Files,
    root: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// A service over a store that fails its `put` with `kind`; `max_upload_bytes` is 1024.
fn open(kind: Option<io::ErrorKind>) -> Fx {
    let dir = private_tempdir();
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let options = Options { clock: Arc::new(TestClock::at(NOW)), durability: Durability::Off, ..Options::default() };
    let db = Arc::new(Database::open(&dir.path().join("data"), schema, options).unwrap());
    let root = dir.path().join("files");
    let limits = FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(3600), unattached: Duration::from_secs(86_400) };
    let files = Files::open(&root, db.clone(), Arc::new(Key), limits, "https://a.example".into()).unwrap();
    let store = FailingStore { inner: LocalBlobs::at(&root).unwrap(), kind };
    Fx { db, files: files.with_store(Arc::new(store)), root, _dir: dir }
}

fn body(bytes: &[u8]) -> mpsc::Receiver<Result<Bytes, io::Error>> {
    let (sender, receiver) = mpsc::channel(2);
    sender.try_send(Ok(Bytes::copy_from_slice(bytes))).unwrap();
    receiver
}

fn put_file() -> PutFile<'static> {
    PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") }
}

fn temp_area_is_empty(root: &Path) -> bool {
    std::fs::read_dir(root.join("tmp")).unwrap().next().is_none()
}

impl Fx {
    fn rows(&self) -> i64 {
        self.db.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _files", [], |row| row.get(0))).unwrap()
    }

    async fn put(&self, bytes: &[u8]) -> FileRecord {
        let owner = ferrobase_data::UserId::from("u1");
        let put = PutFile { owner: Some(&owner), name: "a.txt", claimed_type: Some("text/plain") };
        self.files.put(put, body(bytes)).await.unwrap()
    }
}

/// Q4: `StorageFull` and `QuotaExceeded` are stable kinds that a store gives; each is `NoSpace`.
#[tokio::test]
async fn a_full_store_is_no_space() {
    for kind in [io::ErrorKind::StorageFull, io::ErrorKind::QuotaExceeded] {
        let fx = open(Some(kind));
        let result = fx.files.put(put_file(), body(b"hello")).await;
        assert_eq!(result, Err(PutError::NoSpace), "{kind:?}");
    }
}

/// F1: a put that is refused for no space leaves no temp file and no row. The twin: another error is `Storage`.
#[tokio::test]
async fn no_space_leaves_no_temp_file_and_no_row() {
    let fx = open(Some(io::ErrorKind::StorageFull));
    let result = fx.files.put(put_file(), body(b"hello")).await;
    assert_eq!(result, Err(PutError::NoSpace));
    assert!(temp_area_is_empty(&fx.root));
    assert_eq!(fx.rows(), 0);

    let other = open(Some(io::ErrorKind::Other));
    let result = other.files.put(put_file(), body(b"hello")).await;
    assert!(matches!(result, Err(PutError::Storage(_))), "{result:?}");
    assert!(temp_area_is_empty(&other.root));
    assert_eq!(other.rows(), 0);
}

/// F2: the limit of a put is the lower of the limit of the caller and the limit of the service.
#[tokio::test]
async fn a_callers_limit_is_used_when_it_is_lower() {
    let fx = open(None);
    let result = fx.files.put_limited(put_file(), body(&[b'x'; 11]), Some(10)).await;
    assert_eq!(result, Err(PutError::TooLarge { limit: 10 }));

    let result = fx.files.put_limited(put_file(), body(&[b'x'; 1025]), Some(4096)).await;
    assert_eq!(result, Err(PutError::TooLarge { limit: 1024 }));

    // The twins: a body at the limit of the caller, and a body with no limit of the caller, pass.
    let at_limit = fx.files.put_limited(put_file(), body(&[b'x'; 10]), Some(10)).await;
    assert_eq!(at_limit.map(|record| record.size), Ok(10));
    let no_limit = fx.files.put_limited(put_file(), body(&[b'x'; 1024]), None).await;
    assert_eq!(no_limit.map(|record| record.size), Ok(1024));
    assert_eq!(fx.rows(), 2);
    assert!(temp_area_is_empty(&fx.root));
}

async fn read_all(mut stream: BlobStream) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(chunk) = stream.next_chunk().await.unwrap() {
        out.extend_from_slice(&chunk);
    }
    out
}

/// F3: a duplicate is a new unattached row of the same blob; the blob stays after the source row and a sweep.
#[tokio::test]
async fn a_duplicate_names_the_same_blob() {
    let fx = open(None);
    let source = fx.put(b"hello world").await;
    let copy = fx.files.duplicate(&source);
    let Ok(copy) = copy else { panic!("the duplicate gave {copy:?}") };
    assert_ne!(copy.id, source.id);
    assert!(ferrobase_data::is_ulid(&copy.id), "{}", copy.id);
    assert_eq!(copy.hash, source.hash);
    assert_eq!(copy.size, source.size);
    assert_eq!(copy.file_type, source.file_type);
    assert_eq!(copy.name, source.name);
    assert_eq!(copy.owner, source.owner);
    assert_eq!(copy.attached_at, None);
    assert_eq!(copy.place, None);
    assert_eq!(fx.files.get(&copy.id).unwrap(), Some(copy.clone()));

    fx.files.delete_unattached(&source.id).unwrap();
    assert_eq!(fx.files.sweep().await.unwrap(), 0);
    assert!(fx.files.store().exists(&copy.hash).await.unwrap());
    let stream = fx.files.open_blob(&copy, None).await.unwrap();
    assert_eq!(read_all(stream).await, b"hello world");
    assert_eq!(data_encoding::HEXLOWER.encode(&Sha256::digest(b"hello world")), copy.hash);
}

/// F5 (plan dav-2, Task 9): a duplicate for a user is that user's (a DAV COPY by a reader of a share makes a row of the
/// reader, and the attach check takes only a file of the writing user), of the same blob; the source keeps its owner.
/// The twin is F3, which keeps the owner of the source.
#[tokio::test]
async fn a_duplicate_for_a_user_is_owned_by_that_user() {
    let fx = open(None);
    let source = fx.put(b"hello world").await;
    let bob = ferrobase_data::UserId::from("bob");
    let copy = fx.files.duplicate_for(&source, &bob);
    let Ok(copy) = copy else { panic!("the duplicate gave {copy:?}") };
    assert_ne!(copy.id, source.id);
    assert_eq!(copy.hash, source.hash);
    assert_eq!(copy.owner, Some(bob));
    assert_eq!(fx.files.get(&source.id).unwrap().map(|row| row.owner), Some(source.owner.clone()), "the source keeps its owner");
    assert_eq!(copy.attached_at, None);
}

/// F4: a duplicate of a source row that is gone is `not_found` and makes no row. The twin is F3.
#[tokio::test]
async fn a_duplicate_of_a_gone_source_is_not_found() {
    let fx = open(None);
    let source = fx.put(b"hello world").await;
    fx.files.delete_unattached(&source.id).unwrap();
    assert_eq!(fx.rows(), 0);
    let result = fx.files.duplicate(&source);
    assert_eq!(result.map_err(|error| error.code), Err("not_found"));
    assert_eq!(fx.rows(), 0);
}
