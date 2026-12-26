//! The control socket (spec 26.1, 26.2, 28): the socket file and its mode, the uid of the peer, the bad requests, the
//! bound of 8 connections, the list of ops, the user ops with the actor `cli`, the org settings, an imported hash, and
//! no secret in a log line. No test waits on real time: the 10 s of a request is the `TestClock` of the server.
use std::{os::unix::fs::PermissionsExt as _, time::Duration};

use ferrobase_auth::{
    control::{self, CONTROL_SOCKET, OPS},
    test_support::{ControlGate, SettingsPatch, TestAuth, TestEvent, TestHome},
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::log_lines::test_log;

/// The three timers of `Auth::open` sleep on the clock of the server.
const TIMERS: usize = 3;

fn own_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

fn error_code(answer: &Value) -> String {
    assert_eq!(answer["ok"], false, "{answer}");
    answer["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {answer}")).to_string()
}

fn result(answer: &Value) -> &Value {
    assert_eq!(answer["ok"], true, "{answer}");
    &answer["result"]
}

/// What a request could change: each `users` row, the events and the org settings.
fn snapshot(auth: &TestAuth) -> String {
    auth.database()
        .auth_read(|conn| {
            let mut text = String::new();
            for sql in [
                "SELECT json_group_array(json_array(id, role, superuser, disabled, _version)) FROM users",
                "SELECT count(*) || '' FROM _auth_events",
                "SELECT json_group_array(json_array(key, value)) FROM _settings",
                "SELECT count(*) || '' FROM _credentials",
            ] {
                text.push_str(&conn.query_row(sql, [], |row| row.get::<_, String>(0))?);
                text.push('|');
            }
            Ok(text)
        })
        .expect("the snapshot")
}

fn cli_events<'a>(events: &'a [TestEvent], name: &str) -> Vec<&'a TestEvent> {
    events.iter().filter(|event| event.event == name).collect()
}

/// Spec 26.2 and spec 28 `control_socket_file`: the file is in the data directory with mode 0600; a start replaces a
/// file of an earlier process; a clean exit removes it.
#[tokio::test]
async fn control_socket_file() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let path = auth.data_dir().join(CONTROL_SOCKET);
    let mode = std::fs::symlink_metadata(&path).expect("the socket file").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the mode of {}", path.display());
    assert!(!auth.data_dir().join("control.sock.d").exists(), "the directory of the bind is gone");
    // A start on a directory with a file of an earlier process, and a clean exit.
    let dir = ferrobase_testlog::private_tempdir();
    let stale = dir.path().join(CONTROL_SOCKET);
    std::fs::write(&stale, b"left by an earlier process").expect("a stale file");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    // `serve` polls its stop signal first after the bind: the test waits for that poll.
    let (bound, is_bound) = tokio::sync::oneshot::channel::<()>();
    let home = TestHome::new();
    let server = ferrobase_spawn::spawn({
        let (auth, data, dirs) = (auth.auth().clone(), dir.path().to_path_buf(), home.short_dirs());
        async move {
            control::serve_with(auth, &data, &dirs, async move {
                let _ = bound.send(());
                let _ = stopped.await;
            })
            .await
        }
    });
    is_bound.await.expect("the server bound its socket");
    // The new socket answers: the stale file was replaced.
    let answer = control_at(&stale, b"{\"v\":1,\"op\":\"ping\"}\n").await;
    assert_eq!(result(&answer)["pid"], std::process::id());
    stop.send(()).expect("the server runs");
    server.await.expect("the task").expect("a clean exit");
    assert!(!stale.exists(), "a clean exit removes the socket file");
}

/// A data directory below `base` whose bind path (`<data>/control.sock.d/socket`) is longer than the 104 bytes of
/// `sun_path` on macOS, and also longer than the 108 bytes of Linux.
fn long_data_dir(base: &std::path::Path) -> std::path::PathBuf {
    let data = base.join("d".repeat(60)).join("e".repeat(60));
    std::fs::create_dir_all(&data).expect("the long data directory");
    assert!(data.join("control.sock.d/socket").as_os_str().len() > 108, "{}", data.display());
    data
}

/// The ruling after Task 18 (plan Task 19; review 19, item 3): when the socket path of the data directory is longer
/// than the platform's limit, the server binds in the first short private directory of [`control::short_dirs`] (mode
/// 0700) under a name made from a hash of the data directory's canonical path, and writes the pointer file
/// `control.sock.path` in the data directory. The CLI's `reach` reads the pointer and gets the socket; a clean exit
/// removes the socket and the pointer. The ruling after Task 20: the home is the test's own ([`TestHome`]), never the
/// real home.
#[tokio::test]
async fn a_long_data_path_binds_in_a_short_private_directory() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let base = ferrobase_testlog::private_tempdir();
    let data = long_data_dir(base.path());
    let home = TestHome::new();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (bound, is_bound) = tokio::sync::oneshot::channel::<()>();
    let server = ferrobase_spawn::spawn({
        let (auth, data, dirs) = (auth.auth().clone(), data.clone(), home.short_dirs());
        async move {
            control::serve_with(auth, &data, &dirs, async move {
                let _ = bound.send(());
                let _ = stopped.await;
            })
            .await
        }
    });
    assert!(is_bound.await.is_ok(), "the server did not bind its socket for a long data path: {:?}", server.await);
    let pointer = data.join(control::CONTROL_POINTER);
    let named = std::path::PathBuf::from(std::fs::read_to_string(&pointer).expect("the pointer file"));
    let short = home.short_dirs().into_iter().next().expect("a short directory");
    assert!(short.starts_with(home.path()), "{}", short.display());
    assert_eq!(named.parent(), Some(short.as_path()), "the socket is in the home of the test: {}", named.display());
    assert!(named.as_os_str().len() <= control::MAX_SOCKET_PATH, "{}", named.display());
    let canonical = data.canonicalize().expect("canonical");
    assert_eq!(named, control::short_socket_path(&short, &canonical), "the name is the hash of the canonical path");
    let mode = |path: &std::path::Path| std::fs::symlink_metadata(path).expect("a file").permissions().mode() & 0o777;
    assert_eq!((mode(&short), mode(&named), mode(&pointer)), (0o700, 0o600, 0o600));
    assert!(!data.join(CONTROL_SOCKET).exists() && !data.join("control.sock.d").exists(), "nothing is bound in the data directory");
    let control::Reach::Socket(stream) = control::reach_with(&data, &home.short_dirs()).expect("reach") else {
        panic!("the CLI does not reach the server")
    };
    let answer = control::call(stream, &json!({"v": 1, "op": "ping"})).await.expect("an answer");
    assert_eq!(result(&answer)["pid"], std::process::id());
    stop.send(()).expect("the server runs");
    server.await.expect("the task").expect("a clean exit");
    assert!(!named.exists() && !pointer.exists(), "a clean exit removes the socket and the pointer");
}

