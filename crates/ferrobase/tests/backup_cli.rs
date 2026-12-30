//! `ferrobase backup now|list|restore|new-key` (plan 1e-6, Task 11, a security task): the direct path and the socket path
//! of `now`, the read-only `list`, the restore with its refusals and its warnings, the S3 target with the key and the
//! secret from the env, and that no secret reaches an output.
//!
//! No test sleeps or polls. Each wait is an event: the ready line, a log line through a channel, the exit of a child.
//! `HANG_GUARD` ends a wait on a failure path only. The S3 server of a test runs in the process of the test with the
//! system clock (the child signs with the real time). Each directory is a private (0700) tempdir.
use crate::common;
use crate::remote_support::{email_of, request};
// Its `Logged` keeps each line of stderr to the end; the one of this file is for one line.
use crate::stored_settings::Logged as KeptLines;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};

use common::{EXAMPLE, PUBLIC_URL, Server, example_copy, exit_output, ferrobase, serve_command, start_command, token_for};
use ferrobase_s3::test_server::S3Server;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::Value;

const BUCKET: &str = "bkt";
const KEY_ID: &str = "mk-key-l5";
const S3_SECRET: &str = "secret-of-the-l5-backups";
const FIXED_SET: &str = "20261214T030000Z-manual-00000000";

