//! The supervisor group of the sockets of `ferrobase shard` and the control relay `POST /org/control` (plan 9-2, Task 3a,
//! ruling 42).
//!
//! Each test runs the shard as a child process. The supervisor gid and uid are the gid and the uid of the test, so no
//! test needs root; the test of a supervisor with another uid (RU6) is a root test of Task 3b.
//!
//! Test rules: no sleep, no poll, no fixed port. `HANG_GUARD` is a failure path only. Each refusal has a twin that passes.
use crate::common;

use std::{
    collections::BTreeSet,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::{
        fs::{MetadataExt as _, PermissionsExt as _},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::OnceLock,
    thread::JoinHandle,
};

use common::{PUBLIC_URL, exit_output, ferrobase, in_process::prebuilt_of, shard::example_copy_with_no_js_listener, wait_guarded};
use ferrobase::shard::{Supervisor, protocol, supervisor_peer_ok};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::private_tempdir as private_dir;
use serde_json::{Value, json};

/// The app and the build that each org of these tests opens.
struct Shared {
    app: tempfile::TempDir,
    prebuilt: tempfile::TempDir,
}

/// The copy of the example app with no JS listener (an org of a shard has none) and its build, made once for the tests of
/// this module.
fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| {
        let app = example_copy_with_no_js_listener();
        let prebuilt = prebuilt_of(app.path());
        Shared { app, prebuilt }
    })
}

/// The effective uid and gid of the test.
fn own_ids() -> (u32, u32) {
    (nix::unistd::geteuid().as_raw(), nix::unistd::getegid().as_raw())
}

/// A private directory of the sockets with the group `gid` and the mode `mode`.
fn socket_dir(mode: u32, gid: u32) -> tempfile::TempDir {
    let dir = private_dir();
    std::os::unix::fs::chown(dir.path(), None, Some(gid)).unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
    dir
}

/// The three socket paths in `dir`.
fn socket_paths(dir: &Path) -> [PathBuf; 3] {
    [dir.join("config.sock"), dir.join("http.sock"), dir.join("listen.sock")]
}

/// The arguments of `ferrobase shard` with the sockets in `dir` and the arguments `more`.
fn shard_args(dir: &Path, more: &[String]) -> Vec<String> {
    let [config, http, listen] = socket_paths(dir).map(|path| path.to_str().unwrap().to_string());
    let mut args: Vec<String> =
        vec!["shard".into(), "--config-socket".into(), config, "--http-socket".into(), http, "--listen-socket".into(), listen];
    args.extend(more.iter().cloned());
    args
}

/// The two supervisor flags with `gid` and `uid`.
fn supervisor_flags(gid: u32, uid: u32) -> Vec<String> {
    vec!["--supervisor-gid".into(), gid.to_string(), "--supervisor-uid".into(), uid.to_string()]
}

/// The exit code and the stderr of a start of `ferrobase shard` that must fail, with the sockets in `dir`; no socket may
/// stay bound.
fn start_error(dir: &Path, more: &[String]) -> (Option<i32>, String) {
    let args = shard_args(dir, more);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = exit_output(&mut ferrobase(&args));
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(socket_paths(dir).iter().all(|path| !path.exists()), "no socket is bound: {stderr}");
    (output.status.code(), stderr)
}

/// A shard in a child process, with its stdout (after the ready line) and its stderr read on threads of their own.
struct Running {
    child: Child,
    paths: [PathBuf; 3],
    _dir: tempfile::TempDir,
    stdout: Option<JoinHandle<Vec<u8>>>,
    stderr: Option<JoinHandle<Vec<u8>>>,
}

/// Reads all of `pipe` on a thread of its own.
fn read_all(mut pipe: impl std::io::Read + Send + 'static) -> JoinHandle<Vec<u8>> {
    ferrobase_log::spawn_thread(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    })
}

