//! `ferrobase files migrate-store` (plan 1e-5, Task 11): the copy of the blobs between the local store and an S3 bucket,
//! the switch of the recorded store after the last copy, the refusals, and that no secret reaches the output.
//!
//! No test sleeps or polls. Each wait is an event: the ready line, the exit of a child, a held step of the S3 server.
//! `HANG_GUARD` ends a wait on a failure path only. The S3 server of a CLI test runs in the process of the test with the
//! system clock (the child signs with the real time); the two tests of a stalled S3 run the copy in the process of the
//! test with a `TestClock` that the test moves. Each directory is a private (0700) tempdir.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use common::{EXAMPLE, PUBLIC_URL, Server, exit_output, ferrobase, serve_command, token_for};
use ferrobase_data::files::{CopyError, FileLimits, FileUrlKey, Files, FilesAnswer, FilesOp, LocalBlobs, PutFile, copy_blobs};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema, SystemClock, TestClock};
use ferrobase_s3::test_server::S3Server;
use ferrobase_s3::{S3Blobs, S3Config, S3Error, S3Secret};
use ferrobase_sync::test_support::HANG_GUARD;
use rusqlite::OptionalExtension as _;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

const KEY_ID: &str = "mk-key-m";
const BUCKET: &str = "bkt";

fn data_dir() -> tempfile::TempDir {
    tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap()
}

/// Starts `command` and waits for its ready line.
fn start(command: &mut Command) -> Server {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    Server { child, url: ready["url"].as_str().unwrap().to_owned() }
}

async fn s3_server(secret: &str) -> S3Server {
    S3Server::start(Arc::new(SystemClock), BUCKET, "us-east-1", KEY_ID, secret).await
}

/// The env of the S3 keys on `server`, with `files.store` s3 when `store` is true. The secret is not here: it is set in
/// the data directory (`set_secret`).
fn s3_keys_env<'a>(command: &'a mut Command, server: &S3Server, store: bool) -> &'a mut Command {
    if store {
        command.env("FERROBASE_FILES_STORE", "s3");
    }
    command
        .env("FERROBASE_FILES_S3_ENDPOINT", server.endpoint())
        .env("FERROBASE_FILES_S3_BUCKET", BUCKET)
        .env("FERROBASE_FILES_S3_REGION", "us-east-1")
        .env("FERROBASE_FILES_S3_PATH_STYLE", "true")
        .env("FERROBASE_FILES_S3_ACCESS_KEY_ID", KEY_ID)
        .env("FERROBASE_FILES_S3_REDIRECT", "false")
}

fn s3_serve(data: &Path, server: &S3Server) -> Command {
    let mut command = serve_command(Path::new(EXAMPLE), data);
    s3_keys_env(&mut command, server, true);
    command
}

fn local_serve(data: &Path) -> Command {
    serve_command(Path::new(EXAMPLE), data)
}