/// A settings file with mode 0600: the commands refuse one that the group or others can write, and a plain write has the
/// mode of the umask.
fn write_config(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn all_output(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn json_of(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("not JSON: {}", all_output(output)))
}

/// L6: no key text, no S3 secret, no signature and no key id in an output.
fn assert_clean(output: &Output, secrets: &[&str]) {
    let shown = all_output(output);
    for needle in secrets.iter().chain(&["X-Amz-", KEY_ID, S3_SECRET]) {
        assert!(!shown.contains(needle), "the output holds {needle}: {shown}");
    }
}

fn backup(args: &[&str]) -> Command {
    let mut command = ferrobase(&["backup"]);
    command.args(args);
    command
}

/// `ferrobase backup <verb> <extra...> --data <data> --json`.
fn json_command(verb: &str, extra: &[&str], data: &Path) -> Command {
    let mut command = backup(&[verb]);
    command.args(extra).args(["--data", text(data), "--json"]);
    command
}

/// `ferrobase backup now --data <data> --json`, with the public URL that the direct path needs.
fn now_command(data: &Path) -> Command {
    json_command("now", &["--public-url", PUBLIC_URL], data)
}

fn set_secret(data: &Path, key: &str, secret: &str) {
    let mut command = ferrobase(&["config", "secret", "set", key, "--value-stdin"]);
    command.args(["--data", text(data), "--public-url", PUBLIC_URL, "--json"]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!("{secret}\n").as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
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

/// A stopped deployment: a data directory with two uploads, a stored secret (so the database holds a wrapped secret), a
/// `ferrobase.toml` that puts the local target in `sets`, and the stopped state of a clean stop.
struct Deployment {
    data: tempfile::TempDir,
    sets: PathBuf,
    owner: String,
    uploaded: Vec<(String, Vec<u8>)>,
    // Keeps the directory of the sets alive when it is the deployment's own.
    _own_sets: Option<tempfile::TempDir>,
}

impl Deployment {
    fn data(&self) -> &Path {
        self.data.path()
    }

    fn config(&self) -> PathBuf {
        self.data().join("ferrobase.toml")
    }
}

fn deployment(owner: &str) -> Deployment {
    deployment_in(owner, None)
}

/// A deployment whose `backup.dir` is `sets`, or a private directory of its own.
fn deployment_in(owner: &str, sets: Option<&Path>) -> Deployment {
    let data = ferrobase_testlog::private_tempdir();
    let own = sets.is_none().then(ferrobase_testlog::private_tempdir);
    let sets_path = sets.map_or_else(|| own.as_ref().unwrap().path().to_path_buf(), Path::to_path_buf);
    write_config(&data.path().join("ferrobase.toml"), &format!("[backup]\ndir = {:?}\n", sets_path.display().to_string()));
    set_secret(data.path(), "files.s3.secretAccessKey", "a-stored-secret");
    let uploaded = {
        let server = start_command(&mut serve_command(Path::new(EXAMPLE), data.path()));
        let token = token_for(data.path(), owner);
        [format!("{owner}-one").into_bytes(), format!("{owner}-two").into_bytes()]
            .into_iter()
            .map(|bytes| (upload(&server.url, &token, &bytes), bytes))
            .collect()
    };
    Deployment { data, sets: sets_path, owner: owner.to_owned(), uploaded, _own_sets: own }
}

/// The database file of a data directory.
fn live_db(data: &Path) -> PathBuf {
    data.join("db/data.sqlite")
}

fn write_marker(data: &Path, name: &str) {
    let connection = ferrobase_data::connection::open(live_db(data)).unwrap();
    connection.execute("INSERT INTO _meta (key, value) VALUES (?1, 1)", [name]).unwrap();
}

fn has_marker(db: &Path, name: &str) -> bool {
    let connection = ferrobase_data::connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let count: i64 = connection.query_row("SELECT count(*) FROM _meta WHERE key = ?1", [name], |row| row.get(0)).unwrap();
    count == 1
}

/// The `databaseId` of a sealed set of the local target in `sets`.
fn manifest_of(sets: &Path, id: &str) -> Value {
    serde_json::from_slice(&std::fs::read(sets.join("sets").join(id).join("manifest.json")).unwrap()).unwrap()
}

/// The id of the one set that `now` made, with the checks of its answer.
fn make_set(deployment: &Deployment) -> String {
    let output = exit_output(&mut now_command(deployment.data()));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    json_of(&output)["set"].as_str().unwrap().to_owned()
}

/// A running `serve` with its stderr lines given through a channel.
struct Logged {
    _server: Server,
    lines: Receiver<String>,
    seen: Vec<String>,
}

fn start_logged(data: &Path) -> Logged {
    let mut command = serve_command(Path::new(EXAMPLE), data);
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (send, lines) = std::sync::mpsc::channel();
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
    Logged { _server: Server { child, url: ready["url"].as_str().unwrap().to_owned() }, lines, seen: Vec::new() }
}

impl Logged {
    /// Reads the stderr lines up to the first one that holds each needle.
    fn wait_for(&mut self, needles: &[&str]) {
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) => {
                    let found = needles.iter().all(|needle| line.contains(needle));
                    self.seen.push(line);
                    if found {
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => panic!("serve ended before {needles:?}:\n{}", self.seen.join("\n")),
                Err(RecvTimeoutError::Timeout) => panic!("no line with {needles:?} within the guard:\n{}", self.seen.join("\n")),
            }
        }
    }
}

/// L1: `now` on a stopped data directory (the direct path), `list`, and `restore` into a new directory. The restored
/// directory serves both files with the key file of the source.
#[test]
fn now_list_restore_local() {
    let deployment = deployment("l1");
    let data = deployment.data();
    assert!(!data.join("db/data.sqlite-shm").exists(), "a clean stop leaves no shared-memory file: the direct path must still work");

    let output = exit_output(&mut now_command(data));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let answer = json_of(&output);
    let id = answer["set"].as_str().unwrap().to_owned();
    assert_eq!(answer["kind"], "manual");
    assert_eq!((answer["blobsCopied"].as_u64(), answer["blobsPresent"].as_u64()), (Some(2), Some(0)), "{answer}");
    let manifest = manifest_of(&deployment.sets, &id);
    assert_eq!(manifest["schemaVersion"], Value::Null, "the direct path loads no app");
    let source_id = manifest["databaseId"].as_str().unwrap().to_owned();

    let output = exit_output(&mut json_command("list", &[], data));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let listed = json_of(&output);
    let sets = listed["sets"].as_array().unwrap();
    assert_eq!(sets.len(), 1, "{listed}");
    assert_eq!((sets[0]["id"].as_str(), sets[0]["kind"].as_str(), sets[0]["blobs"].as_u64()), (Some(id.as_str()), Some("manual"), Some(2)));
    assert_eq!(sets[0]["status"], "ok");
    let output = exit_output(&mut backup(&["list", "--data", text(data)]));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let line = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(line.starts_with(&format!("{id}  manual  ")) && line.contains(" bytes  2 blobs"), "{line}");

    let restored = ferrobase_testlog::private_tempdir();
    let config = deployment.config();
    let output = exit_output(&mut json_command("restore", &[&id, "--config", text(&config)], restored.path()));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let report = json_of(&output);
    assert_eq!(report["set"], id.as_str());
    assert_eq!(report["kind"], "manual");
    assert_eq!((report["blobs"].as_u64(), report["blobsRestored"].as_u64(), report["blobsPresent"].as_u64()), (Some(2), Some(2), Some(0)));
    assert_eq!(report["masterKey"], "missing");
    assert_eq!(report["replaced"], Value::Null);
    let new_id = report["databaseId"].as_str().unwrap();
    assert_ne!(new_id, source_id, "the restored database has a new id");

    // The text form names the command and each loss of a restore with another master key, and the old target.
    let again = ferrobase_testlog::private_tempdir();
    let output = exit_output(&mut backup(&["restore", &id, "--data", text(again.path()), "--config", text(&config)]));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let shown = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(shown.starts_with(&format!("restored {id} (manual): 2 blobs (2 restored, 0 present); new database id ")), "{shown}");
    for needle in [
        "ferrobase auth reset-secrets --yes",
        "TOTP",
        "recovery code",
        "provider secret",
        "_secrets",
        "TLS certificates and the ACME account",
        "session",
        "backup.dir",
    ] {
        assert!(shown.contains(needle), "the text lacks {needle:?}: {shown}");
    }
    let warned = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(warned.contains("secret.key and .env are not in a set"), "{warned}");

    std::fs::copy(data.join("secret.key"), restored.path().join("secret.key")).unwrap();
    let server = start_command(&mut serve_command(Path::new(EXAMPLE), restored.path()));
    let token = token_for(restored.path(), &deployment.owner);
    for (file, bytes) in &deployment.uploaded {
        assert_eq!(&download(&server.url, &token, file), bytes, "the restored deployment serves the file");
    }
}

/// L2: with the server running, `now` goes through its control socket (the server logs the set) and `list` works.
#[test]
fn now_through_the_server() {
    let deployment = deployment("l2");
    let mut server = start_logged(deployment.data());

    let output = exit_output(&mut json_command("now", &[], deployment.data()));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let id = json_of(&output)["set"].as_str().unwrap().to_owned();
    server.wait_for(&["backup_set_done", "manual"]);

    let output = exit_output(&mut json_command("list", &[], deployment.data()));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let listed = json_of(&output);
    assert_eq!(listed["sets"].as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed["sets"][0]["id"], id.as_str());
    assert_eq!(manifest_of(&deployment.sets, &id)["kind"], "manual");
    // The server made the set with its schema version.
    assert_ne!(manifest_of(&deployment.sets, &id)["schemaVersion"], Value::Null);
}

/// `list` reads the target itself, also beside a server: it shows a damaged set (the server's own list holds back each
/// set that does not check, and refuses while a set runs), and it reads the target of `--config`.
#[test]
fn list_reads_the_target_beside_a_server() {
    let deployment = deployment("l2b");
    let id = make_set(&deployment);
    let damaged = "20261214T030000Z-manual-0000000a";
    let (from, to) = (deployment.sets.join("sets").join(&id), deployment.sets.join("sets").join(damaged));
    std::fs::create_dir(&to).unwrap();
    std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o700)).unwrap();
    for entry in std::fs::read_dir(&from).unwrap() {
        let name = entry.unwrap().file_name();
        std::fs::copy(from.join(&name), to.join(&name)).unwrap();
    }
    let manifest = to.join("manifest.json");
    let mut bytes = std::fs::read(&manifest).unwrap();
    bytes.push(b' ');
    std::fs::write(&manifest, bytes).unwrap();
    let _server = start_logged(deployment.data());

    let output = exit_output(&mut json_command("list", &[], deployment.data()));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let listed = json_of(&output);
    let status_of =
        |wanted: &str| listed["sets"].as_array().unwrap().iter().find(|set| set["id"] == wanted).map(|set| set["status"].clone());
    assert_eq!(status_of(&id), Some(Value::from("ok")), "{listed}");
    assert_eq!(status_of(damaged), Some(Value::from("damaged")), "{listed}");

    let empty = ferrobase_testlog::private_tempdir();
    let config = empty.path().join("elsewhere.toml");
    write_config(&config, &format!("[backup]\ndir = {:?}\n", empty.path().join("none").display().to_string()));
    let output = exit_output(&mut json_command("list", &["--config", text(&config)], deployment.data()));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_eq!(json_of(&output)["sets"].as_array().unwrap().len(), 0, "the target of --config is read, not the server's");
}

