//! The S3 store at the start of `serve` (plan 1e-5, Task 8): the choice of the store from the keys, the check against
//! `_file_store`, the probe of the bucket, a new secret through the control socket, a stalled bucket at the stop, and
//! that no secret or signature reaches the disk or a log.
//!
//! No test sleeps or polls. Each wait is an event: the ready line, a stderr line (read through a channel), a held step
//! of the S3 server, or the exit of a child; `HANG_GUARD` ends a wait on a failure path only. The S3 server runs in the
//! process of the test with the system clock (the child signs with the real time) and holds its port while a child uses
//! it. Each data directory is a private (0700) tempdir; the files of a stopped server are read after `wait_guarded`.
use crate::common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use common::{EXAMPLE, PUBLIC_URL, Server, exit_output, ferrobase, serve_command, serve_command_public, token_for, wait_guarded};
use ferrobase_data::SystemClock;
use ferrobase_log::read::{Query, read};
use ferrobase_s3::test_server::S3Server;
use ferrobase_sync::test_support::HANG_GUARD;
use rusqlite::OptionalExtension as _;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

const KEY_ID: &str = "mk-key-e";
const BUCKET: &str = "bkt";

/// The stderr of a child, read on a thread of its own; each line comes through a channel.
struct Stderr {
    lines: Receiver<String>,
}

impl Stderr {
    /// Each line up to the end of the stream (the child ended).
    fn rest(&self) -> String {
        let mut text = String::new();
        while let Ok(line) = self.lines.recv_timeout(HANG_GUARD) {
            text.push_str(&line);
            text.push('\n');
        }
        text
    }
}

/// Starts `command` with its stderr in a channel; waits for the ready line.
fn start_logged(command: &mut Command) -> (Server, Stderr) {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (send, lines) = channel();
    ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    (Server { child, url: ready["url"].as_str().unwrap().to_owned() }, Stderr { lines })
}

/// Stops the server in order (SIGTERM) and returns what stderr held in full.
fn stop(server: Server, stderr: &Stderr) -> String {
    drop(server);
    stderr.rest()
}

async fn s3_server(secret: &str) -> S3Server {
    S3Server::start(Arc::new(SystemClock), BUCKET, "us-east-1", KEY_ID, secret).await
}

/// The env of an S3 store on `server`; the secret key only when `secret` is given. The redirect is off: the server proxies.
fn s3_env<'a>(command: &'a mut Command, server: &S3Server, secret: Option<&str>) -> &'a mut Command {
    command
        .env("FERROBASE_FILES_STORE", "s3")
        .env("FERROBASE_FILES_S3_ENDPOINT", server.endpoint())
        .env("FERROBASE_FILES_S3_BUCKET", BUCKET)
        .env("FERROBASE_FILES_S3_REGION", "us-east-1")
        .env("FERROBASE_FILES_S3_PATH_STYLE", "true")
        .env("FERROBASE_FILES_S3_ACCESS_KEY_ID", KEY_ID)
        .env("FERROBASE_FILES_S3_REDIRECT", "false");
    if let Some(secret) = secret {
        command.env("FERROBASE_FILES_S3_SECRET_ACCESS_KEY", secret);
    }
    command
}

fn s3_serve(data: &Path, server: &S3Server, secret: Option<&str>) -> Command {
    let mut command = serve_command(Path::new(EXAMPLE), data);
    s3_env(&mut command, server, secret);
    command
}

fn local_serve(data: &Path) -> Command {
    serve_command(Path::new(EXAMPLE), data)
}

/// `POST /api/files`: the status and the JSON body.
fn upload(url: &str, token: &str, bytes: &[u8]) -> (u16, Value) {
    let answer = ureq::post(&format!("{url}/api/files"))
        .set("authorization", &format!("Bearer {token}"))
        .set("x-file-name", "e.txt")
        .set("content-type", "text/plain")
        .send_bytes(bytes);
    match answer {
        Ok(response) => (response.status(), serde_json::from_str(&response.into_string().unwrap()).unwrap_or(Value::Null)),
        Err(ureq::Error::Status(status, response)) => {
            (status, serde_json::from_str(&response.into_string().unwrap()).unwrap_or(Value::Null))
        }
        Err(error) => panic!("the upload did not get an answer: {error}"),
    }
}