impl Running {
    /// Starts `ferrobase shard` with the sockets in `dir` and the arguments `more`, and waits for its ready line.
    fn start(dir: tempfile::TempDir, more: &[String]) -> Running {
        let args = shard_args(dir.path(), more);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut child = ferrobase(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = read_all(child.stderr.take().unwrap());
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let paths = socket_paths(dir.path());
        let mut running = Running { child, paths, _dir: dir, stdout: None, stderr: Some(stderr) };
        if serde_json::from_str::<Value>(&line).is_ok_and(|ready| ready["event"] == "ready") {
            running.stdout = Some(read_all(stdout));
            return running;
        }
        let (_, stderr) = running.stop();
        panic!("no ready line: {line:?}\n{stderr}");
    }

    /// Sends SIGTERM, waits for the end within the guard, and gives the stdout (after the ready line) and the stderr.
    fn stop(&mut self) -> (String, String) {
        if let Ok(pid) = i32::try_from(self.child.id()) {
            let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM);
        }
        let waited = wait_guarded(&mut self.child);
        let text =
            |pipe: Option<JoinHandle<Vec<u8>>>| String::from_utf8_lossy(&pipe.map_or_default(|pipe| pipe.join().unwrap())).into_owned();
        let (stdout, stderr) = (text(self.stdout.take()), text(self.stderr.take()));
        if let Err(message) = waited {
            panic!("{message}\n{stderr}");
        }
        (stdout, stderr)
    }

    /// A `POST` of the raw body `body` to `path` on the config socket: the status and the JSON body.
    fn post(&self, path: &str, body: &str) -> (u16, Value) {
        let mut stream = UnixStream::connect(&self.paths[0]).unwrap();
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nhost: shard\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        // A refusal of a long body can come before the whole body was read.
        let _ = stream.write_all(body.as_bytes());
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let text = String::from_utf8_lossy(&answer).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or_else(|| panic!("POST {path}: no answer: {text}"));
        let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or_else(|| panic!("POST {path}: {text}"));
        let value = serde_json::from_str(body).unwrap_or_else(|_| panic!("POST {path}: not JSON: {text}"));
        (status, value)
    }

    /// `POST /org/control` of `op` with `args` for `org`.
    fn control(&self, org: &str, op: &str, args: &Value) -> (u16, Value) {
        self.post(protocol::CONTROL_PATH, &json!({"org": org, "op": op, "args": args}).to_string())
    }

    /// Opens `org`, which must succeed.
    fn open(&self, org: &Org) {
        let (status, answer) = self.post("/shard/open", &org.body().to_string());
        assert_eq!((status, &answer), (200, &json!({"opened": true})), "{}", org.name);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = wait_guarded(&mut self.child);
        }
    }
}

/// The URL template of a password reset of each org (`auth.urls.reset`).
const RESET_URL: &str = "http://localhost/reset#token={token}";

/// An org: its name, its data directory and the private directory of its supervisor, which holds the env file.
struct Org {
    name: String,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
}

impl Org {
    /// The org `name` with a new data directory.
    fn new(name: &str) -> Org {
        let supervisor = private_dir();
        let env = supervisor.path().join("supervisor.env");
        std::fs::write(&env, "").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        Org { name: name.to_string(), data: private_dir(), supervisor }
    }

    /// The body of its open, with the reset template `RESET_URL`, so that a reset link is a link and not only a token.
    fn body(&self) -> Value {
        json!({
            "org": self.name,
            "appDir": shared().app.path(),
            "data": self.data.path(),
            "prebuilt": shared().prebuilt.path(),
            "set": {"http.publicUrl": PUBLIC_URL, "auth.urls.reset": RESET_URL},
            "envFile": self.supervisor.path().join("supervisor.env"),
        })
    }

    /// One request on the control socket of the org itself (`<data>/control.sock`): its answer.
    fn control_sock(&self, op: &str, args: &Value) -> Value {
        let mut stream = ferrobase_auth::control::reach_socket(self.data.path()).unwrap().expect("the control socket of the org");
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        stream.write_all(format!("{}\n", json!({"v": 1, "op": op, "args": args})).as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("{op}: not JSON: {line:?}"))
    }
}

/// A shard with both supervisor flags (the gid and the uid of the test) in a 0710 directory of the gid of the test.
fn supervised_shard() -> Running {
    let (uid, gid) = own_ids();
    Running::start(socket_dir(0o710, gid), &supervisor_flags(gid, uid))
}

/// The code of a refusal of the shard.
fn code_of(answer: &Value) -> &str {
    answer["error"]["code"].as_str().unwrap_or_default()
}

/// The keys of the object `value`.
fn keys(value: &Value) -> BTreeSet<String> {
    value.as_object().map_or_default(|object| object.keys().cloned().collect())
}

/// The arguments of `user.create` of a member with the email `email`.
fn member(email: &str) -> Value {
    json!({"email": email, "role": "member", "password": "a long password that nobody keeps"})
}