/// L3: a restore beside a running server is refused, and the database is as it was. The twin: after the stop the same
/// restore runs (L4).
#[test]
fn restore_is_refused_beside_a_server() {
    let deployment = deployment("l3");
    let data = deployment.data();
    let id = make_set(&deployment);
    write_marker(data, "mk_l3");
    let server = start_logged(data);

    let output = exit_output(&mut json_command("restore", &[&id, "--replace"], data));

    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    assert_eq!(json_of(&output)["error"]["code"], "server_running");
    assert_clean(&output, &[]);
    assert!(!data.join("replaced").exists(), "nothing was moved");
    drop(server);
    assert!(has_marker(&live_db(data), "mk_l3"), "the marker row stays");
}

/// L4: a restore over a database needs `--replace`; the old database is moved aside, never deleted; `secret.key` is not
/// touched; the master key fits.
#[test]
fn replace_moves_the_old_database() {
    let deployment = deployment("l4");
    let data = deployment.data();
    let id = make_set(&deployment);
    write_marker(data, "mk_l4");
    let key_file = std::fs::read(data.join("secret.key")).unwrap();

    let output = exit_output(&mut json_command("restore", &[&id], data));
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    let refused = json_of(&output);
    assert!(refused["error"]["message"].as_str().unwrap().contains("--replace"), "{refused}");
    assert!(has_marker(&live_db(data), "mk_l4"), "a refused restore changes nothing");
    assert!(!data.join("replaced").exists());

    let output = exit_output(&mut backup(&["restore", &id, "--data", text(data)]));
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    assert!(all_output(&output).contains("--replace"), "{}", all_output(&output));
    assert_clean(&output, &[]);

    let output = exit_output(&mut json_command("restore", &[&id, "--replace"], data));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let report = json_of(&output);
    assert_eq!(report["masterKey"], "fits", "{report}");
    let replaced = PathBuf::from(report["replaced"].as_str().unwrap());
    assert!(replaced.starts_with(data.join("replaced")), "{report}");
    assert!(has_marker(&replaced.join("db/data.sqlite"), "mk_l4"), "the old database is kept whole");
    assert!(!has_marker(&live_db(data), "mk_l4"), "the live database is the set");
    assert_ne!(report["databaseId"], manifest_of(&deployment.sets, &id)["databaseId"]);
    assert_eq!(std::fs::read(data.join("secret.key")).unwrap(), key_file, "secret.key is not touched");
    assert!(data.join("ferrobase.toml").is_file(), "the settings file is not touched");
}