/// `GET /api/files/<id>`: the status, the two headers of the policy and the bytes.
fn download(url: &str, token: &str, id: &str) -> (u16, Option<String>, Option<String>, Vec<u8>) {
    let response = ureq::get(&format!("{url}/api/files/{id}")).set("authorization", &format!("Bearer {token}")).call().unwrap();
    let status = response.status();
    let policy = response.header("content-security-policy").map(ToString::to_string);
    let nosniff = response.header("x-content-type-options").map(ToString::to_string);
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes).unwrap();
    (status, policy, nosniff, bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

/// The key of the object of `bytes` in the bucket of `server` (no prefix).
fn object_key_of(server: &S3Server, bytes: &[u8]) -> String {
    let config = ferrobase_s3::S3Config::new(&server.endpoint(), "us-east-1", BUCKET, "", true, KEY_ID).unwrap();
    config.object_key(&sha256_hex(bytes)).unwrap()
}

/// The identity text of `_file_store`, read with a read-only connection; `None` for no row.
fn store_row(data: &Path) -> Option<String> {
    let db = data.join("db/data.sqlite");
    let connection = ferrobase_data::connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    connection.query_row("SELECT identity FROM _file_store WHERE id = 1", [], |row| row.get(0)).optional().unwrap()
}

fn secret_command(data: &Path, args: &[&str], stdin: &str) {
    let mut command = ferrobase(&["config", "secret"]);
    command.args(args).args(["--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL, "--json"]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

fn set_secret(data: &Path, secret: &str) {
    secret_command(data, &["set", "files.s3.secretAccessKey", "--value-stdin"], &format!("{secret}\n"));
}

fn stderr_text(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn objects_below(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    entries
        .map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() { objects_below(&path) } else { 1 }
        })
        .sum()
}

/// E1: an upload goes to the bucket, not to the disk; a download proxies the bytes with the policy; the identity is
/// recorded for the empty deployment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uploads_go_to_s3() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("secret-e1").await;
    let bytes = b"e1-bytes";
    let (server, stderr) = start_logged(&mut s3_serve(data.path(), &s3, Some("secret-e1")));
    let token = token_for(data.path(), "e1");
    let (status, body) = upload(&server.url, &token, bytes);
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_str().unwrap().to_owned();
    assert_eq!(s3.object(&object_key_of(&s3, bytes)).as_deref(), Some(&bytes[..]), "the bucket holds the bytes");
    assert_eq!(objects_below(&data.path().join("files/sha256")), 0, "the disk holds no blob");
    let (status, policy, nosniff, got) = download(&server.url, &token, &id);
    assert_eq!(status, 200);
    assert_eq!(got, bytes);
    assert!(policy.is_some_and(|policy| policy.contains("sandbox")), "the policy of the download");
    assert_eq!(nosniff.as_deref(), Some("nosniff"));
    let log = stop(server, &stderr);
    assert!(log.contains("files_store_adopted"), "{log}");
    assert_eq!(store_row(data.path()).as_deref(), Some(format!("s3 {} {BUCKET} ", s3.endpoint()).as_str()));
}

/// E2: a store change without the copy stops the start. The twins: an empty deployment adopts S3, the same store
/// starts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_store_check() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("secret-e2").await;
    {
        let (server, _) = start_logged(&mut local_serve(data.path()));
        let token = token_for(data.path(), "e2");
        assert_eq!(upload(&server.url, &token, b"e2-local").0, 200);
    }
    let refused = exit_output(&mut s3_serve(data.path(), &s3, Some("secret-e2")));
    let text = stderr_text(&refused);
    assert_eq!(refused.status.code(), Some(1), "{text}");
    assert!(text.contains("the blobs are in the store local") && text.contains("ferrobase files migrate-store"), "{text}");
    assert_eq!(s3.count("PUT"), 0, "the refused start sent no blob");
    assert_eq!(s3.count("HEAD"), 0, "the refused start sent no request");

    // The twin: an empty deployment adopts S3 and starts again with the same keys.
    let fresh = ferrobase_testlog::private_tempdir();
    let (server, _) = start_logged(&mut s3_serve(fresh.path(), &s3, Some("secret-e2")));
    let token = token_for(fresh.path(), "e2");
    assert_eq!(upload(&server.url, &token, b"e2-s3").0, 200);
    drop(server);
    drop(start_logged(&mut s3_serve(fresh.path(), &s3, Some("secret-e2"))));

    // The other way: the blobs are in S3 and the keys say local.
    let back = exit_output(local_serve(fresh.path()).env("FERROBASE_FILES_STORE", "local"));
    let text = stderr_text(&back);
    assert_eq!(back.status.code(), Some(1), "{text}");
    assert!(text.contains("files.store is local") && text.contains("ferrobase files migrate-store"), "{text}");
}

/// E3: a wrong credential stops the start; no secret and no key id is in the message, and nothing is recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_probe_stops_the_start() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("right").await;
    let refused = exit_output(&mut s3_serve(data.path(), &s3, Some("wrong")));
    let text = stderr_text(&refused);
    assert_eq!(refused.status.code(), Some(1), "{text}");
    for needle in ["files_store_refused", "403", "files.s3.secretAccessKey"] {
        assert!(text.contains(needle), "{needle}: {text}");
    }
    assert!(!text.contains("wrong") && !text.contains(KEY_ID), "{text}");
    assert_eq!(store_row(data.path()), None, "a refused store is not recorded");
    // The twin: the right secret starts.
    drop(start_logged(&mut s3_serve(data.path(), &s3, Some("right"))));
    assert!(store_row(data.path()).is_some());
}