/// S1: with no flags the socket directory must be 0700 and the sockets are 0600 (as in 9-1); with both flags a 0710
/// directory of the supervisor group is taken and the three sockets are 0660 with that group; with both flags a 0700
/// directory, a 0750 directory and a 0710 directory of another group are start errors.
#[test]
fn the_supervisor_flags_set_the_socket_modes() {
    let (uid, gid) = own_ids();
    let mut plain = Running::start(socket_dir(0o700, gid), &[]);
    for path in &plain.paths {
        let meta = std::fs::metadata(path).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600, "{}: no flags, 0600", path.display());
    }
    plain.stop();
    let dir = socket_dir(0o710, gid);
    let (code, stderr) = start_error(dir.path(), &[]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("has the mode 0710; it must have the mode 0700"), "no flags, 0710: {stderr}");

    let mut supervised = supervised_shard();
    for path in &supervised.paths {
        let meta = std::fs::metadata(path).unwrap();
        assert_eq!((meta.mode() & 0o777, meta.gid()), (0o660, gid), "{}: with the flags, 0660 of the group", path.display());
    }
    let dir = std::fs::metadata(supervised.paths[0].parent().unwrap()).unwrap();
    assert_eq!((dir.mode() & 0o777, dir.gid()), (0o710, gid), "the directory is not changed");
    supervised.stop();

    for mode in [0o700, 0o750] {
        let dir = socket_dir(mode, gid);
        let (code, stderr) = start_error(dir.path(), &supervisor_flags(gid, uid));
        assert_eq!(code, Some(1), "{mode:04o}: {stderr}");
        let named = format!("the socket directory {} has the mode {mode:04o}; it must have the mode 0710", dir.path().display());
        assert!(stderr.contains(&named), "{named}: {stderr}");
    }
    let other = gid + 1;
    let dir = socket_dir(0o710, gid);
    let (code, stderr) = start_error(dir.path(), &supervisor_flags(other, uid));
    assert_eq!(code, Some(1), "{stderr}");
    let named = format!("the socket directory {} belongs to the group {gid}, not to the supervisor group ({other})", dir.path().display());
    assert!(stderr.contains(&named), "{named}: {stderr}");
}

/// S1 (Linux): on Linux a new file gets the egid of its process, so with a supervisor group that is a supplementary
/// group of the test (not its egid), only the change of the group of each socket gives the socket that group. (On macOS
/// a new file gets the group of its directory, so no test without root can see the change there.)
#[cfg(target_os = "linux")]
#[test]
fn the_sockets_get_the_supervisor_group() {
    let (uid, egid) = own_ids();
    let groups = nix::unistd::getgroups().unwrap();
    let other = groups.iter().map(|group| group.as_raw()).find(|group| *group != egid && *group != 0);
    let other = other.unwrap_or_else(|| panic!("the user of the test needs a supplementary group that is not its egid ({egid}) and not 0"));
    let mut shard = Running::start(socket_dir(0o710, other), &supervisor_flags(other, uid));
    for path in &shard.paths {
        let meta = std::fs::metadata(path).unwrap();
        assert_eq!((meta.mode() & 0o777, meta.gid()), (0o660, other), "{}: 0660 of the supervisor group", path.display());
    }
    shard.stop();
}

/// S2: `--supervisor-gid` alone, `--supervisor-uid` alone, and a value 0 are start errors that name the flag. The twin:
/// both flags with values that are not 0 start (S1).
#[test]
fn the_supervisor_flags_go_together_and_are_not_zero() {
    let (uid, gid) = own_ids();
    let cases: [(Vec<String>, String); 4] = [
        (vec!["--supervisor-gid".into(), gid.to_string()], "--supervisor-gid is given without --supervisor-uid".into()),
        (vec!["--supervisor-uid".into(), uid.to_string()], "--supervisor-uid is given without --supervisor-gid".into()),
        (supervisor_flags(0, uid), "--supervisor-gid is 0".into()),
        (supervisor_flags(gid, 0), "--supervisor-uid is 0".into()),
    ];
    for (flags, needle) in cases {
        let dir = socket_dir(0o710, gid);
        let (code, stderr) = start_error(dir.path(), &flags);
        assert_eq!(code, Some(1), "{needle}: {stderr}");
        assert!(stderr.contains(&needle), "{needle}: {stderr}");
    }
}

/// S3: the peer rule of the config socket. With a supervisor, the own uid and the supervisor uid pass, another uid and 0
/// are refused; with no supervisor only the own uid passes (the 9-1 behaviour).
#[test]
fn the_peer_rule_of_the_config_socket() {
    let supervisor = Some(Supervisor { gid: 3000, uid: 2000 });
    assert!(supervisor_peer_ok(1000, 1000, supervisor), "the own uid");
    assert!(supervisor_peer_ok(2000, 1000, supervisor), "the supervisor uid");
    assert!(!supervisor_peer_ok(3000, 1000, supervisor), "another uid");
    assert!(!supervisor_peer_ok(0, 1000, supervisor), "root");
    assert!(supervisor_peer_ok(1000, 1000, None), "no supervisor: the own uid");
    assert!(!supervisor_peer_ok(2000, 1000, None), "no supervisor: another uid");
    assert!(!supervisor_peer_ok(0, 1000, None), "no supervisor: root");
}