/// The ruling after Task 18: the short directory is made with mode 0700, and a directory that is a symbolic link, that
/// another user owns, or that has a group or other bit is refused (`storage`). The positive control is the directory
/// that it made, which it takes again.
#[test]
fn the_short_directory_is_private() {
    let base = ferrobase_testlog::private_tempdir();
    let own = own_uid();
    let made = control::short_dir(base.path(), own).expect("a new directory");
    assert_eq!(made, base.path().join(format!("ferrobase-{own}")));
    assert_eq!(std::fs::symlink_metadata(&made).expect("dir").permissions().mode() & 0o777, 0o700);
    assert_eq!(control::short_dir(base.path(), own).expect("the same directory again"), made);
    let refused = |base: &std::path::Path, uid: u32| control::short_dir(base, uid).expect_err("refused").code;
    assert_eq!(refused(base.path(), own + 1), "storage", "another owner");
    std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o750)).expect("chmod");
    assert_eq!(refused(base.path(), own), "storage", "a group bit");
    std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o701)).expect("chmod");
    assert_eq!(refused(base.path(), own), "storage", "an other bit");
    let linked = ferrobase_testlog::private_tempdir();
    let target = linked.path().join("private");
    std::fs::create_dir(&target).expect("dir");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    std::os::unix::fs::symlink(&target, linked.path().join(format!("ferrobase-{own}"))).expect("a link");
    assert_eq!(refused(linked.path(), own), "storage", "a symbolic link");
}

/// A control socket server of `data` with the short directories `dirs`, started until its bind is done.
struct Served {
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<ferrobase_auth::AuthResult<()>>,
}

impl Served {
    async fn start(auth: &TestAuth, data: &std::path::Path, dirs: Vec<std::path::PathBuf>) -> Served {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let (bound, is_bound) = tokio::sync::oneshot::channel::<()>();
        let task = ferrobase_spawn::spawn({
            let (auth, data) = (auth.auth().clone(), data.to_path_buf());
            async move {
                control::serve_with(auth, &data, &dirs, async move {
                    let _ = bound.send(());
                    let _ = stopped.await;
                })
                .await
            }
        });
        assert!(is_bound.await.is_ok(), "the server did not start: {:?}", task.await);
        Served { stop, task }
    }

    async fn stop(self) {
        self.stop.send(()).expect("the server runs");
        self.task.await.expect("the task").expect("a clean exit");
    }
}

fn reached(reach: ferrobase_auth::AuthResult<control::Reach>) -> String {
    match reach {
        Ok(control::Reach::Socket(_)) => "socket".into(),
        Ok(control::Reach::Direct(_)) => "direct".into(),
        Ok(control::Reach::Unreachable { cause }) => format!("unreachable {cause:?}"),
        Err(error) => format!("error {}", error.code),
    }
}

/// A new directory in `/tmp` for the short directories of a test: a socket path in the platform's temporary directory
/// can be too long on macOS.
fn short_base() -> tempfile::TempDir {
    ferrobase_testlog::private_tempdir_in_with_prefix(std::path::Path::new("/tmp"), "fb")
}

/// Review 19, item 1 (probe R1): a copy of a data directory keeps the pointer file. The CLI on the copy computes the
/// socket name from the copy's canonical path, which is not the name in the pointer, so it ignores the pointer: the
/// lock of the copy is free, and the CLI works directly. The positive control: the CLI on the original reaches the
/// server.
#[tokio::test]
async fn a_copied_pointer_is_ignored() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let base = ferrobase_testlog::private_tempdir();
    let (one, two) = (long_data_dir(&base.path().join("a")), long_data_dir(&base.path().join("b")));
    let short = short_base();
    let dirs = vec![short.path().join("s")];
    let served = Served::start(&auth, &one, dirs.clone()).await;
    std::fs::copy(one.join(control::CONTROL_POINTER), two.join(control::CONTROL_POINTER)).expect("copy the pointer");
    assert_eq!(reached(control::reach_with(&two, &dirs)), "direct", "the copy does not reach the original's server");
    assert_eq!(reached(control::reach_with(&one, &dirs)), "socket");
    served.stop().await;
}

/// A child that holds a copy of the descriptor of a direct reach's lock does not keep the lock after the drop. A child
/// that another thread spawns holds such a copy until its exec; here the copy stays until the kill.
#[test]
fn a_direct_reach_does_not_stay_locked_by_a_child() {
    let base = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    let data = base.path().join("data");
    let short = short_base();
    std::fs::set_permissions(short.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    let dirs = vec![short.path().join("s")];
    let Ok(control::Reach::Direct(lock)) = control::reach_with(&data, &dirs) else {
        panic!("no server runs, so the reach is direct");
    };
    let child = ferrobase_testlog::ChildWithCopy::start(&lock);
    drop(lock);
    let again = reached(control::reach_with(&data, &dirs));
    drop(child);
    assert_eq!(again, "direct", "the copy of the descriptor in the child kept the lock after the drop");
}

/// A direct reach (the first step of a CLI command such as `ferrobase seed`) makes the data directory and its lock file
/// for this user only, whatever the umask of the process: a later start found them open to the group and to others,
/// closed them, and logged a warning.
#[test]
fn a_direct_reach_makes_a_private_data_directory_and_lock() {
    let base = ferrobase_testlog::private_tempdir();
    let data = base.path().join("a").join("data");
    let short = short_base();
    std::fs::set_permissions(short.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    let dirs = vec![short.path().join("s")];
    let Ok(control::Reach::Direct(lock)) = control::reach_with(&data, &dirs) else {
        panic!("no server runs, so the reach is direct");
    };
    let mode = |path: &std::path::Path| std::fs::symlink_metadata(path).expect("a path").permissions().mode() & 0o777;
    assert_eq!((mode(&base.path().join("a")), mode(&data), mode(&data.join("lock"))), (0o700, 0o700, 0o600));
    drop(lock);
}

/// Review 19, item 2 (probe R2): the server and the CLI decide "long" or "short" from the canonical data path. A
/// server started with a long path that is a link to a short directory binds `<data>/control.sock` of the short
/// directory, and the CLI reaches it by the short path and by the long path.
#[tokio::test]
async fn the_server_and_the_cli_decide_from_the_canonical_path() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let base = ferrobase_testlog::private_tempdir();
    let real = base.path().join("d");
    std::fs::create_dir(&real).expect("the data directory");
    let canonical = real.canonicalize().expect("canonical");
    assert!(canonical.join("control.sock.d/socket").as_os_str().len() <= control::MAX_SOCKET_PATH, "{}", canonical.display());
    let parent = base.path().join("l".repeat(60)).join("m".repeat(60));
    std::fs::create_dir_all(&parent).expect("dir");
    let alias = parent.join("data");
    std::os::unix::fs::symlink(&canonical, &alias).expect("a link");
    let dirs = vec![base.path().join("s")];
    let served = Served::start(&auth, &alias, dirs.clone()).await;
    assert!(canonical.join(CONTROL_SOCKET).exists(), "the socket is in the data directory");
    assert!(!canonical.join(control::CONTROL_POINTER).exists(), "no pointer file");
    assert_eq!(reached(control::reach_with(&canonical, &dirs)), "socket", "by the short path");
    assert_eq!(reached(control::reach_with(&alias, &dirs)), "socket", "by the long path");
    served.stop().await;
}

/// Review 19, item 3: the server prefers the first short directory that it can use; a refused one (another user can
/// make `/tmp/ferrobase-<uid>` first) is skipped. When each is refused, `serve` starts with no control socket, and the
/// CLI says that the server runs and cannot be reached, with the cause. The default list ends with `/tmp`.
#[tokio::test]
async fn a_refused_short_directory_is_skipped() {
    let defaults = control::short_dirs();
    assert_eq!(defaults.last(), Some(&std::path::PathBuf::from(format!("/tmp/ferrobase-{}", own_uid()))), "{defaults:?}");
    if cfg!(target_os = "macos") {
        assert!(defaults.first().is_some_and(|dir| dir.ends_with("Library/Caches/ferrobase/s")), "{defaults:?}");
    }
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let base = ferrobase_testlog::private_tempdir();
    let data = long_data_dir(&base.path().join("a"));
    let short = short_base();
    let (first, second) = (short.path().join("first"), short.path().join("second"));
    std::fs::create_dir(&first).expect("dir");
    std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let dirs = vec![first.clone(), second.clone()];
    let served = Served::start(&auth, &data, dirs.clone()).await;
    let named = std::path::PathBuf::from(std::fs::read_to_string(data.join(control::CONTROL_POINTER)).expect("the pointer"));
    assert_eq!(named.parent(), Some(second.as_path()), "the refused first directory is skipped");
    assert_eq!(reached(control::reach_with(&data, &dirs)), "socket");
    served.stop().await;
    // The positive control of the order: the first directory, when it is private, wins.
    std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let served = Served::start(&auth, &data, dirs.clone()).await;
    let named = std::path::PathBuf::from(std::fs::read_to_string(data.join(control::CONTROL_POINTER)).expect("the pointer"));
    assert_eq!(named.parent(), Some(first.as_path()));
    served.stop().await;
    // Each refused: the server starts with no socket; the CLI (the lock is held) names the cause.
    for dir in &dirs {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(data.join("lock")).expect("the lock file");
    lock.try_lock().expect("the server's lock");
    let served = Served::start(&auth, &data, dirs.clone()).await;
    assert!(!data.join(control::CONTROL_POINTER).exists());
    let answer = reached(control::reach_with(&data, &dirs));
    assert!(answer.starts_with("unreachable Some("), "{answer}");
    assert!(answer.contains(first.to_str().expect("a path")) && answer.contains(second.to_str().expect("a path")), "{answer}");
    served.stop().await;
    assert!(!data.join(control::CONTROL_REFUSED).exists(), "a clean exit removes the cause");
    drop(lock);
}

/// One request on the socket at `path`, and its answer.
async fn control_at(path: &std::path::Path, line: &[u8]) -> Value {
    let mut stream = tokio::net::UnixStream::connect(path).await.expect("a connection");
    stream.write_all(line).await.expect("the request");
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.expect("the answer");
    serde_json::from_slice(&answer).unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&answer)))
}