/// E4: an outage does not stop a restart; the next upload passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_store_does_not_stop_the_start() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("secret-e4").await;
    s3.fail_next("HEAD", 503, 1, "mk-e4");
    let (server, stderr) = start_logged(&mut s3_serve(data.path(), &s3, Some("secret-e4")));
    let token = token_for(data.path(), "e4");
    assert_eq!(upload(&server.url, &token, b"e4-bytes").0, 200);
    let log = stop(server, &stderr);
    assert!(log.contains("files_store_unreachable"), "{log}");
    assert!(!log.contains("mk-e4"), "{log}");
}

/// E5: a new secret has effect with no restart: through the control socket of the running server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_secret_through_the_socket() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("s1").await;
    set_secret(data.path(), "s1");
    let (server, _) = start_logged(&mut s3_serve(data.path(), &s3, None));
    let token = token_for(data.path(), "e5");
    assert_eq!(upload(&server.url, &token, b"e5-one").0, 200);
    s3.set_secret("s2");
    assert_eq!(upload(&server.url, &token, b"e5-two").0, 500, "the old secret is refused");
    set_secret(data.path(), "s2");
    assert_eq!(upload(&server.url, &token, b"e5-three").0, 200, "the new secret works with no restart");
}

/// E6: a stalled bucket does not hold the stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_store_does_not_hold_the_stop() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("secret-e6").await;
    let (mut server, stderr) = start_logged(&mut s3_serve(data.path(), &s3, Some("secret-e6")));
    let token = token_for(data.path(), "e6");
    let hold = s3.hold("PUT");
    let url = server.url.clone();
    let stalled = ferrobase_log::spawn_thread(move || {
        // The answer is an error when the server stops.
        let _ = ureq::post(&format!("{url}/api/files"))
            .set("authorization", &format!("Bearer {token}"))
            .set("content-type", "text/plain")
            .send_bytes(b"e6-bytes");
    });
    tokio::time::timeout(HANG_GUARD, hold.reached()).await.expect("the PUT reached the server");
    #[cfg(unix)]
    {
        let pid = i32::try_from(server.child.id()).unwrap();
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM).unwrap();
    }
    let status = wait_guarded(&mut server.child).expect("the server ended with a PUT held");
    assert!(status.success(), "{status:?}\n{}", stderr.rest());
    hold.release();
    stalled.join().unwrap();
}

/// E6, the twin for a download: a body that the bucket stalls after its first bytes does not hold the stop either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_download_does_not_hold_the_stop() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("secret-e6b").await;
    let (mut server, stderr) = start_logged(&mut s3_serve(data.path(), &s3, Some("secret-e6b")));
    let token = token_for(data.path(), "e6b");
    let bytes = b"e6b-bytes-that-are-long-enough";
    let (status, body) = upload(&server.url, &token, bytes);
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_str().unwrap().to_owned();
    s3.stall_next_body(4);
    let dropped = s3.stalled_bodies_dropped();
    let (started, first) = channel();
    let (url, bearer) = (server.url.clone(), token.clone());
    let reader = ferrobase_log::spawn_thread(move || {
        let Ok(response) = ureq::get(&format!("{url}/api/files/{id}")).set("authorization", &format!("Bearer {bearer}")).call() else {
            return;
        };
        let mut reader = response.into_reader();
        let mut one = [0_u8; 1];
        if std::io::Read::read_exact(&mut reader, &mut one).is_ok() {
            // The receiver is gone only when the test ended.
            let _ = started.send(());
        }
        // The read ends with an error when the server stops.
        let mut rest = Vec::new();
        let _ = std::io::Read::read_to_end(&mut reader, &mut rest);
    });
    first.recv_timeout(HANG_GUARD).expect("the first bytes of the stalled body");
    #[cfg(unix)]
    {
        let pid = i32::try_from(server.child.id()).unwrap();
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM).unwrap();
    }
    let status = wait_guarded(&mut server.child).expect("the server ended with a download stalled");
    assert!(status.success(), "{status:?}\n{}", stderr.rest());
    reader.join().unwrap();
    let mut dropped = dropped;
    tokio::time::timeout(HANG_GUARD, dropped.wait_for(|count| *count >= 1))
        .await
        .expect("the stalled body of the bucket was closed")
        .expect("the server of the test is alive");
}