/// The env of an S3 target on `server`. A key or a secret that is `None` is not set.
fn s3_env<'a>(command: &'a mut Command, server: &S3Server, key: Option<&str>, secret: Option<&str>) -> &'a mut Command {
    command
        .env("FERROBASE_BACKUP_TARGET", "s3")
        .env("FERROBASE_BACKUP_S3_ENDPOINT", server.endpoint())
        .env("FERROBASE_BACKUP_S3_BUCKET", BUCKET)
        .env("FERROBASE_BACKUP_S3_REGION", "us-east-1")
        .env("FERROBASE_BACKUP_S3_PATH_STYLE", "true")
        .env("FERROBASE_BACKUP_S3_ACCESS_KEY_ID", KEY_ID);
    if let Some(key) = key {
        command.env("FERROBASE_BACKUP_KEY", key);
    }
    if let Some(secret) = secret {
        command.env("FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY", secret);
    }
    command
}

/// A probe that the S3 service refuses stops no start when a stored value is part of the target: an operator may have no
/// shell. The same target from the deployment alone still stops the start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_probe_of_a_stored_target_drops_the_stored_rows() {
    let s3 = S3Server::start(Arc::new(ferrobase_data::SystemClock), BUCKET, "us-east-1", KEY_ID, S3_SECRET).await;
    let key = new_key();
    let deployed = ferrobase_testlog::private_tempdir();
    let mut command = serve_command(Path::new(EXAMPLE), deployed.path());
    s3_env(&mut command, &s3, Some(&key), Some("wrong")).env("FERROBASE_BACKUP_SCHEDULE", "0 3 * * *");
    let refused = exit_output(&mut command);
    assert_eq!(refused.status.code(), Some(1), "{}", all_output(&refused));
    assert!(all_output(&refused).contains("backup_target_refused"), "{}", all_output(&refused));
    // A failed start is no death of the Yjs writer.
    assert!(!all_output(&refused).contains("the Yjs writer task ended"), "{}", all_output(&refused));

    let data = ferrobase_testlog::private_tempdir();
    common::seed_owner(data.path());
    let endpoint = serde_json::json!(s3.endpoint()).to_string();
    for (row, value) in [
        ("backup.target", "\"s3\""),
        ("backup.s3.endpoint", endpoint.as_str()),
        ("backup.s3.bucket", "\"bkt\""),
        ("backup.s3.region", "\"us-east-1\""),
        ("backup.s3.pathStyle", "true"),
        ("backup.s3.accessKeyId", "\"mk-key-l5\""),
        ("backup.schedule", "\"0 3 * * *\""),
    ] {
        crate::stored_settings::row(data.path(), row, value);
    }
    // A stored secret: with a secret of the deployment the stored target would not be in use at all.
    set_secret(data.path(), "backup.s3.secretAccessKey", "wrong");
    let mut command = serve_command(Path::new(EXAMPLE), data.path());
    command.env("FERROBASE_BACKUP_KEY", &key);
    let KeptLines { server, stderr } = KeptLines::start(command);
    let token = token_for(data.path(), "probe");
    common::auth_json(data.path(), &["set-superuser", "--user", &email_of("probe"), "--on"], "");
    let (status, body) = request(&server.url, "GET", "/api/ferrobase/v1/operator/settings", Some(&token), None);
    assert_eq!(status, 200, "{body}");
    let target = body["keys"].as_array().unwrap().iter().find(|row| row["key"] == "backup.target").unwrap();
    assert_eq!((&target["value"], &target["source"]), (&serde_json::json!("local"), &serde_json::json!("default")), "{target}");
    drop(server);
    let lines = stderr.join().unwrap();
    let ignored: Vec<&String> = lines.iter().filter(|line| line.contains("stored_settings_ignored")).collect();
    assert_eq!(ignored.len(), 1, "{lines:?}");
    assert!(ignored[0].contains("probe_failed") && ignored[0].contains("backup.target"), "{ignored:?}");
    assert!(ignored[0].contains("backup_target_refused"), "the kind of the open error: {ignored:?}");
    assert!(lines.iter().all(|line| !line.contains("wrong") && !line.contains("mk-key-l5")), "{lines:?}");
}