fn migrate_command(data: &Path, to: &str, json: bool) -> Command {
    let mut command = ferrobase(&["files", "migrate-store", "--to", to, "--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL]);
    if json {
        command.arg("--json");
    }
    command
}

fn upload(url: &str, token: &str, bytes: &[u8]) -> String {
    let response = ureq::post(&format!("{url}/api/files"))
        .set("authorization", &format!("Bearer {token}"))
        .set("x-file-name", "m.txt")
        .set("content-type", "text/plain")
        .send_bytes(bytes)
        .unwrap();
    let body: Value = serde_json::from_str(&response.into_string().unwrap()).unwrap();
    body["id"].as_str().unwrap().to_owned()
}

fn download(url: &str, token: &str, id: &str) -> Vec<u8> {
    let response = ureq::get(&format!("{url}/api/files/{id}")).set("authorization", &format!("Bearer {token}")).call().unwrap();
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes).unwrap();
    bytes
}

fn sha256_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

fn object_key_of(server: &S3Server, bytes: &[u8]) -> String {
    let config = S3Config::new(&server.endpoint(), "us-east-1", BUCKET, "", true, KEY_ID).unwrap();
    config.object_key(&sha256_hex(bytes)).unwrap()
}

/// The identity text of `_file_store`, read with a read-only connection; `None` for no row.
fn store_row(data: &Path) -> Option<String> {
    let db = data.join("db/data.sqlite");
    let connection = ferrobase_data::connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    connection.query_row("SELECT identity FROM _file_store WHERE id = 1", [], |row| row.get(0)).optional().unwrap()
}

fn set_secret(data: &Path, secret: &str) {
    let mut command = ferrobase(&["config", "secret", "set", "files.s3.secretAccessKey", "--value-stdin"]);
    command.args(["--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL, "--json"]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!("{secret}\n").as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

fn blobs_below(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    entries
        .map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() { blobs_below(&path) } else { 1 }
        })
        .sum()
}

/// Everything that the command printed.
fn all_output(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

/// C7: no secret, no signature and no key id in the output.
fn assert_clean(output: &Output, secrets: &[&str]) {
    let text = all_output(output);
    for needle in secrets.iter().chain(&["X-Amz-", KEY_ID]) {
        assert!(!text.contains(needle), "the output holds {needle}: {text}");
    }
}

const SECRET: &str = "secret-of-the-migration";

/// A data directory with two uploads of the local store, made by a `serve` that is then stopped. Gives the data
/// directory, the S3 server, and the (id, bytes) of each upload.
async fn local_deployment(name: &str) -> (tempfile::TempDir, S3Server, Vec<(String, Vec<u8>)>) {
    let data = data_dir();
    let s3 = s3_server(SECRET).await;
    set_secret(data.path(), SECRET);
    let uploaded = {
        let server = start(&mut local_serve(data.path()));
        let token = token_for(data.path(), name);
        [format!("{name}-one").into_bytes(), format!("{name}-two").into_bytes()]
            .into_iter()
            .map(|bytes| (upload(&server.url, &token, &bytes), bytes))
            .collect()
    };
    (data, s3, uploaded)
}

fn json_of(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("not JSON: {}", all_output(output)))
}

/// Serves `data` with S3 and checks that each upload downloads.
fn assert_s3_serves(data: &Path, s3: &S3Server, uploaded: &[(String, Vec<u8>)], owner: &str) {
    let server = start(&mut s3_serve(data, s3));
    let token = token_for(data, owner);
    for (id, bytes) in uploaded {
        assert_eq!(&download(&server.url, &token, id), bytes);
    }
}

fn assert_local_serves(data: &Path, uploaded: &[(String, Vec<u8>)], owner: &str) {
    let server = start(&mut local_serve(data));
    let token = token_for(data, owner);
    for (id, bytes) in uploaded {
        assert_eq!(&download(&server.url, &token, id), bytes);
    }
}

fn s3_identity(s3: &S3Server) -> String {
    format!("s3 {} {BUCKET} ", s3.endpoint())
}

/// C1: both blobs go to the bucket, the disk keeps both, the recorded store is S3, and a `serve` with S3 downloads both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_to_s3() {
    let (data, s3, uploaded) = local_deployment("c1").await;
    assert_eq!(store_row(data.path()), None);

    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true));

    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    let answer = json_of(&output);
    assert_eq!(answer, serde_json::json!({"copied": 2, "present": 0, "store": s3_identity(&s3)}));
    for (_, bytes) in &uploaded {
        assert_eq!(s3.object(&object_key_of(&s3, bytes)).as_deref(), Some(&bytes[..]), "the bucket holds the bytes");
    }
    assert_eq!(blobs_below(&data.path().join("files/sha256")), 2, "the disk keeps both blobs");
    assert_eq!(store_row(data.path()), Some(s3_identity(&s3)));
    assert_clean(&output, &[SECRET]);
    assert_s3_serves(data.path(), &s3, &uploaded, "c1");
}

/// C2: a running server is refused; nothing is sent to the bucket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_server_is_refused() {
    let (data, s3, _uploaded) = local_deployment("c2").await;
    let server = start(&mut local_serve(data.path()));

    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true));

    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    assert_eq!(json_of(&output)["error"]["code"], "server_running");
    assert_eq!(s3.count("PUT"), 0, "no blob was copied");
    assert!(s3.seen().is_empty(), "no request was sent");
    assert_eq!(store_row(data.path()), None);
    assert_clean(&output, &[SECRET]);
    // The twin: with the server stopped, the same command runs.
    drop(server);
    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
}