/// E7: no secret and no signature on the disk or in a log; the signature is on the wire.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_secret_on_disk_or_in_the_logs() {
    let data = ferrobase_testlog::private_tempdir();
    let secret = "mk-secret-e7";
    let s3 = s3_server(secret).await;
    let stdin = format!("{secret}\n");
    secret_command(data.path(), &["set", "files.s3.secretAccessKey", "--value-stdin"], &stdin);
    let (server, stderr) = start_logged(&mut s3_serve(data.path(), &s3, None));
    let token = token_for(data.path(), "e7");
    assert_eq!(upload(&server.url, &token, b"e7-bytes").0, 200);
    s3.set_secret("mk-secret-e7-next");
    assert_eq!(upload(&server.url, &token, b"e7-more").0, 500);
    set_secret(data.path(), "mk-secret-e7-next");
    assert_eq!(upload(&server.url, &token, b"e7-last").0, 200);
    let wire = s3.last_query().expect("a request");
    let log = stop(server, &stderr);

    assert!(wire.contains("X-Amz-Signature"), "the signature is on the wire: {wire}");
    let holds = |bytes: &[u8], needle: &str| bytes.windows(needle.len()).any(|window| window == needle.as_bytes());
    assert!(holds(stdin.as_bytes(), secret), "the check sees the secret where it is");
    let mut files = 0;
    for entry in std::fs::read_dir(data.path().join("db")).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        files += 1;
        for needle in [secret, "X-Amz-Signature"] {
            assert!(!holds(&bytes, needle), "a file of db holds {needle}");
        }
    }
    assert!(files > 0, "the files of db were read");
    assert!(!log.contains(secret) && !log.contains("X-Amz-Signature") && !log.contains(KEY_ID), "{log}");
    let query = Query { min_level: tracing::Level::TRACE, since: None, grep: None, limit: 100_000 };
    let canonical = std::fs::canonicalize(data.path()).unwrap();
    let (rows, _) = read(&ferrobase_log::database::log_file(&canonical), &query, 0).unwrap();
    assert!(!rows.is_empty(), "the log database holds rows");
    for row in rows {
        let text = format!("{} {} {}", row.message, row.fields, row.spans);
        assert!(!text.contains(secret) && !text.contains("X-Amz-Signature") && !text.contains(KEY_ID), "{text}");
    }
}

/// E8: S3 with no secret key stops the start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_secret_stops_the_start() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("secret-e8").await;
    let refused = exit_output(&mut s3_serve(data.path(), &s3, None));
    let text = stderr_text(&refused);
    assert_eq!(refused.status.code(), Some(1), "{text}");
    assert!(text.contains("files.s3.secretAccessKey is not set"), "{text}");
    assert_eq!(s3.seen().len(), 0, "no request went out");
}

/// E9: a redirect to a bucket with the origin of the app stops the start; the proxy does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bucket_origin_is_not_the_app_origin() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("secret-e9").await;
    let mut command = serve_command_public(Path::new(EXAMPLE), data.path(), &s3.endpoint());
    s3_env(&mut command, &s3, Some("secret-e9")).env("FERROBASE_FILES_S3_REDIRECT", "true");
    let refused = exit_output(&mut command);
    let text = stderr_text(&refused);
    assert_eq!(refused.status.code(), Some(1), "{text}");
    assert!(text.contains("files.s3.redirect"), "{text}");
    // The twin: with the redirect off, the same start is ready.
    let mut command = serve_command_public(Path::new(EXAMPLE), data.path(), &s3.endpoint());
    s3_env(&mut command, &s3, Some("secret-e9"));
    drop(start_logged(&mut command));
}

