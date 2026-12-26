//! The local blob store, the type sniff and the `Files` service (part 1e-2, Task 5).
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. The clock of the database is a `TestClock` that only the test
//! moves; a body is a channel that the test fills; the bytes are fixed texts.
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::files::{
    BlobStream, ByteRange, FileLimits, FileRecord, FileUrlKey, Files, FilesAnswer, FilesOp, FilesTrim, LocalBlobs, PutError, PutFile,
    UrlRefusal, check_name, inline_type, sniff,
};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema, TestClock, UserId, test_id};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

const SCHEMA: &str = r#"{"formatVersion": 7, "collections": {}}"#;

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

/// The SHA-256 of `hello world`.
const HELLO_HASH: &str = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

struct Fx {
    db: Arc<Database>,
    clock: TestClock,
    files: Files,
    root: PathBuf,
    dir: tempfile::TempDir,
}

fn limits() -> FileLimits {
    FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(3600), unattached: Duration::from_secs(86_400) }
}

fn open_files(root: &Path, db: &Arc<Database>) -> Files {
    Files::open(root, db.clone(), Arc::new(Key), limits(), "https://a.example".into()).unwrap()
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(NOW);
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let options = Options { clock: Arc::new(clock.clone()), durability: Durability::Off, ..Options::default() };
    let db = Arc::new(Database::open(&dir.path().join("data"), schema, options).unwrap());
    let root = dir.path().join("files");
    let files = open_files(&root, &db);
    Fx { db, clock, files, root, dir }
}

/// A body that holds the chunks and is closed.
fn body(chunks: &[&[u8]]) -> mpsc::Receiver<Result<Bytes, io::Error>> {
    let (sender, receiver) = mpsc::channel(chunks.len() + 1);
    for chunk in chunks {
        sender.try_send(Ok(Bytes::copy_from_slice(chunk))).unwrap();
    }
    receiver
}

/// The files under `sha256/`, with their paths.
fn blob_files(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, found);
            } else {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(&root.join("sha256"), &mut found);
    found
}

fn tmp_count(root: &Path) -> usize {
    std::fs::read_dir(root.join("tmp")).unwrap().count()
}

fn owner() -> UserId {
    UserId::from("u1")
}

impl Fx {
    async fn put(&self, chunks: &[&[u8]]) -> FileRecord {
        let owner = owner();
        let put = PutFile { owner: Some(&owner), name: "a.txt", claimed_type: Some("text/plain") };
        self.files.put(put, body(chunks)).await.unwrap()
    }

    fn rows(&self) -> i64 {
        self.db.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _files", [], |row| row.get(0))).unwrap()
    }

    fn trash(&self) -> Vec<String> {
        match self.db.files(FilesOp::TrashPage { limit: 10 }) {
            Ok(FilesAnswer::Hashes(hashes)) => hashes,
            other => panic!("the trash page gave {other:?}"),
        }
    }
}

async fn read_all(mut stream: BlobStream) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(chunk) = stream.next_chunk().await.unwrap() {
        assert!(chunk.len() <= 64 * 1024);
        out.extend_from_slice(&chunk);
    }
    out
}

#[test]
fn b1_a_path_is_only_from_a_hash() {
    let dir = ferrobase_testlog::private_tempdir();
    let blobs = LocalBlobs::at(dir.path()).unwrap();
    let hash = "a".repeat(64);
    let path = blobs.path_of(&hash).unwrap();
    assert!(path.starts_with(dir.path()));
    assert!(path.ends_with(format!("sha256/aa/aa/{hash}")), "{path:?}");
    for bad in ["A".repeat(64), "a".repeat(63), format!("../{}", "a".repeat(61)), "g".repeat(64), format!("{}/", "a".repeat(63))] {
        assert_eq!(blobs.path_of(&bad), None, "{bad}");
    }
}

#[tokio::test]
async fn p1_put_stores_one_blob_and_one_row() {
    let fx = open();
    let record = fx.put(&[b"hello ", b"world"]).await;
    assert_eq!(record.size, 11);
    assert_eq!(record.hash, HELLO_HASH);
    assert_eq!(record.file_type, "text/plain");
    assert_eq!(record.owner, Some(owner()));
    assert_eq!(record.name, "a.txt");
    assert_eq!(fx.files.get(&record.id).unwrap(), Some(record));
    let blobs = blob_files(&fx.root);
    assert_eq!(blobs.len(), 1);
    assert_eq!(std::fs::read(&blobs[0]).unwrap(), b"hello world");
    assert_eq!(tmp_count(&fx.root), 0);
    let hash = Sha256::digest(b"hello world");
    assert_eq!(data_encoding::HEXLOWER.encode(&hash), HELLO_HASH);
}