/// Spec 26.2 and spec 28 `control_peer_uid`: the check takes the own uid and root, and refuses each other uid. The
/// positive control is a request of the own uid.
#[tokio::test]
async fn control_peer_uid() {
    let own = own_uid();
    assert!(control::peer_allowed(own, own));
    assert!(control::peer_allowed(0, own), "root");
    assert!(!control::peer_allowed(own.wrapping_add(1), own));
    assert!(!control::peer_allowed(65_534, 1000));
    let auth = TestAuth::start(SettingsPatch::default()).await;
    assert_eq!(auth.control(&json!({"v": 1, "op": "ping"})).await["ok"], true);
}

/// Spec 26.2: `ping` answers the version, the protocol and the process id.
#[tokio::test]
async fn control_ping() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let answer = auth.control(&json!({"v": 1, "op": "ping"})).await;
    let answer = result(&answer);
    assert_eq!(answer["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(answer["protocol"], ferrobase_sync::protocol::PROTOCOL_VERSION);
    assert_eq!(answer["pid"], std::process::id());
}

/// Spec 26.2 and spec 28 `control_bad_requests`: each bad request gets its code or a close, and no row changes. The
/// positive control is a right request, which changes a row.
#[tokio::test]
async fn control_bad_requests() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let before = snapshot(&auth);
    let set = br#"{"v":1,"op":"settings.set","args":{"key":"requireMfa","value":true}}"#;
    let mut long = Vec::from(&br#"{"v":1,"op":"ping","args":{"pad":""#[..]);
    long.extend(std::iter::repeat_n(b'x', ferrobase_auth::control::MAX_LINE));
    long.extend_from_slice(b"\"}}\n");
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("no JSON", b"not json\n".to_vec(), "invalid_request"),
        ("two lines", [&set[..], b"\n", &set[..], b"\n"].concat(), "invalid_request"),
        ("an unknown op", b"{\"v\":1,\"op\":\"user.explode\",\"args\":{}}\n".to_vec(), "unknown_op"),
        ("v 2", [&br#"{"v":2,"op":"settings.set","args":{"key":"requireMfa","value":true}}"#[..], b"\n"].concat(), "unsupported_version"),
        ("a line over the limit", long, "too_large"),
        ("no v", b"{\"op\":\"ping\"}\n".to_vec(), "invalid_request"),
        (
            "a key two times",
            [&br#"{"v":1,"op":"settings.set","op":"settings.set","args":{"key":"requireMfa","value":true}}"#[..], b"\n"].concat(),
            "invalid_request",
        ),
        ("no line end", set.to_vec(), "invalid_request"),
    ];
    assert!(!cases.is_empty());
    for (what, bytes, code) in cases {
        let answer = auth.control_bytes(&bytes).await;
        assert_eq!(error_code(&answer), code, "{what}: {answer}");
        assert_eq!(snapshot(&auth), before, "{what}: no row changes");
    }
    // A request that never ends: the server closes it after 10 s of its clock, with `timeout`.
    let mut stream = tokio::net::UnixStream::connect(auth.data_dir().join(CONTROL_SOCKET)).await.expect("a connection");
    stream.write_all(br#"{"v":1,"op":"settings.set","#).await.expect("a part");
    auth.clock().sleeping(TIMERS + 1).await;
    auth.clock().advance(Duration::from_secs(10));
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.expect("the close");
    let answer: Value = serde_json::from_slice(&answer).expect("an answer line");
    assert_eq!(error_code(&answer), "timeout");
    assert_eq!(snapshot(&auth), before, "the request that never ends changes nothing");
    // The positive control.
    let answer = auth.control_bytes(&[&set[..], b"\n"].concat()).await;
    assert_eq!(result(&answer)["value"], true);
    assert_ne!(snapshot(&auth), before, "a right request changes a row");
}

/// Spec 26.2 and plan Task 11: at most 8 connections are served at a time; the next one waits. Each request holds a
/// gate inside `dispatch`: 8 are inside and the 9th has no answer; one gate opens, and the 9th goes in.
#[tokio::test]
async fn control_serves_8_at_a_time() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let gate = ControlGate::default();
    auth.set_control_gate(Some(gate.clone()));
    let path = auth.data_dir().join(CONTROL_SOCKET);
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let path = path.clone();
        tasks.push(ferrobase_spawn::spawn(async move { control_at(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await }));
    }
    gate.entered(8).await;
    let mut ninth = tokio::net::UnixStream::connect(&path).await.expect("the 9th connection");
    ninth.write_all(b"{\"v\":1,\"op\":\"ping\"}\n").await.expect("the 9th request");
    // The held server step (review 11, item 7): the accept loop waits for a permit with none free, while the 8 stay
    // in `dispatch`. So the 9th is not served: it never reached the gate, and it has no answer.
    gate.loop_waited(1).await;
    let mut byte = [0_u8; 1];
    assert!(matches!(ninth.try_read(&mut byte), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock), "the 9th has no answer");
    assert_eq!(gate.inside(), 8);
    gate.open(1);
    gate.entered(9).await;
    gate.open(8);
    for task in tasks {
        assert_eq!(task.await.expect("the task")["ok"], true);
    }
    let mut answer = Vec::new();
    ninth.read_to_end(&mut answer).await.expect("the 9th answer");
    assert_eq!(serde_json::from_slice::<Value>(&answer).expect("JSON")["ok"], true);
}

/// The bytes of the answer to `line` on a new connection to `path`: empty when the server closed with no answer.
async fn answer_bytes(path: &std::path::Path, line: &[u8]) -> Vec<u8> {
    let mut stream = tokio::net::UnixStream::connect(path).await.expect("a connection");
    stream.write_all(line).await.expect("the request");
    let mut answer = Vec::new();
    // A reset of a dropped connection is no answer too.
    let _ = stream.read_to_end(&mut answer).await;
    answer
}

/// Review 11, item 3: an accept error that stays (no free descriptor) does not make the accept loop spin. With no
/// reserve descriptor, the loop waits until a control connection closes, then accepts again: one failed accept for
/// the whole time of the error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_accept_error_waits_for_a_close() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let gate = ControlGate::default();
    auth.set_control_gate(Some(gate.clone()));
    let path = auth.data_dir().join(CONTROL_SOCKET);
    let first = ferrobase_spawn::spawn({
        let path = path.clone();
        async move { control_at(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await }
    });
    gate.entered(1).await;
    gate.set_no_reserve(true);
    gate.fail_accepts(usize::MAX);
    let second = ferrobase_spawn::spawn({
        let path = path.clone();
        async move { control_at(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await }
    });
    gate.accepts_failed_reach(1).await;
    // The error goes; the first connection closes; the loop accepts the second.
    gate.fail_accepts(0);
    gate.open(1);
    assert_eq!(first.await.expect("the first")["ok"], true);
    gate.entered(2).await;
    gate.open(1);
    assert_eq!(second.await.expect("the second")["ok"], true);
    assert_eq!(gate.accepts_failed(), 1, "the loop tried the accept again with no event between");
}

/// Review 11, item 3: with its reserve descriptor, the loop frees one descriptor at an accept error, takes the waiting
/// connection, answers it `busy`, and goes on; the next connection is served.
#[tokio::test]
async fn control_accept_error_uses_the_reserve() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let gate = ControlGate::passing();
    auth.set_control_gate(Some(gate.clone()));
    let path = auth.data_dir().join(CONTROL_SOCKET);
    gate.fail_accepts(1);
    let refused = control_at(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await;
    assert_eq!(error_code(&refused), "busy");
    assert_eq!(gate.accepts_failed(), 1);
    assert_eq!(control_at(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await["ok"], true, "the next connection is served");
}

/// Review 12, item 3 (probe R7): the accept loop never stops for good. One accept fails with no free descriptor while
/// the reserve cannot open, and no control connection is in flight to close; then the shortage ends. The loop waits
/// on the clock (`ACCEPT_RETRY`) and tries the accept again: the waiting client and a new one are served.
#[tokio::test]
async fn control_accept_loop_retries_after_a_shortage() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let gate = ControlGate::passing();
    auth.set_control_gate(Some(gate.clone()));
    let path = auth.data_dir().join(CONTROL_SOCKET);
    gate.set_no_reserve(true);
    gate.fail_accepts(1);
    let held = ferrobase_spawn::spawn({
        let path = path.clone();
        async move { control_at(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await }
    });
    gate.reserve_waited(1).await;
    assert_eq!(auth.clock().waits(), TIMERS + 1, "the loop waits on the clock, not only for a close that may never come");
    // The shortage is over: the reserve opens again, and no accept fails.
    gate.set_no_reserve(false);
    gate.fail_accepts(0);
    auth.clock().advance(control::ACCEPT_RETRY);
    assert_eq!(held.await.expect("the task")["ok"], true, "the waiting client is served");
    assert_eq!(control_at(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await["ok"], true, "a new client is served");
    assert_eq!(gate.accepts_failed(), 1);
}

/// Review 11, item 7: the write of an answer holds its permit only while no other client needs one. 8 clients that
/// do not read hold the 8 permits in their writes; when the accept loop waits for a permit, those connections are
/// dropped with no answer, and a 9th client is served.
#[tokio::test]
async fn control_a_client_that_does_not_read_loses_its_permit() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let gate = ControlGate::passing();
    auth.set_control_gate(Some(gate.clone()));
    gate.stall_writes(true);
    let path = auth.data_dir().join(CONTROL_SOCKET);
    let mut stuck = Vec::new();
    for _ in 0..8 {
        let path = path.clone();
        stuck.push(ferrobase_spawn::spawn(async move { answer_bytes(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await }));
    }
    gate.stalled(8).await;
    gate.loop_waited(1).await;
    gate.stall_writes(false);
    gate.open_writes(8);
    for task in stuck {
        let answer = task.await.expect("the task");
        assert!(answer.is_empty(), "a stuck write kept its permit: {}", String::from_utf8_lossy(&answer));
    }
    assert_eq!(control_at(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await["ok"], true, "the 9th is served");
}

/// Review 11, item 5: the CLI checks the uid of the server through the peer credentials: a server of another user
/// (not root) is refused. The positive control is the server of the own uid.
#[tokio::test]
async fn control_client_checks_the_server_uid() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let path = auth.data_dir().join(CONTROL_SOCKET);
    let ping = json!({"v": 1, "op": "ping"});
    let stream = std::os::unix::net::UnixStream::connect(&path).expect("a connection");
    let refused = control::call_as(stream, &ping, own_uid().wrapping_add(1)).await.expect_err("another uid");
    assert_eq!(refused.code, "forbidden");
    let stream = std::os::unix::net::UnixStream::connect(&path).expect("a connection");
    assert_eq!(control::call_as(stream, &ping, own_uid()).await.expect("the own uid")["ok"], true);
    // The socket is bound in a private directory, which goes after the rename (review 11, item 5).
    let names: Vec<String> = std::fs::read_dir(auth.data_dir())
        .expect("the directory")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().any(|name| name == CONTROL_SOCKET), "{names:?}");
    assert!(!names.iter().any(|name| name.starts_with("control.sock.")), "{names:?}");
}

/// The ruling after Task 12: the server reads the request line of a peer of another uid before it answers `forbidden`
/// and closes, so the client gets the answer and not a reset (a close with unread bytes resets a Unix socket on
/// Linux). The test hook gives each peer another uid; the request is not dispatched. The positive control is the
/// same request with the hook off.
#[tokio::test]
async fn control_another_uid_gets_forbidden_and_not_a_reset() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let gate = ControlGate::passing();
    auth.set_control_gate(Some(gate.clone()));
    let path = auth.data_dir().join(CONTROL_SOCKET);
    let other = if own_uid() == 1 { 2 } else { 1 };
    gate.fake_peer_uid(Some(other));
    let before = snapshot(&auth);
    for _ in 0..20 {
        let mut stream = tokio::net::UnixStream::connect(&path).await.expect("a connection");
        let sent = stream.write_all(b"{\"v\":1,\"op\":\"ping\"}\n").await;
        let mut answer = Vec::new();
        let read = stream.read_to_end(&mut answer).await;
        assert!(sent.is_ok() && read.is_ok(), "the client got no answer: send {sent:?}, read {read:?}");
        let answer: Value = serde_json::from_slice(&answer).unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&answer)));
        assert_eq!(error_code(&answer), "forbidden");
    }
    assert_eq!(snapshot(&auth), before, "nothing changed");
    gate.fake_peer_uid(None);
    assert_eq!(control_at(&path, b"{\"v\":1,\"op\":\"ping\"}\n").await["ok"], true, "the own uid is served");
}

/// Spec 26.2 (plan Task 21): `user.create` with `invite: true` makes a user with no password and answers the invite
/// token; exactly one of `password`, `passwordHash` and `invite` is given, and a superuser gets no invite.
#[tokio::test]
async fn control_user_create_invite() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let create = |args: Value| json!({"v": 1, "op": "user.create", "args": args});
    let answer = auth.control(&create(json!({"email": "inv@example.test", "role": "member", "invite": true}))).await;
    let created = result(&answer);
    assert_eq!(created["created"], true);
    assert!(created["invite"]["token"].as_str().is_some_and(|token| token.starts_with("fb_invite_")), "{answer}");
    let id = created["user"]["id"].as_str().expect("an id").to_string();
    let event = auth.events().into_iter().rev().find(|event| event.event == "invite.created").expect("invite.created");
    assert_eq!((event.user.as_deref(), event.actor.as_deref()), (Some(id.as_str()), Some("cli")));
    let has_password: bool = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT password IS NOT NULL FROM _credentials WHERE user = ?1", [id], |row| row.get(0)))
        .expect("a row");
    assert!(!has_password);
    for (what, args) in [
        ("a password and an invite", json!({"email": "x@example.test", "role": "member", "invite": true, "password": "a long password 1"})),
        ("no secret", json!({"email": "x@example.test", "role": "member"})),
        ("a superuser invite", json!({"email": "x@example.test", "role": "member", "invite": true, "superuser": true})),
    ] {
        assert_eq!(error_code(&auth.control(&create(args)).await), "invalid_request", "{what}");
    }
}