/// The redirect twin of E9: a bucket origin that is not the origin of the app starts with the redirect on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redirect_to_another_origin_starts() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("secret-r").await;
    // The public URL of `serve_command` is `http://localhost`; the bucket is on 127.0.0.1.
    let mut command = s3_serve(data.path(), &s3, Some("secret-r"));
    command.env("FERROBASE_FILES_S3_REDIRECT", "true");
    drop(start_logged(&mut command));
}

/// A recorded S3 store of another bucket, prefix or endpoint is refused; the same store starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recorded_s3_store_that_differs_is_refused() {
    let data = ferrobase_testlog::private_tempdir();
    let s3 = s3_server("secret-d").await;
    drop(start_logged(&mut s3_serve(data.path(), &s3, Some("secret-d"))));
    let other = s3_server("secret-d").await;
    for (name, value, what) in [("FERROBASE_FILES_S3_PREFIX", "p", "a prefix"), ("FERROBASE_FILES_S3_BUCKET", "other-bkt", "a bucket")] {
        let refused = exit_output(s3_serve(data.path(), &s3, Some("secret-d")).env(name, value));
        let text = stderr_text(&refused);
        assert_eq!(refused.status.code(), Some(1), "{what}: {text}");
        assert!(text.contains("ferrobase files migrate-store"), "{what}: {text}");
    }
    let refused = exit_output(&mut s3_serve(data.path(), &other, Some("secret-d")));
    let text = stderr_text(&refused);
    assert_eq!(refused.status.code(), Some(1), "an endpoint: {text}");
    assert!(text.contains("ferrobase files migrate-store"), "{text}");
    assert_eq!(s3.count("PUT") + other.count("PUT"), 0);
    drop(start_logged(&mut s3_serve(data.path(), &s3, Some("secret-d"))));
}

/// A probe answer that no outage explains (a 3xx, a 405, a 409) is a wrong configuration: the start stops. A 503 only
/// warns (E4).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_misconfigured_bucket_stops_the_start() {
    let s3 = s3_server("secret-m").await;
    for status in [301_u16, 405, 409] {
        let data = ferrobase_testlog::private_tempdir();
        s3.fail_next("HEAD", status, 1, "mk-marker");
        let refused = exit_output(&mut s3_serve(data.path(), &s3, Some("secret-m")));
        let text = stderr_text(&refused);
        assert_eq!(refused.status.code(), Some(1), "{status}: {text}");
        assert!(text.contains("files_store_refused") && text.contains(&status.to_string()), "{status}: {text}");
        assert!(!text.contains("mk-marker") && !text.contains(KEY_ID), "{status}: {text}");
        assert_eq!(store_row(data.path()), None);
    }
}

/// A stalled bucket after the probe does not hold the start sweep: it is cut at its limit, and the trash rows stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_bucket_does_not_hold_the_start_sweep() {
    struct Fixed;
    impl ferrobase_s3::S3Secret for Fixed {
        fn generation(&self) -> u64 {
            0
        }

        fn secret(&self) -> Result<Option<zeroize::Zeroizing<String>>, ferrobase_s3::S3Error> {
            Ok(Some(zeroize::Zeroizing::new("secret-sweep".to_string())))
        }
    }
    let clock = ferrobase_data::TestClock::at(1_797_206_400_000);
    let s3 = S3Server::start(Arc::new(clock.clone()), BUCKET, "us-east-1", KEY_ID, "secret-sweep").await;
    let auth = ferrobase_auth::test_support::TestAuth::start(ferrobase_auth::test_support::SettingsPatch::default()).await;
    let config = ferrobase_s3::S3Config::new(&s3.endpoint(), "us-east-1", BUCKET, "", true, KEY_ID).unwrap();
    let store = ferrobase_s3::S3Blobs::new(config, Arc::new(Fixed), Arc::new(clock.clone())).unwrap();
    let files = Arc::new(
        ferrobase_data::files::Files::open(
            &auth.data_dir().join("files"),
            auth.database().clone(),
            Arc::new(ferrobase::files_http::MasterFileKey::of(auth.auth())),
            ferrobase::file_settings::FileSettings::default().limits(),
            "http://localhost".into(),
        )
        .unwrap()
        .with_store(Arc::new(store)),
    );
    for digit in ['a', 'b'] {
        auth.database().files(ferrobase_data::files::FilesOp::Intent { hash: digit.to_string().repeat(64) }).unwrap();
    }
    let first = s3.hold("DELETE");
    let _second = s3.hold("DELETE");
    let mut sweep = {
        let (files, clock) = (files.clone(), clock.clone());
        ferrobase_log::spawn_blocking(move || {
            ferrobase::store_service::sweep_at_start(&files, &clock, Some(ferrobase::store_service::START_SWEEP_LIMIT))
        })
    };
    tokio::select! {
        () = first.reached() => {}
        ended = &mut sweep => panic!("the sweep ended before it reached the bucket: {ended:?}"),
    }
    // One stalled delete and one more behind it: the total limit ends the sweep, not one limit for each delete.
    clock.advance(ferrobase::store_service::START_SWEEP_LIMIT);
    tokio::time::timeout(HANG_GUARD, sweep).await.expect("the start sweep ended at its limit").unwrap().unwrap();
    let ferrobase_data::files::FilesAnswer::Hashes(left) =
        auth.database().files(ferrobase_data::files::FilesOp::TrashPage { limit: 10 }).unwrap()
    else {
        panic!("not a page")
    };
    assert_eq!(left.len(), 2, "the trash rows stay for the hourly trim");
}