#[tokio::test]
async fn p2_two_uploads_of_one_content_keep_one_blob() {
    let fx = open();
    let first = fx.put(&[b"hello world"]).await;
    let second = fx.put(&[b"hello ", b"world"]).await;
    assert_ne!(first.id, second.id);
    assert_eq!(first.hash, second.hash);
    assert_eq!(fx.rows(), 2);
    assert_eq!(blob_files(&fx.root).len(), 1);
    assert_eq!(tmp_count(&fx.root), 0);
}

#[tokio::test]
async fn p3_an_upload_over_the_limit() {
    let fx = open();
    let chunk = [b'x'; 600];
    let put = PutFile { owner: None, name: "big.bin", claimed_type: None };
    let error = fx.files.put(put, body(&[&chunk, &chunk])).await.unwrap_err();
    assert_eq!(error, PutError::TooLarge { limit: 1024 });
    assert_eq!(fx.rows(), 0);
    assert!(fx.trash().is_empty());
    assert!(blob_files(&fx.root).is_empty());
    assert_eq!(tmp_count(&fx.root), 0);
    // The twin: a body at the limit is stored.
    let exact = [b'y'; 512];
    let put = PutFile { owner: None, name: "ok.bin", claimed_type: None };
    let record = fx.files.put(put, body(&[&exact, &exact])).await.unwrap();
    assert_eq!(record.size, 1024);
    assert_eq!(record.file_type, "application/octet-stream");
}

#[tokio::test]
async fn p4_a_cut_upload_leaves_nothing() {
    let fx = open();
    let (sender, receiver) = mpsc::channel(4);
    sender.try_send(Ok(Bytes::from_static(b"abc"))).unwrap();
    sender.try_send(Err(io::Error::other("gone"))).unwrap();
    let put = PutFile { owner: None, name: "a.txt", claimed_type: None };
    assert_eq!(fx.files.put(put, receiver).await.unwrap_err(), PutError::Cut);
    assert_eq!(fx.rows(), 0);
    assert!(fx.trash().is_empty());
    assert!(blob_files(&fx.root).is_empty());
    assert_eq!(tmp_count(&fx.root), 0);
}

#[tokio::test]
async fn p5_a_crash_between_the_write_and_the_rename() {
    let fx = open();
    std::fs::write(fx.root.join("tmp").join("left-over"), b"half").unwrap();
    assert_eq!(tmp_count(&fx.root), 1);
    let Fx { db, root, files, dir: _dir, clock: _clock } = fx;
    drop(files);
    let again = open_files(&root, &db);
    assert_eq!(tmp_count(&root), 0);
    let rows: i64 = db.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _files", [], |row| row.get(0))).unwrap();
    assert_eq!(rows, 0);
    assert_eq!(again.sweep().await.unwrap(), 0);
}

#[tokio::test]
async fn p6_the_sweep_keeps_a_blob_that_a_row_names() {
    let fx = open();
    let first = fx.put(&[b"hello world"]).await;
    let second = fx.put(&[b"hello world"]).await;
    assert_eq!(fx.trash(), vec![HELLO_HASH.to_string()]);
    fx.files.delete_unattached(&first.id).unwrap();
    assert_eq!(fx.files.sweep().await.unwrap(), 0);
    assert_eq!(blob_files(&fx.root).len(), 1);
    assert!(fx.trash().is_empty());
    fx.files.delete_unattached(&second.id).unwrap();
    assert_eq!(fx.trash(), vec![HELLO_HASH.to_string()]);
    assert_eq!(fx.files.sweep().await.unwrap(), 1);
    assert!(blob_files(&fx.root).is_empty());
    assert!(fx.trash().is_empty());
    assert_eq!(fx.rows(), 0);
    assert_eq!(fx.files.sweep().await.unwrap(), 0);

    // An intent with no row (the crash of ruling 13): the blob is written, the row is not.
    let blobs = LocalBlobs::at(&fx.root).unwrap();
    let (temp, mut file) = blobs.temp().await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut file, b"orphan").await.unwrap();
    file.sync_all().await.unwrap();
    drop(file);
    let hash = data_encoding::HEXLOWER.encode(&Sha256::digest(b"orphan"));
    fx.db.files(FilesOp::Intent { hash: hash.clone() }).unwrap();
    blobs.put(&hash, temp).await.unwrap();
    assert_eq!(blob_files(&fx.root).len(), 1);
    assert_eq!(fx.files.sweep().await.unwrap(), 1);
    assert!(blob_files(&fx.root).is_empty());
    assert!(fx.trash().is_empty());
}