/// How the stored S3 secret of a case is bad.
enum BadSecret {
    /// The bucket refuses it.
    Wrong,
    /// The row does not open (a damaged row, or another master key).
    Sealed,
}

/// A stored S3 secret never stops a start: the deployment gives the target and the schedule, an operator gives a secret
/// that the start cannot use, and the start goes on with no scheduled backup. The same secret from the env still stops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_stored_secret_turns_the_backups_off() {
    let s3 = S3Server::start(Arc::new(ferrobase_data::SystemClock), BUCKET, "us-east-1", KEY_ID, S3_SECRET).await;
    let key = new_key();
    for (bad, cause) in [(BadSecret::Wrong, "backup_target_refused"), (BadSecret::Sealed, "backup_open_failed")] {
        let data = ferrobase_testlog::private_tempdir();
        common::seed_owner(data.path());
        set_secret(data.path(), "backup.s3.secretAccessKey", "a-wrong-secret");
        if matches!(bad, BadSecret::Sealed) {
            let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
            let changed = conn.execute("UPDATE _secrets SET value = x'00' WHERE key = ?1", ["backup.s3.secretAccessKey"]).unwrap();
            assert_eq!(changed, 1);
        }
        let mut command = serve_command(Path::new(EXAMPLE), data.path());
        s3_env(&mut command, &s3, Some(&key), None).env("FERROBASE_BACKUP_SCHEDULE", "0 3 * * *");
        let KeptLines { server, stderr } = KeptLines::start(command);
        let data_path = data.path().to_path_buf();
        let now = ferrobase_log::spawn_blocking(move || exit_output(&mut now_command(&data_path))).await.unwrap();
        assert_ne!(now.status.code(), Some(0), "{}", all_output(&now));
        assert!(all_output(&now).contains("backup_not_ready"), "{}", all_output(&now));
        drop(server);
        let lines = stderr.join().unwrap();
        let rejected: Vec<&String> = lines.iter().filter(|line| line.contains("stored_secret_rejected")).collect();
        assert_eq!(rejected.len(), 1, "{lines:?}");
        assert!(rejected[0].contains("ERROR") && rejected[0].contains("backup.s3.secretAccessKey"), "{rejected:?}");
        assert!(rejected[0].contains(cause), "{rejected:?}");
        assert!(lines.iter().all(|line| !line.contains("a-wrong-secret") && !line.contains(KEY_ID)), "{lines:?}");

        // The env wins over the stored row, and a bad secret of the deployment stops the start.
        let mut command = serve_command(Path::new(EXAMPLE), data.path());
        s3_env(&mut command, &s3, Some(&key), Some("wrong")).env("FERROBASE_BACKUP_SCHEDULE", "0 3 * * *");
        let refused = exit_output(&mut command);
        assert_eq!(refused.status.code(), Some(1), "{}", all_output(&refused));
        assert!(all_output(&refused).contains("backup_target_refused"), "{}", all_output(&refused));
    }
    assert!(s3.keys().is_empty(), "no backup was written");
}