/// An S3 store with the count of its deletes.
#[derive(Debug)]
struct CountedDeletes {
    inner: ferrobase_s3::S3Blobs,
    deletes: std::sync::atomic::AtomicUsize,
}

impl ferrobase_data::files::BlobStore for CountedDeletes {
    fn put<'a>(&'a self, hash: &'a str, temp: ferrobase_data::files::TempBlob) -> ferrobase_data::files::StoreFuture<'a, ()> {
        self.inner.put(hash, temp)
    }

    fn open<'a>(
        &'a self,
        hash: &'a str,
        range: Option<ferrobase_data::files::ByteRange>,
    ) -> ferrobase_data::files::StoreFuture<'a, ferrobase_data::files::BlobStream> {
        self.inner.open(hash, range)
    }

    fn delete<'a>(&'a self, hash: &'a str) -> ferrobase_data::files::StoreFuture<'a, bool> {
        self.deletes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.delete(hash)
    }

    fn exists<'a>(&'a self, hash: &'a str) -> ferrobase_data::files::StoreFuture<'a, bool> {
        self.inner.exists(hash)
    }

    fn presign_get<'a>(
        &'a self,
        hash: &'a str,
        get: ferrobase_data::files::PresignGet<'a>,
    ) -> ferrobase_data::files::StoreFuture<'a, Option<String>> {
        self.inner.presign_get(hash, get)
    }

    fn identity(&self) -> ferrobase_data::files::StoreIdentity {
        self.inner.identity()
    }
}

/// A fast connect error stops the start sweep at its first delete (the total limit alone would let each delete fail in
/// turn); the trash rows stay for the hourly trim.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connect_error_stops_the_start_sweep() {
    struct Fixed;
    impl ferrobase_s3::S3Secret for Fixed {
        fn generation(&self) -> u64 {
            0
        }

        fn secret(&self) -> Result<Option<zeroize::Zeroizing<String>>, ferrobase_s3::S3Error> {
            Ok(Some(zeroize::Zeroizing::new("secret-sweep".to_string())))
        }
    }
    let clock = ferrobase_data::TestClock::at(1_797_206_400_000);
    let auth = ferrobase_auth::test_support::TestAuth::start(ferrobase_auth::test_support::SettingsPatch::default()).await;
    // A port that was bound and dropped: nothing listens there, so a connect is refused at once.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let config = ferrobase_s3::S3Config::new(&format!("http://127.0.0.1:{closed}"), "us-east-1", BUCKET, "", true, KEY_ID).unwrap();
    let inner = ferrobase_s3::S3Blobs::new(config, Arc::new(Fixed), Arc::new(clock.clone())).unwrap();
    let store = Arc::new(CountedDeletes { inner, deletes: std::sync::atomic::AtomicUsize::new(0) });
    let files = Arc::new(
        ferrobase_data::files::Files::open(
            &auth.data_dir().join("files"),
            auth.database().clone(),
            Arc::new(ferrobase::files_http::MasterFileKey::of(auth.auth())),
            ferrobase::file_settings::FileSettings::default().limits(),
            "http://localhost".into(),
        )
        .unwrap()
        .with_store(store.clone()),
    );
    for digit in ['a', 'b', 'c'] {
        auth.database().files(ferrobase_data::files::FilesOp::Intent { hash: digit.to_string().repeat(64) }).unwrap();
    }
    let sweep = {
        let (files, clock) = (files.clone(), clock.clone());
        ferrobase_log::spawn_blocking(move || {
            ferrobase::store_service::sweep_at_start(&files, &clock, Some(ferrobase::store_service::START_SWEEP_LIMIT))
        })
    };
    tokio::time::timeout(HANG_GUARD, sweep).await.expect("the start sweep ended").unwrap().unwrap();
    assert_eq!(store.deletes.load(std::sync::atomic::Ordering::SeqCst), 1, "the start sweep went on after a connect error");
    let ferrobase_data::files::FilesAnswer::Hashes(left) =
        auth.database().files(ferrobase_data::files::FilesOp::TrashPage { limit: 10 }).unwrap()
    else {
        panic!("not a page")
    };
    assert_eq!(left.len(), 3, "the trash rows stay for the hourly trim");
}