#[tokio::test]
async fn p7_trim_by_the_clock() {
    let fx = open();
    fx.put(&[b"hello world"]).await;
    fx.clock.advance(Duration::from_secs(23 * 3600));
    assert_eq!(fx.files.trim().await.unwrap(), FilesTrim { rows: 0, blobs: 0 });
    assert_eq!(fx.rows(), 1);
    fx.clock.advance(Duration::from_secs(2 * 3600));
    assert_eq!(fx.files.trim().await.unwrap(), FilesTrim { rows: 1, blobs: 1 });
    assert_eq!(fx.rows(), 0);
    assert!(blob_files(&fx.root).is_empty());
}

#[tokio::test]
async fn p8_open_blob_and_ranges() {
    let fx = open();
    let record = fx.put(&[b"hello world"]).await;
    assert_eq!(read_all(fx.files.open_blob(&record, None).await.unwrap()).await, b"hello world");
    let range = Some(ByteRange { start: 6, len: 5 });
    assert_eq!(read_all(fx.files.open_blob(&record, range).await.unwrap()).await, b"world");
    // A range past the end stops at the end of the blob.
    let range = Some(ByteRange { start: 6, len: 500 });
    assert_eq!(read_all(fx.files.open_blob(&record, range).await.unwrap()).await, b"world");
}

#[tokio::test]
async fn p9_a_bad_name_is_refused_before_any_write() {
    let fx = open();
    let put = PutFile { owner: None, name: "a\nb", claimed_type: None };
    assert!(matches!(fx.files.put(put, body(&[b"x"])).await, Err(PutError::Invalid(_))));
    assert_eq!(fx.rows(), 0);
    assert_eq!(tmp_count(&fx.root), 0);
}

#[tokio::test]
async fn p10_a_bad_hash_makes_no_path() {
    let fx = open();
    let blobs = LocalBlobs::at(&fx.root).unwrap();
    let bad = format!("../{}", "a".repeat(61));
    assert!(blobs.exists(&bad).await.is_err());
    assert!(blobs.open(&bad, None).await.is_err());
    assert!(blobs.delete(&bad).await.is_err());
    let (temp, file) = blobs.temp().await.unwrap();
    drop(file);
    assert!(blobs.put(&bad, temp).await.is_err());
    assert_eq!(tmp_count(&fx.root), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn p11_modes_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let fx = open();
    fx.put(&[b"hello world"]).await;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&fx.root), 0o700);
    assert_eq!(mode(&fx.root.join("tmp")), 0o700);
    assert_eq!(mode(&fx.root.join("sha256")), 0o700);
    let blob = blob_files(&fx.root).remove(0);
    assert_eq!(mode(&blob), 0o600);
    assert_eq!(mode(blob.parent().unwrap()), 0o700);
    assert_eq!(mode(blob.parent().unwrap().parent().unwrap()), 0o700);
    assert!(fx.dir.path().exists());
}