/// C3: a failed copy keeps the local store; a second run ends the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_copy_keeps_local() {
    let (data, s3, uploaded) = local_deployment("c3").await;
    s3.fail_next("PUT", 500, 1, "mk-c3");

    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", false), &s3, true));

    let text = all_output(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("the store is still local"), "{text}");
    assert!(!text.contains("mk-c3"), "{text}");
    assert!(text.contains("status 500"), "the message names the HTTP status: {text}");
    assert_clean(&output, &[SECRET]);
    assert_eq!(store_row(data.path()), None, "the store is not recorded");
    assert_local_serves(data.path(), &uploaded, "c3");

    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", false), &s3, true));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert!(all_output(&output).contains("copied 2, present 0"), "{}", all_output(&output));
    assert_eq!(store_row(data.path()), Some(s3_identity(&s3)));
}

/// C4: back to local: the blobs that the disk lost and one new blob come from the bucket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn back_to_local() {
    let (data, s3, mut uploaded) = local_deployment("c4").await;
    let first = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true));
    assert_eq!(first.status.code(), Some(0), "{}", all_output(&first));
    // The test removes the blobs of the disk; the old store is the operator's to remove.
    let sha = data.path().join("files/sha256");
    std::fs::remove_dir_all(&sha).unwrap();
    std::fs::create_dir(&sha).unwrap();
    std::fs::set_permissions(&sha, std::fs::Permissions::from_mode(0o700)).unwrap();
    {
        let server = start(&mut s3_serve(data.path(), &s3));
        let token = token_for(data.path(), "c4");
        let bytes = b"c4-three".to_vec();
        uploaded.push((upload(&server.url, &token, &bytes), bytes));
    }
    assert_eq!(blobs_below(&sha), 0, "the S3 serve wrote nothing to the disk");

    // `files.store` is not s3 here: the keys name the store that holds the blobs.
    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "local", true), &s3, false));

    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_eq!(json_of(&output), serde_json::json!({"copied": 3, "present": 0, "store": "local"}));
    assert_eq!(store_row(data.path()).as_deref(), Some("local"));
    assert_eq!(blobs_below(&sha), 3);
    assert_clean(&output, &[SECRET]);
    assert_local_serves(data.path(), &uploaded, "c4");
}

/// C5: the blobs are in the target already.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_to_do() {
    let (data, s3, _uploaded) = local_deployment("c5").await;
    let first = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true));
    assert_eq!(first.status.code(), Some(0), "{}", all_output(&first));
    let puts = s3.count("PUT");

    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", false), &s3, true));

    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert!(all_output(&output).contains("nothing to do"), "{}", all_output(&output));
    assert_eq!(s3.count("PUT"), puts, "nothing was sent");
    assert_clean(&output, &[SECRET]);
}

/// C6: the keys name another bucket than the one that holds the blobs: no copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_bucket_is_refused() {
    let (data, s3, _uploaded) = local_deployment("c6").await;
    let first = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true));
    assert_eq!(first.status.code(), Some(0), "{}", all_output(&first));
    let requests = s3.seen().len();

    let output =
        exit_output(s3_keys_env(&mut migrate_command(data.path(), "local", false), &s3, false).env("FERROBASE_FILES_S3_BUCKET", "other"));

    let text = all_output(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains(&s3_identity(&s3)), "the recorded store: {text}");
    assert!(text.contains(&format!("s3 {} other ", s3.endpoint())), "the configured store: {text}");
    assert_eq!(s3.seen().len(), requests, "no request was sent");
    assert_eq!(store_row(data.path()), Some(s3_identity(&s3)));
    assert_clean(&output, &[SECRET]);
}

/// C8: a bad S3 key stops the command with the key, with no secret; a store that is not s3 stops `--to s3`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_keys_stop_with_a_clear_message() {
    let (data, s3, _uploaded) = local_deployment("c8").await;
    let first = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true));
    assert_eq!(first.status.code(), Some(0), "{}", all_output(&first));

    let bad = exit_output(
        s3_keys_env(&mut migrate_command(data.path(), "local", false), &s3, false).env("FERROBASE_FILES_S3_BUCKET", "Bad_Bucket"),
    );
    let text = all_output(&bad);
    assert_eq!(bad.status.code(), Some(1), "{text}");
    assert!(text.contains("files.s3.bucket"), "{text}");
    assert_clean(&bad, &[SECRET, "Bad_Bucket"]);

    let missing = exit_output(&mut migrate_command(data.path(), "local", false));
    let text = all_output(&missing);
    assert_eq!(missing.status.code(), Some(1), "{text}");
    assert!(text.contains("files.s3.endpoint"), "{text}");

    let (local_data, _s3, _uploaded) = local_deployment("c8b").await;
    let not_s3 = exit_output(&mut migrate_command(local_data.path(), "s3", false));
    let text = all_output(&not_s3);
    assert_eq!(not_s3.status.code(), Some(1), "{text}");
    assert!(text.contains("files.store = s3"), "{text}");
}