/// E10: S3 keys with the local store are named.
#[test]
fn unused_s3_keys_are_named() {
    let data = ferrobase_testlog::private_tempdir();
    let (server, stderr) = start_logged(local_serve(data.path()).env("FERROBASE_FILES_S3_BUCKET", "b"));
    let log = stop(server, &stderr);
    assert!(log.contains("files_s3_keys_unused"), "{log}");
    // The twin: no S3 key, no line.
    let (server, stderr) = start_logged(&mut local_serve(data.path()));
    let log = stop(server, &stderr);
    assert!(!log.contains("files_s3_keys_unused"), "{log}");
}

/// BS4: with `files.store = s3`, `FilesBlobSource` gives the bytes of a stored file's hash from the bucket, and `Ok(None)`
/// for a hash that the bucket does not hold (a lost blob is no read fault).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_s3_store_gives_its_blobs() {
    use ferrobase::blob_source::FilesBlobSource;

    struct Fixed;
    impl ferrobase_s3::S3Secret for Fixed {
        fn generation(&self) -> u64 {
            0
        }

        fn secret(&self) -> Result<Option<zeroize::Zeroizing<String>>, ferrobase_s3::S3Error> {
            Ok(Some(zeroize::Zeroizing::new("secret-bs4".to_string())))
        }
    }
    let clock = ferrobase_data::TestClock::at(1_797_206_400_000);
    let s3 = S3Server::start(Arc::new(clock.clone()), BUCKET, "us-east-1", KEY_ID, "secret-bs4").await;
    let auth = ferrobase_auth::test_support::TestAuth::start(ferrobase_auth::test_support::SettingsPatch::default()).await;
    let config = ferrobase_s3::S3Config::new(&s3.endpoint(), "us-east-1", BUCKET, "", true, KEY_ID).unwrap();
    let store = ferrobase_s3::S3Blobs::new(config, Arc::new(Fixed), Arc::new(clock.clone())).unwrap();
    let files = Arc::new(
        ferrobase_data::files::Files::open(
            &auth.data_dir().join("files"),
            auth.database().clone(),
            Arc::new(ferrobase::files_http::MasterFileKey::of(auth.auth())),
            ferrobase::file_settings::FileSettings::default().limits(),
            "http://localhost".into(),
        )
        .unwrap()
        .with_store(Arc::new(store)),
    );
    let bytes = b"bs4-bytes";
    let (sender, receiver) = tokio::sync::mpsc::channel(2);
    sender.try_send(Ok(bytes::Bytes::from_static(bytes))).unwrap();
    drop(sender);
    let put = ferrobase_data::files::PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") };
    let record = files.put(put, receiver).await.unwrap();
    assert_eq!(s3.object(&object_key_of(&s3, bytes)).as_deref(), Some(&bytes[..]), "the bucket holds the bytes");

    let source = FilesBlobSource::new(files.clone(), tokio::runtime::Handle::current());
    let answers = on_plain_thread(source, vec![record.hash.clone(), "ab".repeat(32)]).await;
    assert_eq!(answers, vec![(Ok(true), bytes.to_vec()), (Ok(false), Vec::new())]);
}

/// Reads each hash through `source` on a plain `std::thread`, as the writer thread of the database does: the thread has no
/// runtime context. Gives the answer and the bytes of each read.
async fn on_plain_thread(source: ferrobase::blob_source::FilesBlobSource, hashes: Vec<String>) -> Vec<(Result<bool, String>, Vec<u8>)> {
    use ferrobase_backup::target::BlobSource as _;
    ferrobase_log::spawn_blocking(move || {
        ferrobase_log::spawn_thread(move || {
            hashes
                .iter()
                .map(|hash| {
                    let mut got = Vec::new();
                    let found = source.read_blob(hash, &mut |chunk| {
                        got.extend_from_slice(chunk);
                        Ok(())
                    });
                    (found, got)
                })
                .collect()
        })
        .join()
        .unwrap()
    })
    .await
    .unwrap()
}