/// A new backup key from the command itself.
fn new_key() -> String {
    let output = exit_output(&mut backup(&["new-key"]));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    let line = String::from_utf8(output.stdout).unwrap();
    line.strip_prefix("FERROBASE_BACKUP_KEY=").unwrap().trim_end().to_owned()
}

/// L5: an S3 target: `now`, `list` and `restore` work with the key and the secret of the env; another key restores
/// nothing; no key, or no secret, is refused by the name of its env variable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_s3_target() {
    let deployment = ferrobase_log::spawn_blocking(|| deployment("l5")).await.unwrap();
    let s3 = S3Server::start(Arc::new(ferrobase_data::SystemClock), BUCKET, "us-east-1", KEY_ID, S3_SECRET).await;
    let key = new_key();
    let other_key = new_key();
    assert_ne!(key, other_key);
    let data = deployment.data().to_path_buf();
    let secrets = [key.as_str(), other_key.as_str()];
    // The child runs on a blocking thread: the S3 server of the test is served by this runtime.
    let run = |mut command: Command| async move { ferrobase_log::spawn_blocking(move || exit_output(&mut command)).await.unwrap() };

    let mut now = now_command(&data);
    s3_env(&mut now, &s3, Some(&key), Some(S3_SECRET));
    let output = run(now).await;
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &secrets);
    let id = json_of(&output)["set"].as_str().unwrap().to_owned();
    assert!(!s3.keys().is_empty(), "the bucket holds the set");

    let mut list = json_command("list", &[], &data);
    s3_env(&mut list, &s3, Some(&key), Some(S3_SECRET));
    let output = run(list).await;
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_eq!(json_of(&output)["sets"][0]["id"], id.as_str());
    assert_clean(&output, &secrets);

    // Ruling 4 of the final review: the restore decrypts each object straight into its staging directory; it needs no
    // write below the system temp directory (here one that nobody can write), and leaves no work directory in the data
    // directory.
    let restored = ferrobase_testlog::private_tempdir();
    let system_temp = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(system_temp.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let mut restore = json_command("restore", &[&id], restored.path());
    s3_env(&mut restore, &s3, Some(&key), Some(S3_SECRET)).env("TMPDIR", system_temp.path());
    let output = run(restore).await;
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &secrets);
    assert!(restored.path().join("db/data.sqlite").is_file());
    let in_temp: Vec<_> = std::fs::read_dir(system_temp.path()).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert!(in_temp.is_empty(), "the restore wrote below the system temp directory: {in_temp:?}");
    assert!(!restored.path().join("restore").exists(), "the restore left its work directory");

    let wrong = ferrobase_testlog::private_tempdir();
    let mut restore = json_command("restore", &[&id], wrong.path());
    s3_env(&mut restore, &s3, Some(&other_key), Some(S3_SECRET));
    let output = run(restore).await;
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    assert_eq!(json_of(&output)["error"]["code"], "wrong_key");
    assert_clean(&output, &secrets);
    assert!(!wrong.path().join("db").exists(), "another key restores nothing");

    let nokey = ferrobase_testlog::private_tempdir();
    let mut restore = json_command("restore", &[&id], nokey.path());
    s3_env(&mut restore, &s3, None, Some(S3_SECRET));
    let output = run(restore).await;
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    let refused = json_of(&output);
    assert_eq!(refused["error"]["code"], "invalid_request");
    assert!(refused["error"]["message"].as_str().unwrap().contains("FERROBASE_BACKUP_KEY"), "{refused}");
    assert!(!nokey.path().join("db").exists());

    let nosecret = ferrobase_testlog::private_tempdir();
    let mut restore = json_command("restore", &[&id], nosecret.path());
    s3_env(&mut restore, &s3, Some(&key), None);
    let output = run(restore).await;
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    let refused = json_of(&output);
    assert_eq!(refused["error"]["code"], "invalid_request");
    assert!(refused["error"]["message"].as_str().unwrap().contains("FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY"), "{refused}");
    assert!(!nosecret.path().join("db").exists());
    assert_clean(&output, &secrets);

    // `list` has the same refusal for a missing key.
    let mut list = json_command("list", &[], &data);
    s3_env(&mut list, &s3, None, Some(S3_SECRET));
    let output = run(list).await;
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    assert!(json_of(&output)["error"]["message"].as_str().unwrap().contains("FERROBASE_BACKUP_KEY"));
}

