//! The sweep of `Files` over the S3 store: a blob that S3 no longer has must not stay in the trash for good.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time; one `TestClock`; a 0700 tempdir.

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::files::{FileLimits, FileUrlKey, Files, FilesAnswer, FilesOp, PutFile};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema, TestClock};
use ferrobase_s3::test_server::S3Server;
use ferrobase_s3::{S3Blobs, S3Config, S3Error, S3Secret};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

struct Secret;

impl S3Secret for Secret {
    fn generation(&self) -> u64 {
        0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(Some(Zeroizing::new("sweep-test-secret".to_string())))
    }
}

fn trash(files: &Files) -> Vec<String> {
    match files.database().files(FilesOp::TrashPage { limit: 100 }) {
        Ok(FilesAnswer::Hashes(hashes)) => hashes,
        other => panic!("the trash page gave {other:?}"),
    }
}

#[tokio::test]
async fn a_sweep_clears_the_trash_row_of_a_blob_that_s3_does_not_have() {
    let dir = tempfile::tempdir().expect("a tempdir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode 0700");
    let clock = TestClock::at(1_797_206_400_000);
    let server = S3Server::start(Arc::new(clock.clone()), "sweep-bucket", "eu-test-1", "AKIASWEEP", "sweep-test-secret").await;
    let config = S3Config::new(&server.endpoint(), "eu-test-1", "sweep-bucket", "", true, "AKIASWEEP").expect("config");
    let store = S3Blobs::new(config, Arc::new(Secret), Arc::new(clock.clone())).expect("store");

    let schema =
        Schema::from_compiled(&PackageName::parse("app").expect("name"), r#"{"formatVersion": 6, "collections": {}}"#).expect("schema");
    let options = Options { durability: Durability::Off, ..Options::default() };
    let database = Arc::new(Database::open(&dir.path().join("data"), schema, options).expect("database"));
    let limits = FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(60), unattached: Duration::from_secs(60) };
    let files = Files::open(&dir.path().join("files"), database, Arc::new(Key), limits, "https://a.example".into())
        .expect("files")
        .with_store(Arc::new(store));

    let (sender, receiver) = mpsc::channel(2);
    sender.try_send(Ok(Bytes::from_static(b"xyz"))).expect("a chunk");
    drop(sender);
    let put = PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") };
    let record = files.put(put, receiver).await.expect("a put");
    assert!(server.object(&format!("sha256/{}/{}/{}", &record.hash[0..2], &record.hash[2..4], record.hash)).is_some());

    // The blob is gone from the service (a service that answers 404 for a delete of a missing key).
    files.delete_unattached(&record.id).expect("delete the row");
    assert_eq!(trash(&files), vec![record.hash.clone()], "the hash is in the trash");
    server.fail_next("DELETE", 404, 1, "no such key");
    files.sweep().await.expect("a sweep");
    assert!(trash(&files).is_empty(), "the trash row is cleared");
    assert_eq!(server.count("DELETE"), 1);
}