/// A line whose `args` hold the `RawValue` token object gets the error answer `invalid_request` and makes no user: the
/// read must not put the JSON of its string in its place. A key that only looks like the token gets past the read of
/// the line, and the check of the arguments of `user.create` refuses it.
#[tokio::test]
async fn control_args_with_the_raw_value_token_key_get_the_error_answer() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let before = snapshot(&auth);
    let line = |key: &str| {
        let args = format!(r#"{{"email":"t@example.test","role":"member","password":"a long password 1","name":{{"{key}":"\"Ann\""}}}}"#);
        format!("{{\"v\":1,\"op\":\"user.create\",\"args\":{args}}}\n").into_bytes()
    };
    let answer = auth.control_bytes(&line("$serde_json::private::RawValue")).await;
    assert_eq!(error_code(&answer), "invalid_request", "the token key: {answer}");
    assert_eq!(snapshot(&auth), before, "the token key: no row changes");
    let answer = auth.control_bytes(&line("$serde_json::private::RawValue ")).await;
    assert_eq!(error_code(&answer), "invalid_request", "a similar key: {answer}");
    let message = answer["error"]["message"].as_str().unwrap_or_default();
    assert!(message.starts_with("the arguments of user.create"), "a similar key passes the read of the line: {answer}");
}

/// `user.password_reset_link` with the user `user`.
fn reset_link_request(user: &str) -> Value {
    json!({"v": 1, "op": "user.password_reset_link", "args": {"user": user}})
}