/// L6: `new-key` prints one line, `FERROBASE_BACKUP_KEY=` and 43 base64url characters, a key that parses; two runs
/// differ; it makes no file; the guidance is on stderr and holds no key.
#[test]
fn new_key_prints_one_key_once() {
    let empty = ferrobase_testlog::private_tempdir();
    let run = || {
        let mut command = backup(&["new-key"]);
        command.current_dir(empty.path());
        exit_output(&mut command)
    };
    let (first, second) = (run(), run());
    for output in [&first, &second] {
        assert_eq!(output.status.code(), Some(0), "{}", all_output(output));
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert_eq!(stdout.lines().count(), 1, "{stdout:?}");
        let value = stdout.strip_prefix("FERROBASE_BACKUP_KEY=").unwrap_or_else(|| panic!("{stdout:?}")).trim_end();
        assert_eq!(value.len(), 43, "{value}");
        assert!(value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'), "{value}");
        assert!(ferrobase_backup::BackupKey::parse(value).is_ok());
        let guidance = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(guidance.contains("keep this key apart from the backups: a lost key loses each S3 set"), "{guidance}");
        assert!(!guidance.contains(value), "{guidance}");
    }
    assert_ne!(first.stdout, second.stdout, "two runs give two keys");
    assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0, "no file is written");
}

/// L7: a set argument that is not a set id never becomes a path and is not echoed; a set id that no target holds is
/// `not_sealed`.
#[test]
fn a_bad_set_argument() {
    let new = ferrobase_testlog::private_tempdir();
    for bad in ["../../etc", "../x/20261214T030000Z-manual-00000000", "", "ETC", "a b"] {
        let mut command = backup(&["restore", "--data", text(new.path()), "--json", "--"]);
        command.arg(bad);
        let output = exit_output(&mut command);
        assert_eq!(output.status.code(), Some(1), "{bad:?}: {}", all_output(&output));
        assert_eq!(json_of(&output)["error"]["code"], "invalid_request", "{bad:?}");
        if !bad.is_empty() {
            assert!(!all_output(&output).contains(bad), "the output echoes {bad:?}: {}", all_output(&output));
        }
    }
    let output = exit_output(&mut json_command("restore", &[FIXED_SET], new.path()));
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    assert_eq!(json_of(&output)["error"]["code"], "not_sealed");
    assert!(!new.path().join("db").exists(), "nothing was restored");
    // The notice comes before the work: a restore that fails in its work has printed it.
    let output = exit_output(&mut backup(&["restore", FIXED_SET, "--data", text(new.path())]));
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    let shown = all_output(&output);
    let (notice, error) = (shown.find("the restore replaces the database of"), shown.find("error: not_sealed"));
    assert!(notice.is_some() && notice < error, "{shown}");
}

/// A migration file of the copy of the app that writes the marker row `marker`.
fn add_migration(app: &Path, data: &Path, file: &str, marker: &str) {
    common::seed_owner(data);
    std::fs::write(app.join("packages/notes/migrations").join(file), common::marker_migration(marker)).unwrap();
}