/// S4: each op of `CONTROL_OPS` runs through `POST /org/control` on an open org and gives the same answer form as the
/// control socket of the org. The list is compared as a set.
#[test]
fn each_op_of_the_list_runs_through_the_route() {
    let expected: BTreeSet<&str> = ["user.create", "user.set_superuser", "user.password_reset_link", "backup.now", "backup.list"].into();
    assert_eq!(BTreeSet::from(protocol::CONTROL_OPS), expected);
    let shard = supervised_shard();
    let acme = Org::new("acme");
    shard.open(&acme);
    let same_form = |op: &str, routed: &(u16, Value), direct: &Value| {
        let (status, routed) = routed;
        assert_eq!(*status, 200, "{op}: {routed}");
        assert_eq!((&routed["ok"], &direct["ok"]), (&json!(true), &json!(true)), "{op}: {routed} / {direct}");
        assert_eq!(keys(routed), keys(direct), "{op}: {routed} / {direct}");
        assert_eq!(keys(&routed["result"]), keys(&direct["result"]), "{op}: {routed} / {direct}");
    };
    let routed = shard.control("acme", "user.create", &member("routed@example.test"));
    let direct = acme.control_sock("user.create", &member("direct@example.test"));
    same_form("user.create", &routed, &direct);
    assert_eq!(routed.1["result"]["created"], true, "{}", routed.1);
    let (routed_id, direct_id) = (routed.1["result"]["user"]["id"].clone(), direct["result"]["user"]["id"].clone());
    let routed = shard.control("acme", "user.set_superuser", &json!({"user": routed_id, "on": true}));
    let direct = acme.control_sock("user.set_superuser", &json!({"user": direct_id, "on": true}));
    same_form("user.set_superuser", &routed, &direct);
    assert_eq!(routed.1["result"]["user"]["superuser"], true, "{}", routed.1);
    let routed = shard.control("acme", "user.password_reset_link", &json!({"user": routed_id}));
    let direct = acme.control_sock("user.password_reset_link", &json!({"user": direct_id}));
    same_form("user.password_reset_link", &routed, &direct);
    assert_eq!(keys(&routed.1["result"]), BTreeSet::from(["expiresAt", "link", "token"].map(String::from)), "{}", routed.1);
    let routed = shard.control("acme", "backup.list", &json!({}));
    let direct = acme.control_sock("backup.list", &json!({}));
    same_form("backup.list", &routed, &direct);
    let routed = shard.control("acme", "backup.now", &json!({}));
    let direct = acme.control_sock("backup.now", &json!({}));
    same_form("backup.now", &routed, &direct);
}

/// S5: an op that is not in the list (a real op and an unknown one), an unknown field of the body, a body over the
/// limit, and an org that is not open are refused and change nothing. The twin: S4.
#[test]
fn the_route_refuses_other_ops_bad_bodies_and_orgs_that_are_not_open() {
    let shard = supervised_shard();
    let acme = Org::new("acme");
    shard.open(&acme);
    let kept = acme.control_sock("user.create", &member("kept@example.test"));
    let id = kept["result"]["user"]["id"].clone();

    let (status, answer) = shard.control("acme", "user.delete", &json!({"user": id}));
    assert_eq!((status, code_of(&answer)), (403, "op_not_allowed"), "{answer}");
    let still = acme.control_sock("user.set_superuser", &json!({"user": id, "on": false}));
    assert_eq!(still["ok"], true, "the user is not deleted: {still}");

    let (status, answer) = shard.control("acme", "no.such_op", &json!({}));
    assert_eq!((status, code_of(&answer)), (403, "op_not_allowed"), "{answer}");

    let extra = json!({"org": "acme", "op": "user.create", "args": member("extra@example.test"), "more": 1}).to_string();
    let (status, answer) = shard.post(protocol::CONTROL_PATH, &extra);
    assert_eq!((status, code_of(&answer)), (400, "invalid_request"), "{answer}");
    assert_eq!(acme.control_sock("user.create", &member("extra@example.test"))["result"]["created"], true, "no user was made");

    let mut long = member("long@example.test");
    long["name"] = json!("x".repeat(protocol::MAX_CONTROL_BODY));
    let (status, answer) = shard.control("acme", "user.create", &long);
    assert_eq!((status, code_of(&answer)), (400, "invalid_request"), "{answer}");
    assert_eq!(acme.control_sock("user.create", &member("long@example.test"))["result"]["created"], true, "no user was made");

    let (status, answer) = shard.control("ghost", "user.create", &member("ghost@example.test"));
    assert_eq!((status, code_of(&answer)), (404, "unknown_org"), "{answer}");

    let (status, answer) = shard.post("/shard/close", &json!({"org": "acme"}).to_string());
    assert_eq!(status, 200, "{answer}");
    let (status, answer) = shard.control("acme", "user.create", &member("closed@example.test"));
    assert_eq!((status, code_of(&answer)), (404, "unknown_org"), "a closed org: {answer}");
}