/// Plan 9-2 Task 3 R1 (owner answer Q1): the first superuser of a new org is made as the router makes it (a password
/// that nobody keeps, then `user.set_superuser`); `user.password_reset_link` gives `{token, link, expiresAt}` and sends
/// no mail. The token signs in once through the reset flow (R14); a second use is refused. With no URL template the
/// link is `null`; with one, the link holds the token.
#[tokio::test]
async fn control_password_reset_link_signs_in_once() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let email = "first.owner@example.test";
    let args = json!({"email": email, "role": "member", "password": "a password that nobody keeps 1"});
    let created = auth.control(&json!({"v": 1, "op": "user.create", "args": args})).await;
    let id = result(&created)["user"]["id"].as_str().expect("an id").to_string();
    let on = auth.control(&json!({"v": 1, "op": "user.set_superuser", "args": {"user": id, "on": true}})).await;
    assert_eq!(result(&on)["user"]["superuser"], true);
    let answer = auth.control(&reset_link_request(email)).await;
    let link = result(&answer).clone();
    let keys: std::collections::BTreeSet<&str> = link.as_object().expect("an object").keys().map(String::as_str).collect();
    assert_eq!(keys, std::collections::BTreeSet::from(["token", "link", "expiresAt"]), "{link}");
    let token = link["token"].as_str().expect("a token").to_string();
    assert!(token.starts_with("fb_reset_"), "{link}");
    assert_eq!(link["link"], Value::Null, "no URL template");
    assert!(link["expiresAt"].as_i64().is_some_and(|at| at > 0), "{link}");
    assert!(auth.mails().await.iter().all(|mail| mail.to != email), "the op sends no mail");
    let event = auth.events().into_iter().rev().find(|event| event.event == "password.reset_link").expect("password.reset_link");
    assert_eq!((event.user.as_deref(), event.actor.as_deref()), (Some(id.as_str()), Some("cli")));

    let password = "the first password of the owner";
    let confirm = json!({"token": token, "password": password});
    let first = auth.http().post("/api/auth/password/reset/confirm", &confirm).await;
    assert_eq!(first.status, 204, "{first:?}");
    let signed = auth.http().post("/api/auth/sign-in", &json!({"name": email, "password": password})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    let again = auth.http().post("/api/auth/password/reset/confirm", &json!({"token": token, "password": "another first password"})).await;
    assert_eq!((again.status, again.json()["error"]["code"].clone()), (400, json!("invalid_token")), "{again:?}");

    // The twin with a URL template: the link holds the token.
    let templated = TestAuth::start(SettingsPatch::default().set("auth.urls.reset", "https://app.example.test/reset#token={token}")).await;
    let user = templated.make_superuser().await;
    let answer = templated.control(&reset_link_request(&user.email)).await;
    let token = result(&answer)["token"].as_str().expect("a token").to_string();
    assert_eq!(result(&answer)["link"], json!(format!("https://app.example.test/reset#token={token}")));
}

