//! The tables `_file_thumbs` and `_file_store`, and the sweep rule for thumbnails (part 1e-5, Task 2).
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time; no random input; the hashes are fixed texts;
//! each test has its own 0700 tempdir.
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::files::{
    BLOB_PAGE_MAX, BlobStore, BlobStream, ByteRange, FileLimits, FileRecord, FileUrlKey, Files, FilesAnswer, FilesOp, LocalBlobs, NewFile,
    PresignGet, PutFile, StoreFuture, StoreIdentity, TempBlob,
};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

const SCHEMA: &str = r#"{"formatVersion": 6, "collections": {}}"#;

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

struct Fx {
    files: Files,
    root: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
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
    let put = PutFile { owner: None, name: "a.png", claimed_type: Some("text/plain") };
    files.put(put, body(bytes)).await.unwrap()
}

fn h(digit: char) -> String {
    digit.to_string().repeat(64)
}

fn op(files: &Files, op: FilesOp) -> Result<FilesAnswer, DbError> {
    files.database().files(op)
}

/// A file row with a chosen hash and no blob.
fn row(files: &Files, id: &str, hash: &str) {
    let file = NewFile { id: id.into(), hash: hash.into(), size: 1, file_type: "image/png".into(), name: "a.png".into(), owner: None };
    op(files, FilesOp::Create(file)).unwrap();
}

fn thumb_done(files: &Files, hash: &str, size: &str, thumb: Option<(String, u64)>) -> FilesAnswer {
    op(files, FilesOp::ThumbDone { hash: hash.into(), size: size.into(), thumb }).unwrap()
}

fn thumb_get(files: &Files, hash: &str, size: &str) -> FilesAnswer {
    op(files, FilesOp::ThumbGet { hash: hash.into(), size: size.into() }).unwrap()
}

fn in_use(files: &Files, hash: &str) -> bool {
    match op(files, FilesOp::HashInUse { hash: hash.into() }).unwrap() {
        FilesAnswer::InUse(used) => used,
        other => panic!("not an InUse: {other:?}"),
    }
}

fn trash(files: &Files) -> Vec<String> {
    match op(files, FilesOp::TrashPage { limit: 100 }).unwrap() {
        FilesAnswer::Hashes(mut hashes) => {
            hashes.sort();
            hashes
        }
        other => panic!("not Hashes: {other:?}"),
    }
}

fn blob_page(files: &Files, after: Option<String>, limit: usize) -> Vec<String> {
    match op(files, FilesOp::BlobPage { after, limit }).unwrap() {
        FilesAnswer::Hashes(hashes) => hashes,
        other => panic!("not Hashes: {other:?}"),
    }
}

/// R1: a thumbnail row needs a file row, and the first row stays.
#[tokio::test]
async fn a_thumb_row_needs_a_file_row() {
    let fx = fixture();
    let record = upload(&fx.files, b"img1").await;
    let t = h('c');
    assert_eq!(thumb_done(&fx.files, &record.hash, "200x200", Some((t.clone(), 42))), FilesAnswer::ThumbStored(true));
    assert_eq!(thumb_get(&fx.files, &record.hash, "200x200"), FilesAnswer::Thumb(Some(Some((t.clone(), 42)))));

    let orphan = h('d');
    assert_eq!(thumb_done(&fx.files, &orphan, "200x200", Some((h('e'), 5))), FilesAnswer::ThumbStored(false));
    assert_eq!(thumb_get(&fx.files, &orphan, "200x200"), FilesAnswer::Thumb(None));

    assert_eq!(thumb_done(&fx.files, &record.hash, "200x200", Some((h('f'), 7))), FilesAnswer::ThumbStored(true));
    assert_eq!(thumb_get(&fx.files, &record.hash, "200x200"), FilesAnswer::Thumb(Some(Some((t, 42)))));
}

/// R2: a failed decode is a row with no thumbnail.
#[tokio::test]
async fn a_failed_decode_is_recorded() {
    let fx = fixture();
    let record = upload(&fx.files, b"img1").await;
    assert_eq!(thumb_done(&fx.files, &record.hash, "64x64", None), FilesAnswer::ThumbStored(true));
    assert_eq!(thumb_get(&fx.files, &record.hash, "64x64"), FilesAnswer::Thumb(Some(None)));
}