/// A files service on the local store of an auth scene.
fn local_files(auth: &ferrobase_auth::test_support::TestAuth) -> ferrobase_data::files::Files {
    ferrobase_data::files::Files::open(
        &auth.data_dir().join("files"),
        auth.database().clone(),
        Arc::new(ferrobase::files_http::MasterFileKey::of(auth.auth())),
        ferrobase::file_settings::FileSettings::default().limits(),
        "http://localhost".into(),
    )
    .unwrap()
}

/// BS4b: with the local store, `FilesBlobSource` gives the bytes of a stored hash from a plain thread, `Ok(false)` for an
/// unknown hash.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_store_gives_its_blobs() {
    let auth = ferrobase_auth::test_support::TestAuth::start(ferrobase_auth::test_support::SettingsPatch::default()).await;
    let files = Arc::new(local_files(&auth));
    let (sender, receiver) = tokio::sync::mpsc::channel(2);
    sender.try_send(Ok(bytes::Bytes::from_static(b"bs4b-bytes"))).unwrap();
    drop(sender);
    let put = ferrobase_data::files::PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") };
    let record = files.put(put, receiver).await.unwrap();

    let source = ferrobase::blob_source::FilesBlobSource::new(files, tokio::runtime::Handle::current());
    let answers = on_plain_thread(source, vec![record.hash, "ab".repeat(32)]).await;
    assert_eq!(answers, vec![(Ok(true), b"bs4b-bytes".to_vec()), (Ok(false), Vec::new())]);
}

/// A store whose stream gives one chunk and then `NotFound`, as a blob that goes while it is read; its other methods are
/// those of the store under it.
#[derive(Debug)]
struct GoneMidStream(Arc<dyn ferrobase_data::files::BlobStore>);

impl ferrobase_data::files::BlobStore for GoneMidStream {
    fn put<'a>(&'a self, hash: &'a str, temp: ferrobase_data::files::TempBlob) -> ferrobase_data::files::StoreFuture<'a, ()> {
        self.0.put(hash, temp)
    }

    fn open<'a>(
        &'a self,
        _hash: &'a str,
        _range: Option<ferrobase_data::files::ByteRange>,
    ) -> ferrobase_data::files::StoreFuture<'a, ferrobase_data::files::BlobStream> {
        Box::pin(async {
            let (sender, receiver) = tokio::sync::mpsc::channel(2);
            // The channel has room for both items and its receiver is alive: the sends cannot fail.
            let _ = sender.send(Ok(bytes::Bytes::from_static(b"a part"))).await;
            let _ = sender.send(Err(std::io::Error::from(std::io::ErrorKind::NotFound))).await;
            Ok(ferrobase_data::files::BlobStream::from_chunks(receiver, None))
        })
    }

    fn delete<'a>(&'a self, hash: &'a str) -> ferrobase_data::files::StoreFuture<'a, bool> {
        self.0.delete(hash)
    }

    fn exists<'a>(&'a self, hash: &'a str) -> ferrobase_data::files::StoreFuture<'a, bool> {
        self.0.exists(hash)
    }

    fn presign_get<'a>(
        &'a self,
        hash: &'a str,
        get: ferrobase_data::files::PresignGet<'a>,
    ) -> ferrobase_data::files::StoreFuture<'a, Option<String>> {
        self.0.presign_get(hash, get)
    }

    fn identity(&self) -> ferrobase_data::files::StoreIdentity {
        self.0.identity()
    }
}

/// BS4c: a blob that goes after the first chunk is `Ok(false)`, not a failed read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blob_gone_mid_stream_is_missing() {
    let auth = ferrobase_auth::test_support::TestAuth::start(ferrobase_auth::test_support::SettingsPatch::default()).await;
    let files = local_files(&auth);
    let under = files.store().clone();
    let files = Arc::new(files.with_store(Arc::new(GoneMidStream(under))));

    let source = ferrobase::blob_source::FilesBlobSource::new(files, tokio::runtime::Handle::current());
    let answers = on_plain_thread(source, vec!["cd".repeat(32)]).await;
    assert_eq!(answers, vec![(Ok(false), b"a part".to_vec())]);
}