/// Plan 9-2 Task 3 R2: the op for an invited user is `conflict` and makes no token (only the invite makes an invited
/// user active); the twin, an active user, gets a token. Unknown fields and an unknown user are refused.
#[tokio::test]
async fn control_password_reset_link_refuses_an_invited_user() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let invited = auth
        .control(&json!({"v": 1, "op": "user.create", "args": {"email": "invited@example.test", "role": "member", "invite": true}}))
        .await;
    assert_eq!(result(&invited)["created"], true);
    let before = snapshot(&auth);
    assert_eq!(error_code(&auth.control(&reset_link_request("invited@example.test")).await), "conflict");
    assert_eq!(snapshot(&auth), before, "a refusal changes nothing");
    let active = auth.make_user("member").await;
    let answer = auth.control(&reset_link_request(&active.id)).await;
    assert!(result(&answer)["token"].as_str().is_some_and(|token| token.starts_with("fb_reset_")), "{answer}");
    let extra = json!({"v": 1, "op": "user.password_reset_link", "args": {"user": active.id, "sendMail": true}});
    assert_eq!(error_code(&auth.control(&extra).await), "invalid_request");
    assert_eq!(error_code(&auth.control(&reset_link_request("nobody@example.test")).await), "not_found");
}

/// Plan Task 11: `OPS` is the list of this task (and `user.password_reset_link` of plan 9-2 ruling 30, and the
/// `api_token` ops of the remote CLI spec, and `user.set_demo` of the package-sessions plan), compared as
/// sets, and each name gets an answer that is not `unknown_op`.
#[tokio::test]
async fn control_ops_list() {
    let expected = std::collections::BTreeSet::from([
        "ping",
        "user.create",
        "user.set_password",
        "user.set_role",
        "user.set_superuser",
        "user.set_demo",
        "user.disable",
        "user.enable",
        "user.delete",
        "user.end_sessions",
        "user.reset_mfa",
        "session.token",
        "key.rotate",
        "key.rotate_master",
        "provider.set",
        "provider.remove",
        "provider.list",
        "settings.get",
        "settings.set",
        "events.list",
        "secret.set",
        "secret.remove",
        "secret.list",
        "app_password.list",
        "app_password.revoke",
        "api_token.create",
        "api_token.list",
        "api_token.revoke",
        "user.password_reset_link",
    ]);
    let names: std::collections::BTreeSet<&str> = OPS.iter().copied().collect();
    assert_eq!(names.len(), OPS.len(), "no op two times");
    assert_eq!(names, expected);
    let auth = TestAuth::start(SettingsPatch::default()).await;
    for op in OPS {
        let answer = auth.control(&json!({"v": 1, "op": op, "args": {}})).await;
        if answer["ok"] == false {
            assert_ne!(error_code(&answer), "unknown_op", "{op}");
        }
    }
}

/// Spec 26.2 and plan Task 11 `control_user_ops`: each user op writes its row and its event with the actor `cli` and
/// the uid, and answers the count of the sessions that it ended.
#[tokio::test]
async fn control_user_ops() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.roles", "admin,member")).await;
    let _keep = auth.make_superuser().await;
    let uid = own_uid();
    let password = "a long password of the cli user";
    let created = auth
        .control(&json!({"v": 1, "op": "user.create", "args": {"email": "Cli.User@Example.TEST", "role": "member", "password": password, "name": "Cli User"}}))
        .await;
    let created = result(&created).clone();
    assert_eq!(created["created"], true);
    let id = created["user"]["id"].as_str().expect("an id").to_string();
    assert!(ferrobase_data::is_ulid(&id), "{id}");
    assert_eq!(created["user"]["email"], "cli.user@example.test");
    let test_user = ferrobase_auth::test_support::TestUser {
        id: id.clone(),
        email: "cli.user@example.test".into(),
        username: None,
        password: password.into(),
    };
    // The same values again: success with no change (N7); other values: `conflict`.
    let again = auth
        .control(&json!({"v": 1, "op": "user.create", "args": {"email": "cli.user@example.test", "role": "member", "password": password}}))
        .await;
    assert_eq!(result(&again)["created"], false);
    let other = auth
        .control(&json!({"v": 1, "op": "user.create", "args": {"email": "cli.user@example.test", "role": "admin", "password": password}}))
        .await;
    assert_eq!(error_code(&other), "conflict");

    // set_password ends the sessions.
    let first = auth.sign_in(&test_user).await;
    auth.sign_in(&test_user).await;
    let new_password = "another long password of the cli user";
    let set = auth.control(&json!({"v": 1, "op": "user.set_password", "args": {"user": id, "password": new_password}})).await;
    assert_eq!(result(&set)["sessionsEnded"], 2);
    let reply = auth.http().with_bearer(&first.access_token).get("/api/auth/me").await;
    assert_eq!(reply.json()["error"]["code"], "session_ended");
    let test_user = ferrobase_auth::test_support::TestUser { password: new_password.into(), ..test_user };
    let weak = auth.control(&json!({"v": 1, "op": "user.set_password", "args": {"user": id, "password": "short"}})).await;
    assert_eq!(error_code(&weak), "weak_password");

    // set_role, by email.
    let role = auth.control(&json!({"v": 1, "op": "user.set_role", "args": {"user": "cli.user@example.test", "role": "admin"}})).await;
    assert_eq!(result(&role)["user"]["role"], "admin");
    let bad_role = auth.control(&json!({"v": 1, "op": "user.set_role", "args": {"user": id, "role": "Not A Role"}})).await;
    assert_eq!(error_code(&bad_role), "invalid_role");

    // set_superuser on and off.
    let on = auth.control(&json!({"v": 1, "op": "user.set_superuser", "args": {"user": id, "on": true}})).await;
    assert_eq!(result(&on)["user"]["superuser"], true);
    let off = auth.control(&json!({"v": 1, "op": "user.set_superuser", "args": {"user": id, "on": false}})).await;
    assert_eq!(result(&off)["user"]["superuser"], false);

    // disable ends the sessions; enable.
    let signed = auth.sign_in(&test_user).await;
    let disabled = auth.control(&json!({"v": 1, "op": "user.disable", "args": {"user": id}})).await;
    assert_eq!(result(&disabled)["sessionsEnded"], 1);
    assert_eq!(result(&disabled)["user"]["id"], id.as_str());
    let reply = auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await;
    assert_eq!(reply.json()["error"]["code"], "session_ended");
    let enabled = auth.control(&json!({"v": 1, "op": "user.enable", "args": {"user": id}})).await;
    assert_eq!(result(&enabled)["sessionsEnded"], 0);

    // end_sessions.
    auth.sign_in(&test_user).await;
    auth.sign_in(&test_user).await;
    let ended = auth.control(&json!({"v": 1, "op": "user.end_sessions", "args": {"user": id}})).await;
    assert_eq!(result(&ended)["sessionsEnded"], 2);

    // session.token: a session with the method `cli`, without and with a refresh token.
    let token = auth.control(&json!({"v": 1, "op": "session.token", "args": {"user": id}})).await;
    let token = result(&token).clone();
    assert!(token.get("refreshToken").is_none(), "{token}");
    let me = auth.http().with_bearer(token["accessToken"].as_str().expect("accessToken")).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "{me:?}");
    assert_eq!(me.json()["user"]["id"], id.as_str());
    let with_refresh = auth.control(&json!({"v": 1, "op": "session.token", "args": {"user": id, "refresh": true}})).await;
    assert!(result(&with_refresh)["refreshToken"].as_str().is_some_and(|text| text.starts_with("fb_rt_")));

    // key.rotate.
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate"})).await;
    let kid = result(&rotated)["kid"].as_str().expect("a kid").to_string();
    assert_eq!(auth.auth().keys().signer_kid(), kid, "the server signs with the new key at once");

    // events.list.
    let listed = auth.control(&json!({"v": 1, "op": "events.list", "args": {"user": id, "limit": 5}})).await;
    let listed = result(&listed)["events"].as_array().expect("events").clone();
    assert!(!listed.is_empty() && listed.len() <= 5, "{listed:?}");

    // delete: the access token fails at once; the row stays in the state "deleted" with its name and no address (spec
    // 6a), and the address is free: `user.create` with it makes a new user.
    let last = auth.sign_in(&test_user).await;
    let deleted = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": id}})).await;
    // The counts of the offboard (plan offboard, ruling C2): the test app declares no reassign field and no step.
    assert_eq!(result(&deleted), &json!({"reassigned": {}, "packages": {}, "dryRun": false}));
    let reply = auth.http().with_bearer(&last.access_token).get("/api/auth/me").await;
    assert_eq!(reply.json()["error"]["code"], "session_ended");
    let row_id = id.clone();
    let row: (String, bool, bool, Option<String>) = auth
        .database()
        .auth_read(move |conn| {
            conn.query_row("SELECT name, deleted, disabled, email FROM users WHERE id = ?1", [row_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
        })
        .expect("the row stays");
    assert_eq!(row, ("Cli User".to_string(), true, true, None));
    // An op on the deleted row is `not_found` (spec 6a, ruling 5).
    let gone = auth.control(&json!({"v": 1, "op": "user.disable", "args": {"user": id}})).await;
    assert_eq!(error_code(&gone), "not_found");
    let again = auth
        .control(&json!({"v": 1, "op": "user.create", "args": {"email": "cli.user@example.test", "role": "member", "password": password}}))
        .await;
    assert_eq!(result(&again)["created"], true, "{again}");
    assert_ne!(result(&again)["user"]["id"], id.as_str());

    // The events, each with the actor `cli` and the uid.
    let events = auth.events();
    for name in [
        "password.set",
        "user.role_changed",
        "user.superuser_changed",
        "user.disabled",
        "user.enabled",
        "sign_out.all",
        "token.cli",
        "key.rotated",
        "user.deleted",
    ] {
        let rows = cli_events(&events, name);
        assert!(!rows.is_empty(), "{name}: {events:?}");
        for row in rows {
            assert_eq!(row.actor.as_deref(), Some("cli"), "{name}");
            assert_eq!(row.detail["uid"], uid, "{name}");
        }
    }
    let changed = cli_events(&events, "user.role_changed");
    assert_eq!((changed[0].detail["old"].as_str(), changed[0].detail["new"].as_str()), (Some("member"), Some("admin")));
}

/// Spec 26.2 and plan Task 11: the last superuser cannot lose the flag, be disabled or be deleted through the socket.
#[tokio::test]
async fn control_last_superuser() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let before = snapshot(&auth);
    for (op, args) in [
        ("user.set_superuser", json!({"user": root.id, "on": false})),
        ("user.disable", json!({"user": root.id})),
        ("user.delete", json!({"user": root.id})),
    ] {
        let answer = auth.control(&json!({"v": 1, "op": op, "args": args})).await;
        assert_eq!(error_code(&answer), "last_superuser", "{op}");
        assert_eq!(snapshot(&auth), before, "{op}");
    }
    // The positive control: with a second superuser, the first can go.
    let second = auth.make_superuser().await;
    assert_eq!(auth.control(&json!({"v": 1, "op": "user.disable", "args": {"user": root.id}})).await["ok"], true);
    assert_eq!(auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": second.id}})).await["error"]["code"], "last_superuser");
}

/// Spec 26.2 and plan Task 11 `control_settings`: `settings.set requireMfa true` writes the row and the event
/// `mfa.required_changed` with the actor `cli`. (The sign-in effect comes in Task 25.)
#[tokio::test]
async fn control_settings() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    assert_eq!(result(&auth.control(&json!({"v": 1, "op": "settings.get"})).await), &json!({"requireMfa": false}));
    let set = auth.control(&json!({"v": 1, "op": "settings.set", "args": {"key": "requireMfa", "value": true}})).await;
    assert_eq!(result(&set), &json!({"key": "requireMfa", "value": true}));
    assert!(ferrobase_auth::settings::OrgSettings::require_mfa(auth.database()).expect("the setting"));
    assert_eq!(result(&auth.control(&json!({"v": 1, "op": "settings.get"})).await), &json!({"requireMfa": true}));
    let events = auth.events();
    let changed = cli_events(&events, "mfa.required_changed");
    assert_eq!(changed.len(), 1, "{events:?}");
    assert_eq!(changed[0].actor.as_deref(), Some("cli"));
    assert_eq!(changed[0].detail["value"], true);
    for bad in [json!({"key": "requireMfa", "value": "yes"}), json!({"key": "otherKey", "value": true})] {
        let answer = auth.control(&json!({"v": 1, "op": "settings.set", "args": bad})).await;
        assert_eq!(error_code(&answer), "invalid_request", "{bad}");
    }
}