#[cfg(unix)]
#[tokio::test]
async fn p12_a_blob_that_cannot_be_deleted_does_not_stop_the_sweep() {
    use std::os::unix::fs::PermissionsExt;
    let fx = open();
    let first = fx.put(&[b"hello world"]).await;
    let second = fx.put(&[b"other content"]).await;
    // The blob with the smaller hash is first in the trash; it is the one that cannot be deleted.
    let (stuck, free) = if first.hash < second.hash { (&first, &second) } else { (&second, &first) };
    fx.files.delete_unattached(&first.id).unwrap();
    fx.files.delete_unattached(&second.id).unwrap();
    let blobs = LocalBlobs::at(&fx.root).unwrap();
    let stuck_dir = blobs.path_of(&stuck.hash).unwrap().parent().unwrap().to_path_buf();
    std::fs::set_permissions(&stuck_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let swept = fx.files.sweep().await;
    std::fs::set_permissions(&stuck_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(swept.unwrap(), 1);
    assert!(!blobs.exists(&free.hash).await.unwrap());
    assert!(blobs.exists(&stuck.hash).await.unwrap());
    assert_eq!(fx.trash(), vec![stuck.hash.clone()]);
    // The twin: the next sweep deletes it when the fault is gone.
    assert_eq!(fx.files.sweep().await.unwrap(), 1);
    assert!(fx.trash().is_empty());
}

#[tokio::test]
async fn p13_a_range_past_the_end_is_empty() {
    let fx = open();
    let record = fx.put(&[b"hello world"]).await;
    for start in [11, 12, 1 << 62, 1 << 63, u64::MAX] {
        let range = Some(ByteRange { start, len: 3 });
        assert_eq!(read_all(fx.files.open_blob(&record, range).await.unwrap()).await, b"", "{start}");
    }
    let range = Some(ByteRange { start: 10, len: 3 });
    assert_eq!(read_all(fx.files.open_blob(&record, range).await.unwrap()).await, b"d");
}

#[tokio::test]
async fn p14_only_the_service_start_empties_tmp() {
    let fx = open();
    let left = fx.root.join("tmp").join("in-flight");
    std::fs::write(&left, b"half").unwrap();
    // A second handle on a live root keeps the temp files of the uploads in flight.
    let blobs = LocalBlobs::at(&fx.root).unwrap();
    assert!(left.exists());
    blobs.clean_tmp().unwrap();
    assert!(!left.exists());
    assert!(fx.root.join("tmp").is_dir());
}

#[test]
fn n1_sniff_and_names() {
    assert_eq!(sniff(PNG, Some("text/html")), "image/png");
    assert_eq!(sniff(b"hello", Some("Text/Plain; charset=utf-8")), "text/plain");
    assert_eq!(sniff(b"hello", Some("not a type")), "application/octet-stream");
    assert_eq!(sniff(b"hello", Some("a/b/c")), "application/octet-stream");
    assert_eq!(sniff(b"hello", Some("*/*")), "application/octet-stream");
    assert_eq!(sniff(b"hello", None), "application/octet-stream");

    // Fact B2: `infer` finds HTML and an XML-prefixed SVG (as `text/xml`), and nothing for a bare `<svg`.
    let html = sniff(b"<!DOCTYPE html><html><body>x</body></html>", Some("image/png"));
    assert_eq!(html, "text/html");
    assert!(!inline_type(&html));
    let xml_svg = sniff(b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>", Some("image/png"));
    assert_eq!(xml_svg, "text/xml");
    assert!(!inline_type(&xml_svg));
    // A bare `<svg` has no answer of `infer`: the claim decides.
    let bare = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
    assert_eq!(sniff(bare, Some("image/png")), "image/png");
    let claimed_svg = sniff(bare, Some("image/svg+xml"));
    assert_eq!(claimed_svg, "image/svg+xml");
    assert!(!inline_type(&claimed_svg));

    for yes in ["image/png", "application/pdf", "audio/mpeg", "video/mp4", "text/plain"] {
        assert!(inline_type(yes), "{yes}");
    }
    for no in ["image/svg+xml", "text/html", "application/xml", "application/octet-stream", "text/xml"] {
        assert!(!inline_type(no), "{no}");
    }

    assert_eq!(check_name("a.txt"), Ok(()));
    assert_eq!(check_name(&"é".repeat(127)), Ok(()));
    assert_eq!(check_name(&"a".repeat(255)), Ok(()));
    let message = "the file name is 1 to 255 bytes of text with no control character";
    for bad in [String::new(), "a".repeat(256), "a\nb".into(), "a\u{7f}".into(), "é".repeat(128)] {
        assert_eq!(check_name(&bad), Err(message.to_string()), "{bad:?}");
    }
}

/// A key whose MAC depends on its seed and on each part, as the HMAC of the binary does.
struct Keyed(u8);

impl FileUrlKey for Keyed {
    fn file_url_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        let mut hash = Sha256::new();
        hash.update([self.0; 32]);
        for part in parts {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        Ok(hash.finalize().into())
    }
}

/// The clock of the URL tests: 1_800_000_000_000.
const URL_NOW: i64 = 1_800_000_000_000;

fn url_fx(seed: u8) -> Fx {
    let fx = open();
    fx.clock.advance(Duration::from_secs(u64::try_from((URL_NOW - NOW) / 1000).unwrap()));
    let files = Files::open(&fx.root, fx.db.clone(), Arc::new(Keyed(seed)), limits(), "https://a.example".into()).unwrap();
    Fx { files, ..fx }
}

fn sig_of(url: &str) -> &str {
    url.split_once("&sig=").map(|(_, sig)| sig).unwrap()
}

/// S1: the signed form, the check that gives the end, and the plain form.
#[test]
fn s1_a_signed_url_round_trip() {
    let fx = url_fx(1);
    let id = test_id("f1");
    let url = fx.files.url(&id, Some(URL_NOW + 60_000)).unwrap();
    assert!(url.starts_with(&format!("https://a.example/api/files/{id}?exp=1800000060000&sig=")), "{url}");
    let sig = sig_of(&url);
    assert_eq!(sig.len(), 43);
    assert_eq!(fx.files.check_signature(&id, "1800000060000", sig), Ok(1_800_000_060_000));
    assert_eq!(fx.files.url(&id, None).unwrap(), format!("https://a.example/api/files/{id}"));
}

/// S3: `url` makes no URL for an id that is not a file id, and signs no negative end.
#[test]
fn s3_url_refuses_a_bad_id_and_a_past_end() {
    let fx = url_fx(1);
    let id = test_id("f1");
    assert!(fx.files.url(&id, Some(URL_NOW)).is_ok(), "the positive control");
    assert!(fx.files.url(&id, Some(0)).is_ok());
    for bad in ["x?exp=1&sig=2#", "../../admin", ""] {
        assert!(fx.files.url(bad, None).is_err(), "{bad:?}");
        assert!(fx.files.url(bad, Some(URL_NOW)).is_err(), "{bad:?}");
    }
    assert!(fx.files.url(&id, Some(-5)).is_err());
}

/// S2: each change of the URL is refused; no read of the database is made (the function has no database access).
#[test]
fn s2_each_change_is_refused() {
    let fx = url_fx(1);
    let id = test_id("f1");
    let url = fx.files.url(&id, Some(URL_NOW + 60_000)).unwrap();
    let sig = sig_of(&url).to_string();
    let exp = "1800000060000";
    assert_eq!(fx.files.check_signature(&id, exp, &sig), Ok(1_800_000_060_000), "the positive control");

    let other = test_id("f2");
    assert_eq!(fx.files.check_signature(&other, exp, &sig), Err(UrlRefusal::Invalid));
    assert_eq!(fx.files.check_signature(&id, "1800000060001", &sig), Err(UrlRefusal::Invalid));
    assert_eq!(fx.files.check_signature(&id, "+1800000060000", &sig), Err(UrlRefusal::Invalid));
    assert_eq!(fx.files.check_signature(&id, "01800000060000", &sig), Err(UrlRefusal::Invalid));
    assert_eq!(fx.files.check_signature(&id, " 1800000060000", &sig), Err(UrlRefusal::Invalid));
    let last = if sig.ends_with('A') { 'B' } else { 'A' };
    let changed = format!("{}{last}", &sig[..42]);
    assert_eq!(fx.files.check_signature(&id, exp, &changed), Err(UrlRefusal::Invalid));
    assert_eq!(fx.files.check_signature(&id, exp, &sig[..42]), Err(UrlRefusal::Invalid));
    assert_eq!(fx.files.check_signature(&id, exp, &format!("{sig}A")), Err(UrlRefusal::Invalid));
    assert_eq!(fx.files.check_signature("../x", exp, &sig), Err(UrlRefusal::Invalid));
    // Other forms of the same signature or end are refused too: a lenient decoder would pass them.
    assert_eq!(fx.files.check_signature(&id, exp, &format!("{sig}=")), Err(UrlRefusal::Invalid), "padding");
    assert_eq!(fx.files.check_signature(&id, exp, &format!("{} ", &sig[..42])), Err(UrlRefusal::Invalid), "a space");
    assert_eq!(fx.files.check_signature(&id, exp, &sig.replace(&sig[..1], "+")), Err(UrlRefusal::Invalid), "standard alphabet");
    // The last character holds 4 bits of the MAC and 2 trailing bits, which are zero; set one of them.
    let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let value = alphabet.find(sig.chars().last().unwrap()).unwrap();
    let trailing = alphabet.chars().nth(value ^ 1).unwrap();
    assert_eq!(fx.files.check_signature(&id, exp, &format!("{}{trailing}", &sig[..42])), Err(UrlRefusal::Invalid), "trailing bits");
    for bad in ["-1800000060000", "9223372036854775808", "abc", "", "1.0", "-0"] {
        assert_eq!(fx.files.check_signature(&id, bad, &sig), Err(UrlRefusal::Invalid), "{bad:?}");
    }

    // A key with other bytes, on a second service over the same database, refuses the URL of the first.
    let second = Files::open(&fx.root, fx.db.clone(), Arc::new(Keyed(8)), limits(), "https://a.example".into()).unwrap();
    assert_eq!(second.check_signature(&id, exp, &sig), Err(UrlRefusal::Invalid));

    // The end of the URL is reached: the true URL is expired, a changed one is still invalid.
    fx.clock.advance(Duration::from_secs(60));
    assert_eq!(fx.files.check_signature(&id, exp, &sig), Err(UrlRefusal::Expired));
    assert_eq!(fx.files.check_signature(&id, "1800000060001", &sig), Err(UrlRefusal::Invalid));
}