/// R3: a blob that a thumbnail row names is in use; the twin: a hash with no row is not.
#[tokio::test]
async fn a_thumb_blob_is_in_use() {
    let fx = fixture();
    let record = upload(&fx.files, b"img1").await;
    let t = h('c');
    assert!(!in_use(&fx.files, &t));
    thumb_done(&fx.files, &record.hash, "200x200", Some((t.clone(), 42)));
    assert!(in_use(&fx.files, &t));
    assert!(!in_use(&fx.files, &h('d')));
}

/// R4: a thumbnail goes with the last row of its blob, in the same transaction, and its blob goes to the trash.
#[test]
fn the_last_file_row_frees_its_thumbs() {
    let fx = fixture();
    let (hash, t) = (h('1'), h('c'));
    row(&fx.files, "f1", &hash);
    row(&fx.files, "f2", &hash);
    thumb_done(&fx.files, &hash, "200x200", Some((t.clone(), 42)));

    op(&fx.files, FilesOp::DeleteUnattached { id: "f1".into() }).unwrap();
    assert_eq!(thumb_get(&fx.files, &hash, "200x200"), FilesAnswer::Thumb(Some(Some((t.clone(), 42)))));
    assert_eq!(trash(&fx.files), vec![hash.clone()]);

    op(&fx.files, FilesOp::DeleteUnattached { id: "f2".into() }).unwrap();
    assert_eq!(thumb_get(&fx.files, &hash, "200x200"), FilesAnswer::Thumb(None));
    let mut want = vec![hash, t];
    want.sort();
    assert_eq!(trash(&fx.files), want);
}

/// A store that counts its deletes.
#[derive(Debug)]
struct CountingStore {
    inner: LocalBlobs,
    deleted: Mutex<Vec<String>>,
}

impl CountingStore {
    fn at(root: &Path) -> Arc<CountingStore> {
        Arc::new(CountingStore { inner: LocalBlobs::at(root).unwrap(), deleted: Mutex::new(Vec::new()) })
    }

    fn deletes(&self) -> usize {
        self.deleted.lock().unwrap().len()
    }
}

impl BlobStore for CountingStore {
    fn put<'a>(&'a self, hash: &'a str, temp: TempBlob) -> StoreFuture<'a, ()> {
        BlobStore::put(&self.inner, hash, temp)
    }

    fn open<'a>(&'a self, hash: &'a str, range: Option<ByteRange>) -> StoreFuture<'a, BlobStream> {
        BlobStore::open(&self.inner, hash, range)
    }