/// C9: no secret in the data directory stops the command before any request, and names the key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_secret_stops_the_command() {
    let data = data_dir();
    let s3 = s3_server(SECRET).await;
    {
        let server = start(&mut local_serve(data.path()));
        let token = token_for(data.path(), "c9");
        upload(&server.url, &token, b"c9-one");
    }

    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", false), &s3, true));

    let text = all_output(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("files.s3.secretAccessKey"), "{text}");
    assert!(s3.seen().is_empty(), "no request was sent");
    assert_eq!(store_row(data.path()), None);
}

/// A data directory whose restore was cut in its switch is refused at the database open: the command names the set of the
/// marker, sends nothing, and makes no `db/`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_restore_stops_the_command() {
    use ferrobase_data::restore_marker::{CutRestore, RESTORE_MARKER};
    let data = data_dir();
    let s3 = s3_server(SECRET).await;
    let set = "20251214T030000Z-manual-00000000";
    std::fs::create_dir_all(data.path().join("restore")).unwrap();
    std::fs::write(data.path().join(RESTORE_MARKER), CutRestore::render(set, false, false)).unwrap();

    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", false), &s3, true));

    let text = all_output(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains(set), "{text}");
    assert!(s3.seen().is_empty(), "no request was sent");
    assert!(!data.path().join("db").exists(), "the refused command made the database directory");
}

/// C11: the lock is held for the whole run: while a copy waits at the bucket, a second command is refused, and sends
/// nothing; the first run ends when the bucket goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lock_is_held_for_the_whole_run() {
    let (data, s3, _uploaded) = local_deployment("c11").await;
    let hold = s3.hold("PUT");
    let first = s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    tokio::time::timeout(HANG_GUARD, hold.reached()).await.expect("the first copy reached the bucket");
    let requests = s3.seen().len();

    let second = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true));

    assert_eq!(second.status.code(), Some(1), "{}", all_output(&second));
    assert_eq!(json_of(&second)["error"]["code"], "server_unreachable");
    assert_eq!(s3.seen().len(), requests, "the second command sent nothing");
    assert_eq!(store_row(data.path()), None, "the first run has not switched yet");
    hold.release();
    let output = first.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_eq!(store_row(data.path()), Some(s3_identity(&s3)));
}

/// C12: a refused secret stops the command before a blob moves, with no secret in the message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_secret_stops_the_command() {
    let (data, s3, _uploaded) = local_deployment("c12").await;
    set_secret(data.path(), "the-wrong-secret");

    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", false), &s3, true));

    let text = all_output(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("403"), "{text}");
    assert_eq!(s3.count("PUT"), 0);
    assert_eq!(store_row(data.path()), None);
    assert_clean(&output, &[SECRET, "the-wrong-secret"]);
}

/// C10: a blob of the disk with changed bytes stops the copy; the store stays local.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changed_bytes_stop_the_command() {
    let (data, s3, uploaded) = local_deployment("c10").await;
    let hash = sha256_hex(&uploaded[0].1);
    let path = data.path().join("files/sha256").join(&hash[0..2]).join(&hash[2..4]).join(&hash);
    std::fs::write(&path, b"changed on disk").unwrap();

    let output = exit_output(s3_keys_env(&mut migrate_command(data.path(), "s3", true), &s3, true));

    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    assert_eq!(json_of(&output)["error"]["code"], "blob_corrupt");
    assert!(s3.object(&object_key_of(&s3, &uploaded[0].1)).is_none(), "the changed blob is not in the bucket");
    assert_eq!(store_row(data.path()), None);
    assert_clean(&output, &[SECRET]);
}

// The two tests below run the copy in the process of the test with a clock that the test moves: a stalled bucket ends
// the copy at the deadline of the store, with no real wait.

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

struct FixedSecret(Mutex<String>);

impl S3Secret for FixedSecret {
    fn generation(&self) -> u64 {
        0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(Some(Zeroizing::new(self.0.lock().unwrap_or_else(PoisonError::into_inner).clone())))
    }
}

/// 2026-12-14T00:00:00Z.
const START_MS: i64 = 1_797_206_400_000;