/// L8: the set that `serve` makes before a pending migration is listed with `--from pre-migration`, and
/// `restore --from pre-migration --replace` puts back the database as it was before the migration.
#[test]
fn a_pre_migration_set() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_command(&mut serve_command(app.path(), data.path())));
    add_migration(app.path(), data.path(), "0006_p.sql", "mk_p");
    drop(start_command(&mut serve_command(app.path(), data.path())));
    assert!(common::has_marker_row(&live_db(data.path()), "mk_p"), "the migration ran");

    let output = exit_output(&mut json_command("list", &["--from", "pre-migration"], data.path()));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    let listed = json_of(&output);
    let sets = listed["sets"].as_array().unwrap();
    assert_eq!(sets.len(), 1, "{listed}");
    assert_eq!(sets[0]["kind"], "pre-migration");
    let id = sets[0]["id"].as_str().unwrap().to_owned();
    let none = exit_output(&mut json_command("list", &[], data.path()));
    assert_eq!(json_of(&none)["sets"].as_array().unwrap().len(), 0, "the target holds no pre-migration set");

    // A bad backup setting must not block the way back from a failed migration: the set is a plain directory.
    write_config(&data.path().join("ferrobase.toml"), "[backup]\nkeep = 0\n");
    let output = exit_output(&mut json_command("restore", &[&id, "--from", "pre-migration", "--replace"], data.path()));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_clean(&output, &[]);
    let report = json_of(&output);
    assert_eq!(report["kind"], "pre-migration");
    assert!(!common::has_marker_row(&live_db(data.path()), "mk_p"), "the database before the migration is back");
    let replaced = PathBuf::from(report["replaced"].as_str().unwrap());
    assert!(common::has_marker_row(&replaced.join("db/data.sqlite"), "mk_p"), "the migrated database is kept");
}

/// A target that another database owns is refused by `list`, with a clear message; `list` never claims a target: a
/// target with no owner gets none, and nothing is made in it.
#[test]
fn list_is_read_only_and_checks_the_owner() {
    let first = deployment("l9a");
    let id = make_set(&first);
    let second = deployment_in("l9b", Some(&first.sets));

    let output = exit_output(&mut json_command("list", &[], second.data()));
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    let refused = json_of(&output);
    assert_eq!(refused["error"]["code"], "other_owner");
    assert!(refused["error"]["message"].as_str().unwrap().contains("another deployment"), "{refused}");
    assert_clean(&output, &[]);
    let output = exit_output(&mut json_command("list", &[], first.data()));
    assert_eq!(json_of(&output)["sets"][0]["id"], id.as_str(), "the twin: the owner lists it");

    let empty = ferrobase_testlog::private_tempdir();
    let config = empty.path().join("elsewhere.toml");
    write_config(&config, &format!("[backup]\ndir = {:?}\n", empty.path().join("none").display().to_string()));
    let output = exit_output(&mut json_command("list", &["--config", text(&config)], second.data()));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert_eq!(json_of(&output)["sets"].as_array().unwrap().len(), 0);
    assert!(!empty.path().join("none").exists(), "the list made nothing in the target");
}

/// The marker of a cut restore stops `now` (the gate of the database open), and the same restore, which the restore
/// command lets past that gate, finishes the switch and removes the marker.
#[test]
fn a_cut_restore_blocks_now_and_the_same_restore_finishes() {
    let deployment = deployment("l10");
    let data = deployment.data();
    let id = make_set(&deployment);
    std::fs::rename(data.join("db"), data.join("db-cut")).unwrap();
    std::fs::create_dir(data.join("restore")).unwrap();
    std::fs::write(data.join("restore/switching"), ferrobase_data::restore_marker::CutRestore::render(&id, false, false)).unwrap();

    let output = exit_output(&mut now_command(data));
    assert_eq!(output.status.code(), Some(1), "{}", all_output(&output));
    assert!(
        json_of(&output)["error"]["message"].as_str().unwrap().contains("was cut in the middle of its switch"),
        "{}",
        all_output(&output)
    );

    let output = exit_output(&mut json_command("restore", &[&id], data));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
    assert!(live_db(data).is_file());
    assert!(!data.join("restore/switching").exists(), "the switch is finished");
    // The twin: the data directory opens again. The restored database has a new id, so the old target refuses it (the
    // restore said so); a new target takes its sets.
    let fresh = ferrobase_testlog::private_tempdir();
    let config = fresh.path().join("fresh.toml");
    write_config(&config, &format!("[backup]\ndir = {:?}\n", fresh.path().join("sets").display().to_string()));
    let output = exit_output(&mut json_command("now", &["--public-url", PUBLIC_URL, "--config", text(&config)], data));
    assert_eq!(output.status.code(), Some(0), "{}", all_output(&output));
}