    fn delete<'a>(&'a self, hash: &'a str) -> StoreFuture<'a, bool> {
        self.deleted.lock().unwrap().push(hash.to_string());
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

async fn put_blob(store: &CountingStore, hash: &str, bytes: &[u8]) {
    let (temp, mut file) = store.inner.temp().await.unwrap();
    file.write_all(bytes).await.unwrap();
    file.flush().await.unwrap();
    store.inner.put(hash, temp).await.unwrap();
}

/// R5 (security): the sweep keeps each blob that a file row or a thumbnail row names; a thumbnail blob goes only when
/// its file goes.
#[tokio::test]
async fn the_sweep_keeps_each_named_blob() {
    let fx = fixture();
    let store = CountingStore::at(&fx.root);
    let files = fx.files.with_store(store.clone());
    let record = upload(&files, b"img1").await;
    let t = h('c');
    thumb_done(&files, &record.hash, "200x200", Some((t.clone(), 42)));
    put_blob(&store, &t, b"thumb").await;
    op(&files, FilesOp::Intent { hash: record.hash.clone() }).unwrap();
    op(&files, FilesOp::Intent { hash: t.clone() }).unwrap();

    assert_eq!(files.sweep().await.unwrap(), 0);
    assert_eq!(store.deletes(), 0);
    assert!(trash(&files).is_empty());
    assert!(store.inner.exists(&record.hash).await.unwrap());
    assert!(store.inner.exists(&t).await.unwrap());

    // The twin: the file row goes, so both blobs go.
    files.delete_unattached(&record.id).unwrap();
    assert_eq!(files.sweep().await.unwrap(), 2);
    assert_eq!(store.deletes(), 2);
    assert!(!store.inner.exists(&record.hash).await.unwrap());
    assert!(!store.inner.exists(&t).await.unwrap());
}

/// R6: the row of the store identity.
#[test]
fn the_store_row() {
    let fx = fixture();
    let get = || match op(&fx.files, FilesOp::StoreGet).unwrap() {
        FilesAnswer::Store(text) => text,
        other => panic!("not a Store: {other:?}"),
    };
    assert_eq!(get(), None);
    op(&fx.files, FilesOp::StoreSet { identity: "s3 https://s3.example bkt p".into() }).unwrap();
    assert_eq!(get().as_deref(), Some("s3 https://s3.example bkt p"));
    op(&fx.files, FilesOp::StoreSet { identity: "local".into() }).unwrap();
    assert_eq!(get().as_deref(), Some("local"));
    let error = op(&fx.files, FilesOp::StoreSet { identity: "s3 x".into() }).unwrap_err();
    assert_eq!(error.code, "invalid_row");
    assert_eq!(get().as_deref(), Some("local"));
}

/// R7: the page of the hashes that name a blob.
#[test]
fn the_blob_page() {
    let fx = fixture();
    let (h1, t, h2) = (h('1'), h('2'), h('3'));
    row(&fx.files, "f1", &h1);
    row(&fx.files, "f1b", &h1);
    row(&fx.files, "f2", &h2);
    thumb_done(&fx.files, &h1, "200x200", Some((t.clone(), 3)));
    thumb_done(&fx.files, &h1, "64x64", None);

    assert_eq!(blob_page(&fx.files, None, 2), vec![h1.clone(), t.clone()]);
    assert_eq!(blob_page(&fx.files, Some(t), 10), vec![h2]);
    assert_eq!(blob_page(&fx.files, None, 10).len(), 3);
}

/// R8: whether any blob is named.
#[tokio::test]
async fn has_blobs() {
    let fx = fixture();
    assert_eq!(op(&fx.files, FilesOp::HasBlobs).unwrap(), FilesAnswer::InUse(false));
    upload(&fx.files, b"img1").await;
    assert_eq!(op(&fx.files, FilesOp::HasBlobs).unwrap(), FilesAnswer::InUse(true));
}

/// R8b: a blob in the trash is still a blob: the local blobs of deleted files must be swept before S3 is adopted.
#[test]
fn has_blobs_counts_the_trash() {
    let fx = fixture();
    assert_eq!(op(&fx.files, FilesOp::HasBlobs).unwrap(), FilesAnswer::InUse(false));
    op(&fx.files, FilesOp::Intent { hash: h('4') }).unwrap();
    assert_eq!(op(&fx.files, FilesOp::HasBlobs).unwrap(), FilesAnswer::InUse(true));
    op(&fx.files, FilesOp::TrashDone { hash: h('4') }).unwrap();
    assert_eq!(op(&fx.files, FilesOp::HasBlobs).unwrap(), FilesAnswer::InUse(false));
}

/// R9: a size text is checked.
#[test]
fn a_size_text_is_checked() {
    let fx = fixture();
    row(&fx.files, "f1", &h('1'));
    for bad in ["../x", "200", "x200", "20000x1", "", "1x", "0x-1", "1 x1"] {
        let error = op(&fx.files, FilesOp::ThumbDone { hash: h('1'), size: bad.into(), thumb: None }).unwrap_err();
        assert_eq!(error.code, "invalid_row", "{bad:?}");
    }
    assert_eq!(thumb_done(&fx.files, &h('1'), "0x200", None), FilesAnswer::ThumbStored(true));
}

fn store_set(files: &Files, identity: &str) -> Result<FilesAnswer, DbError> {
    op(files, FilesOp::StoreSet { identity: identity.into() })
}

/// The identity text is exact: `local`, or `s3 <endpoint> <bucket> <prefix>` with each part checked.
#[test]
fn a_store_identity_is_strict() {
    for good in [
        "local",
        "s3 https://s3.example b-1 ",
        "s3 https://s3.example:9000 b-1 a/b",
        "s3 https://s3.example/minio my.bucket x",
        "s3 http://127.0.0.1:9000 abc ",
        "s3 http://localhost abc ",
        "s3 http://[::1]:9000 abc ",
    ] {
        assert!(StoreIdentity::parse(good).is_some(), "{good:?}");
    }
    for bad in [
        "s3 not-a-url b ",
        "s3 not-a-url bbb ",
        "local ",
        " local",
        "Local",
        "s3 https://s3.example bbb",
        "s3 https://s3.example bbb  ",
        "s3  https://s3.example bbb ",
        "s3 http://s3.example bbb ",
        "s3 ftp://s3.example bbb ",
        "s3 https://s3.example/ bbb ",
        "s3 https://u@s3.example bbb ",
        "s3 https://u:p@s3.example bbb ",
        "s3 https://s3.example?x=1 bbb ",
        "s3 https://s3.example#x bbb ",
        "s3 https://s3.example bb ",
        "s3 https://s3.example BUCKET ",
        "s3 https://s3.example -bucket ",
        "s3 https://s3.example bucket- ",
        "s3 https://s3.example buck_et ",
        "s3 https://s3.example bucket /a",
        "s3 https://s3.example bucket a/",
        "s3 https://s3.example bucket a//b",
        "s3 https://s3.example bucket ../x",
        "s3 https://s3.example bucket a b",
        "s3 https://s3.example bucket a%2fb",
    ] {
        assert!(StoreIdentity::parse(bad).is_none(), "{bad:?}");
    }
    let fx = fixture();
    for bad in ["s3 not-a-url b ", "s3 not-a-url bbb ", "local ", "s3 http://s3.example bbb "] {
        assert_eq!(store_set(&fx.files, bad).unwrap_err().code, "invalid_row", "{bad:?}");
    }
    assert_eq!(op(&fx.files, FilesOp::StoreGet).unwrap(), FilesAnswer::Store(None));
}

/// A page has a cap: a larger limit gives the cap, and `after` goes on from there.
#[test]
fn the_blob_page_is_capped() {
    let fx = fixture();
    let cap = BLOB_PAGE_MAX;
    for index in 0..=cap {
        row(&fx.files, &format!("f{index}"), &format!("{index:064x}"));
    }
    for asked in [usize::MAX, cap + 1] {
        let page = blob_page(&fx.files, None, asked);
        assert_eq!(page.len(), cap);
    }
    let first = blob_page(&fx.files, None, usize::MAX);
    let rest = blob_page(&fx.files, first.last().cloned(), usize::MAX);
    assert_eq!(rest, vec![format!("{cap:064x}")]);
}

fn trash_has(files: &Files, hash: &str) -> bool {
    trash(files).iter().any(|trashed| trashed == hash)
}

/// P1: a thumbnail blob has the bytes of another file. The sweep keeps it while either row names it.
#[tokio::test]
async fn a_thumb_blob_that_is_also_a_file_blob() {
    let fx = fixture();
    let store = CountingStore::at(&fx.root);
    let files = fx.files.with_store(store.clone());
    let source = upload(&files, b"imgA").await;
    let other = upload(&files, b"imgB").await;
    thumb_done(&files, &source.hash, "200x200", Some((other.hash.clone(), 5)));

    files.delete_unattached(&other.id).unwrap();
    assert_eq!(files.sweep().await.unwrap(), 0);
    assert!(store.inner.exists(&other.hash).await.unwrap());
    assert!(store.inner.exists(&source.hash).await.unwrap());

    files.delete_unattached(&source.id).unwrap();
    assert_eq!(files.sweep().await.unwrap(), 2);
}

/// P2: the same setup; the source goes first, and the blob of the other file stays.
#[tokio::test]
async fn a_file_blob_that_is_also_a_thumb_stays_with_its_file() {
    let fx = fixture();
    let store = CountingStore::at(&fx.root);
    let files = fx.files.with_store(store.clone());
    let source = upload(&files, b"imgA").await;
    let other = upload(&files, b"imgB").await;
    thumb_done(&files, &source.hash, "200x200", Some((other.hash.clone(), 5)));

    files.delete_unattached(&source.id).unwrap();
    assert!(trash_has(&files, &other.hash));
    assert_eq!(files.sweep().await.unwrap(), 1);
    assert!(store.inner.exists(&other.hash).await.unwrap());
    assert!(!store.inner.exists(&source.hash).await.unwrap());
}

/// P3: one thumbnail blob that two sources share stays while one source is left.
#[tokio::test]
async fn a_shared_thumb_stays_with_one_source_left() {
    let fx = fixture();
    let store = CountingStore::at(&fx.root);
    let files = fx.files.with_store(store.clone());
    let first = upload(&files, b"imgA").await;
    let second = upload(&files, b"imgC").await;
    let t = h('c');
    put_blob(&store, &t, b"thumb").await;
    thumb_done(&files, &first.hash, "200x200", Some((t.clone(), 5)));
    thumb_done(&files, &second.hash, "200x200", Some((t.clone(), 5)));

    files.delete_unattached(&first.id).unwrap();
    assert!(in_use(&files, &t));
    assert_eq!(files.sweep().await.unwrap(), 1);
    assert!(store.inner.exists(&t).await.unwrap());
    assert_eq!(thumb_get(&files, &second.hash, "200x200"), FilesAnswer::Thumb(Some(Some((t.clone(), 5)))));

    files.delete_unattached(&second.id).unwrap();
    assert_eq!(files.sweep().await.unwrap(), 2);
    assert!(!store.inner.exists(&t).await.unwrap());
}

/// P4: a batch `Trim` frees the thumbnails of each hash that it deletes, and trashes no NULL.
#[test]
fn a_batch_trim_frees_thumbs() {
    let fx = fixture();
    let (h1, h2, t) = (h('1'), h('2'), h('c'));
    row(&fx.files, "f1", &h1);
    row(&fx.files, "f1b", &h1);
    row(&fx.files, "f2", &h2);
    thumb_done(&fx.files, &h1, "200x200", Some((t.clone(), 4)));
    thumb_done(&fx.files, &h1, "64x64", None);
    thumb_done(&fx.files, &h2, "64x64", None);

    assert_eq!(op(&fx.files, FilesOp::Trim { before: i64::MAX }).unwrap(), FilesAnswer::Trimmed(3));
    for (hash, size) in [(&h1, "200x200"), (&h1, "64x64"), (&h2, "64x64")] {
        assert_eq!(thumb_get(&fx.files, hash, size), FilesAnswer::Thumb(None));
    }
    let mut want = vec![h1, h2, t];
    want.sort();
    assert_eq!(trash(&fx.files), want);
}

/// P5: a thumbnail whose hash is its source's hash is trashed once and is not in use after the file goes.
#[test]
fn a_thumb_of_its_own_hash() {
    let fx = fixture();
    let hash = h('1');
    row(&fx.files, "f1", &hash);
    thumb_done(&fx.files, &hash, "200x200", Some((hash.clone(), 4)));
    assert!(in_use(&fx.files, &hash));
    op(&fx.files, FilesOp::DeleteUnattached { id: "f1".into() }).unwrap();
    assert_eq!(trash(&fx.files), vec![hash.clone()]);
    assert!(!in_use(&fx.files, &hash));
}

/// P8: a lost race. `ThumbStored(true)` says that a row exists, and the row is the first one: the second blob is not named.
#[test]
fn a_lost_thumb_race_keeps_the_first_row() {
    let fx = fixture();
    let hash = h('1');
    row(&fx.files, "f1", &hash);
    thumb_done(&fx.files, &hash, "64x64", None);
    let late = h('d');
    assert_eq!(thumb_done(&fx.files, &hash, "64x64", Some((late.clone(), 9))), FilesAnswer::ThumbStored(true));
    assert_eq!(thumb_get(&fx.files, &hash, "64x64"), FilesAnswer::Thumb(Some(None)));
    assert!(!in_use(&fx.files, &late));
}