/// Spec 28 `control_settings_set` (the second half, plan Task 25): `settings.set requireMfa true` beside the server;
/// the next sign-in of a user with no enrolment answers `mfa_enrol`. The positive control: before the change, and
/// after `settings.set requireMfa false`, the sign-in answers a session.
#[tokio::test]
async fn control_settings_set() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (client, body) = (auth.http(), json!({"name": user.email, "password": user.password}));
    let sign_in = || client.post("/api/auth/sign-in", &body);
    assert!(sign_in().await.json()["accessToken"].is_string(), "a session before the change");
    let set = auth.control(&json!({"v": 1, "op": "settings.set", "args": {"key": "requireMfa", "value": true}})).await;
    assert_eq!(result(&set), &json!({"key": "requireMfa", "value": true}));
    let answer = sign_in().await.json();
    assert_eq!(answer["pending"]["purpose"], "mfa_enrol", "{answer}");
    assert!(answer.get("accessToken").is_none(), "{answer}");
    let set = auth.control(&json!({"v": 1, "op": "settings.set", "args": {"key": "requireMfa", "value": false}})).await;
    assert_eq!(result(&set), &json!({"key": "requireMfa", "value": false}));
    assert!(sign_in().await.json()["accessToken"].is_string(), "a session after the setting goes off");
}

/// Spec 26.2 and plan Task 11 `control_password_hash`: `user.create` with `passwordHash` of an Argon2id PHC text: the
/// user signs in with that password; a bcrypt text is refused.
#[tokio::test]
async fn control_password_hash() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let password = "the imported password of this user";
    let phc = auth.auth().hasher().hash(password).await.expect("a hash");
    let created = auth
        .control(&json!({"v": 1, "op": "user.create", "args": {"email": "imported@example.test", "role": "member", "passwordHash": phc}}))
        .await;
    let id = result(&created)["user"]["id"].as_str().expect("id").to_string();
    let user =
        ferrobase_auth::test_support::TestUser { id, email: "imported@example.test".into(), username: None, password: password.into() };
    auth.sign_in(&user).await;
    let bcrypt = "$2b$12$R9h/cIPz0gi.URNNX3kh2OPST9/PgBkqquzi.Ss7KIUgO2t0jWMUW";
    let refused = auth
        .control(&json!({"v": 1, "op": "user.create", "args": {"email": "bcrypt@example.test", "role": "member", "passwordHash": bcrypt}}))
        .await;
    assert_eq!(error_code(&refused), "invalid_request");
    let both = auth.control(&json!({"v": 1, "op": "user.create", "args": {"email": "both@example.test", "role": "member", "passwordHash": phc, "password": password}})).await;
    assert_eq!(error_code(&both), "invalid_request", "one of password and passwordHash");
}