struct Stalled {
    files: Arc<Files>,
    local: LocalBlobs,
    s3: Arc<S3Blobs>,
    server: S3Server,
    clock: TestClock,
    hash: String,
    _dir: tempfile::TempDir,
}

async fn stalled_scene() -> Stalled {
    let clock = TestClock::at(START_MS);
    let server = S3Server::start(Arc::new(clock.clone()), BUCKET, "us-east-1", KEY_ID, SECRET).await;
    let dir = data_dir();
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), r#"{"formatVersion": 6, "collections": {}}"#).unwrap();
    let database =
        Arc::new(Database::open(&dir.path().join("data"), schema, Options { durability: Durability::Off, ..Options::default() }).unwrap());
    let root = dir.path().join("files");
    let limits = FileLimits { max_upload_bytes: 1024 * 1024, url_life: Duration::from_secs(60), unattached: Duration::from_secs(60) };
    let local = LocalBlobs::at(&root).unwrap();
    let files = Files::open(&root, database, Arc::new(Key), limits, "https://a.example".into()).unwrap();
    let (sender, body) = tokio::sync::mpsc::channel(2);
    sender.try_send(Ok(Bytes::from_static(b"a blob that waits for a stalled bucket"))).unwrap();
    drop(sender);
    let record = files.put(PutFile { owner: None, name: "a.bin", claimed_type: None }, body).await.unwrap();
    let config = S3Config::new(&server.endpoint(), "us-east-1", BUCKET, "", true, KEY_ID).unwrap();
    let secret: Arc<dyn S3Secret> = Arc::new(FixedSecret(Mutex::new(SECRET.to_string())));
    let s3 = Arc::new(S3Blobs::new(config, secret, Arc::new(clock.clone())).unwrap());
    Stalled { files: Arc::new(files), local, s3, server, clock, hash: record.hash, _dir: dir }
}

fn recorded(files: &Files) -> Option<String> {
    match files.database().files(FilesOp::StoreGet).unwrap() {
        FilesAnswer::Store(text) => text,
        other => panic!("not a store answer: {other:?}"),
    }
}

/// S1: a PUT that the bucket holds ends at its deadline: the copy fails, the store is not recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_put_ends_the_copy() {
    let scene = stalled_scene().await;
    let hold = scene.server.hold("PUT");
    let copying = ferrobase_log::spawn({
        let files = scene.files.clone();
        let local = scene.local.clone();
        let s3 = scene.s3.clone();
        async move { copy_blobs(&files, &local, s3.as_ref()).await }
    });
    tokio::time::timeout(HANG_GUARD, hold.reached()).await.expect("the PUT reached the bucket");
    // The PUT limit of the store is 120 s.
    scene.clock.advance(Duration::from_secs(121));

    let error = tokio::time::timeout(HANG_GUARD, copying).await.expect("the copy ended").unwrap().expect_err("a stalled bucket");

    assert!(matches!(error, CopyError::Store { kind: std::io::ErrorKind::TimedOut, .. }), "{error:?}");
    assert_eq!(recorded(&scene.files), None);
    assert!(!error.to_string().contains(SECRET));
    assert!(scene.server.object(&scene.s3.config().object_key(&scene.hash).unwrap()).is_none());
    let left = std::fs::read_dir(scene._dir.path().join("files/tmp")).unwrap().count();
    assert_eq!(left, 0, "the failed put left no temp file");
}

/// S2: a source GET that the bucket holds ends at its deadline too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_source_ends_the_copy() {
    let scene = stalled_scene().await;
    let bytes = Bytes::from_static(b"a blob that waits for a stalled bucket");
    scene.server.insert(&scene.s3.config().object_key(&scene.hash).unwrap(), bytes);
    let hold = scene.server.hold("GET");
    let target = LocalBlobs::at(&scene._dir.path().join("target")).unwrap();
    let copying = ferrobase_log::spawn({
        let files = scene.files.clone();
        let s3 = scene.s3.clone();
        async move { copy_blobs(&files, s3.as_ref(), &target).await }
    });
    tokio::time::timeout(HANG_GUARD, hold.reached()).await.expect("the GET reached the bucket");
    scene.clock.advance(Duration::from_secs(31));

    let error = tokio::time::timeout(HANG_GUARD, copying).await.expect("the copy ended").unwrap().expect_err("a stalled bucket");

    assert!(matches!(error, CopyError::Store { kind: std::io::ErrorKind::TimedOut, .. }), "{error:?}");
    assert_eq!(recorded(&scene.files), None);
}