/// A control body whose `args` hold the `RawValue` token object is the shard's `400 invalid_request` and makes no user:
/// the read must not put the JSON of its string in its place. A key that only looks like the token gets past the read
/// of the body (status 200), and the check of the arguments of `user.create` refuses it in the answer.
#[test]
fn a_control_body_with_the_raw_value_token_key_is_invalid_request() {
    let shard = supervised_shard();
    let acme = Org::new("acme");
    shard.open(&acme);
    let body = |key: &str| {
        let args = format!(r#"{{"email":"t@example.test","role":"member","password":"a long password 1","name":{{"{key}":"\"Ann\""}}}}"#);
        format!(r#"{{"org":"acme","op":"user.create","args":{args}}}"#)
    };
    let (status, answer) = shard.post(protocol::CONTROL_PATH, &body("$serde_json::private::RawValue"));
    assert_eq!((status, code_of(&answer)), (400, "invalid_request"), "the token key: {answer}");
    let made = acme.control_sock("user.create", &json!({"email": "t@example.test", "role": "member", "password": "a long password 1"}));
    assert_eq!(made["result"]["created"], true, "the token key made no user: {made}");
    let (status, answer) = shard.post(protocol::CONTROL_PATH, &body("$serde_json::private::RawValue "));
    assert_eq!(status, 200, "a similar key is an accepted body, whose answer holds the error of the op: {answer}");
    assert!(answer.to_string().contains("the arguments of user.create"), "a similar key passes the read of the body: {answer}");
}

/// The bytes of each file of the log database of the org on `data` (`db/logs.sqlite` and its journal files).
fn log_database_bytes(data: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let files = std::fs::read_dir(data.join("db")).unwrap().map(|entry| entry.unwrap().path());
    files
        .filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("logs.sqlite")))
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect()
}

/// True when `haystack` holds the bytes of `needle`.
fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

/// S6: the token and the link of `user.password_reset_link` through the route reach neither the stdout nor the stderr
/// of the shard, nor the log database of the org. The twin: the shard logs the op name and the org, and the log
/// database of the org holds the op name, so the reads see the logs.
#[test]
fn a_reset_link_reaches_no_log() {
    let mut shard = supervised_shard();
    let acme = Org::new("acme");
    shard.open(&acme);
    let (status, created) = shard.control("acme", "user.create", &member("reset@example.test"));
    assert_eq!(status, 200, "{created}");
    let id = created["result"]["user"]["id"].clone();
    let (status, answer) = shard.control("acme", "user.password_reset_link", &json!({"user": id}));
    assert_eq!((status, &answer["ok"]), (200, &json!(true)), "{answer}");
    let token = answer["result"]["token"].as_str().unwrap().to_string();
    let link = answer["result"]["link"].as_str().unwrap().to_string();
    assert!(token.len() >= 16 && link.contains(&token), "{answer}");
    let (stdout, stderr) = shard.stop();
    for (name, text) in [("stdout", &stdout), ("stderr", &stderr)] {
        assert!(!text.contains(&token) && !text.contains(&link), "the {name} of the shard holds the reset link:\n{text}");
    }
    let logged =
        stderr.lines().any(|line| line.contains("org_control") && line.contains("user.password_reset_link") && line.contains("acme"));
    assert!(logged, "the shard logs the op and the org:\n{stderr}");
    let files = log_database_bytes(acme.data.path());
    assert!(files.iter().any(|(_, bytes)| holds(bytes, "user.password_reset_link")), "the log database holds the op name");
    for (path, bytes) in &files {
        assert!(!holds(bytes, &token) && !holds(bytes, &link), "{} holds the reset link", path.display());
    }
}