/// Spec 26.2 and spec 28 `control_no_secret_in_logs` (the `set-password` part): the log and the events have no
/// password of a request.
#[tokio::test]
async fn control_no_secret_in_logs() {
    let lines = test_log("control::control_no_secret_in_logs");
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let marked = "MARKcli-password-5b4a3c2d1e0f";
    let set = auth.control(&json!({"v": 1, "op": "user.set_password", "args": {"user": user.id, "password": marked}})).await;
    assert_eq!(set["ok"], true, "{set}");
    let refused = auth.control(&json!({"v": 1, "op": "user.set_password", "args": {"user": user.id, "password": "MARKshort"}})).await;
    assert_eq!(error_code(&refused), "weak_password");
    // The provider part (plan Task 32): `provider.set` with a client secret, a refused one, and `provider.list`.
    let provider = json!({"id": "gh", "kind": "github", "clientId": "c1", "clientSecret": "MARKclient-secret-77aa"});
    let set_provider = auth.control(&json!({"v": 1, "op": "provider.set", "args": provider})).await;
    assert_eq!(set_provider["ok"], true, "{set_provider}");
    let bad = json!({"id": "Bad Id", "kind": "github", "clientId": "c1", "clientSecret": "MARKclient-secret-77bb"});
    let refused_provider = auth.control(&json!({"v": 1, "op": "provider.set", "args": bad})).await;
    assert_eq!(error_code(&refused_provider), "invalid_request");
    let listed = auth.control(&json!({"v": 1, "op": "provider.list"})).await;
    assert_eq!(listed["result"]["providers"][0]["id"], "gh", "{listed}");
    let logged = lines.text();
    assert!(logged.contains("user.set_password"), "the op is logged: {logged}");
    assert!(logged.contains("provider.set"), "the op is logged: {logged}");
    assert!(!lines.all_text().contains("MARK"), "a secret in the log");
    let events = format!("{:?}", auth.events());
    assert!(events.contains("password.set") && events.contains("provider.changed"));
    assert!(!events.contains("MARK"), "a secret in an event");
    for answer in [&refused, &set_provider, &refused_provider, &listed] {
        assert!(!answer.to_string().contains("MARK"), "a secret in the answer: {answer}");
    }
}

/// X5 (spec 5.7 `secret_change_is_seen`): a `secret.set` through the socket reaches the watch of the service, and neither
/// the answer nor a log line holds the value; `secret.list` and `secret.remove` answer by the spec.
#[tokio::test]
async fn a_set_through_the_socket_is_seen() {
    let lines = test_log("control::a_set_through_the_socket_is_seen");
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let marker = "fb-marker-socket-7c28";
    let mut changes = auth.auth().secrets().changes();
    let before = *changes.borrow_and_update();
    let set = auth.control(&json!({"v": 1, "op": "secret.set", "args": {"key": "probe.secret", "value": marker}})).await;
    assert_eq!(result(&set)["key"], "probe.secret", "{set}");
    assert_eq!(set["result"]["source"], "database", "{set}");
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, changes.changed()).await.expect("the change arrives").expect("sender");
    assert_eq!(*changes.borrow_and_update(), before + 1);
    let (plain, _) = auth.auth().secrets().get(auth.auth(), "probe.secret").expect("a read").expect("a value");
    assert_eq!(plain.as_str(), marker);
    let listed = auth.control(&json!({"v": 1, "op": "secret.list"})).await;
    let secrets = result(&listed)["secrets"].as_array().expect("a list");
    assert!(secrets.iter().any(|entry| entry["key"] == "probe.secret" && entry["source"] == "database"), "{listed}");
    // An unknown field and a missing value are refused, and the value of a refused request stays out of the answer.
    let extra = auth.control(&json!({"v": 1, "op": "secret.set", "args": {"key": "probe.secret", "value": marker, "more": 1}})).await;
    assert_eq!(error_code(&extra), "invalid_request");
    let typo = auth.control(&json!({"v": 1, "op": "secret.set", "args": {"key": "probe.secrte", "value": marker}})).await;
    assert_eq!(error_code(&typo), "invalid_request");
    let removed = auth.control(&json!({"v": 1, "op": "secret.remove", "args": {"key": "probe.secret"}})).await;
    assert_eq!(result(&removed), &json!({"removed": true}));
    let logged = lines.text();
    assert!(logged.contains("secret.set"), "the op is logged: {logged}");
    assert!(!lines.all_text().contains(marker), "the value is in a log line");
    for answer in [&set, &listed, &extra, &typo, &removed] {
        assert!(!answer.to_string().contains(marker), "the value is in an answer: {answer}");
    }
    assert!(!format!("{:?}", auth.events()).contains(marker), "the value is in an event");
}

/// I1: a value of the largest size, and a value that escapes to the most bytes, pass through the socket and read back equal.
#[tokio::test]
async fn the_largest_values_pass_through_the_socket() {
    use ferrobase_auth::config_secrets::MAX_SECRET_BYTES;
    let auth = TestAuth::start(SettingsPatch::default()).await;
    for value in ["a".repeat(MAX_SECRET_BYTES), "\u{1}".repeat(MAX_SECRET_BYTES), "\"".repeat(MAX_SECRET_BYTES), "\u{1}".repeat(12_000)] {
        let set = auth.control(&json!({"v": 1, "op": "secret.set", "args": {"key": "probe.secret", "value": value}})).await;
        assert_eq!(result(&set)["key"], "probe.secret", "{} bytes: {}", value.len(), set.to_string().chars().take(200).collect::<String>());
        let (plain, _) = auth.auth().secrets().get(auth.auth(), "probe.secret").expect("a read").expect("a value");
        assert!(plain.as_str() == value, "the value reads back equal ({} bytes)", value.len());
    }
}

/// M8: the `Debug` of a request names no argument.
#[test]
fn a_request_debug_holds_no_value() {
    let request: ferrobase_auth::control::ControlRequest =
        serde_json::from_value(json!({"v": 1, "op": "secret.set", "args": {"key": "probe.secret", "value": "fb-marker-debug-7c31"}}))
            .expect("a request");
    let shown = format!("{request:?}");
    assert!(!shown.contains("fb-marker-debug-7c31"), "{shown}");
    assert!(shown.contains("secret.set"), "{shown}");
}

/// Fact B13 and plan Task 11, macOS only: the mode of the socket, `peer_cred`, and a path of the test's temporary
/// directory below the 104 bytes of `sun_path`.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn control_socket_on_macos() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let path = auth.data_dir().join(CONTROL_SOCKET);
    assert!(path.as_os_str().len() < 104, "{}", path.display());
    let mode = std::fs::symlink_metadata(&path).expect("the socket").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let stream = tokio::net::UnixStream::connect(&path).await.expect("a connection");
    assert_eq!(stream.peer_cred().expect("peer_cred").uid(), own_uid());
    drop(stream);
    assert_eq!(auth.control(&json!({"v": 1, "op": "ping"})).await["ok"], true, "the server read the uid of the peer");
}
