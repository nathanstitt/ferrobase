//! The command `ferrobase shard`, its config socket and the open of an org (plan 9-1, Task 5; rulings 4-12, 21 and 23).
//!
//! Each test runs the shard as a child process (ruling P1 of the lane: the ready line, the check of the socket
//! directories, the stop at SIGTERM and the exit codes are of the process) and talks to it with a small HTTP/1.1 client
//! over the config socket. Each org opens a copy of the example app with no JS listener, with one build that all tests share (an org never
//! builds, ruling 2b; orgs with the same packages share one build).
//!
//! Test rules: no sleep, no poll, no fixed port. A test waits on a line of the shard. `HANG_GUARD` is a failure path only.
//! Each refusal has a twin that passes.
use crate::common;

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::{fs::PermissionsExt as _, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{Arc, Condvar, Mutex, OnceLock, PoisonError},
};

use common::{
    PUBLIC_URL, example_copy, exit_output, ferrobase, in_process::prebuilt_of, shard::example_copy_with_no_js_listener, start_app,
    wait_guarded,
};
use ferrobase_log::test_support::SentryServer;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

/// The app and the build that each org of these tests opens.
struct Shared {
    app: tempfile::TempDir,
    prebuilt: tempfile::TempDir,
}

/// The copy of the example app and its build, made once for the tests of this binary.
fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| {
        let app = example_copy_with_no_js_listener();
        let prebuilt = prebuilt_of(app.path());
        Shared { app, prebuilt }
    })
}

/// A copy of the example app with its JS listener `notes.hello`, and its build, made once.
fn with_listener() -> &'static Shared {
    static WITH_LISTENER: OnceLock<Shared> = OnceLock::new();
    WITH_LISTENER.get_or_init(|| {
        let app = example_copy();
        let prebuilt = prebuilt_of(app.path());
        Shared { app, prebuilt }
    })
}

/// The lines that a child wrote to stderr, as they come.
#[derive(Clone, Default)]
struct Lines(Arc<(Mutex<Vec<String>>, Condvar)>);

impl Lines {
    /// Reads `pipe` line by line on its own thread.
    fn read(pipe: impl std::io::Read + Send + 'static) -> Lines {
        let lines = Lines::default();
        let writer = lines.clone();
        ferrobase_log::spawn_thread(move || {
            for line in BufReader::new(pipe).lines() {
                let Ok(line) = line else { break };
                let (list, changed) = &*writer.0;
                list.lock().unwrap_or_else(PoisonError::into_inner).push(line);
                changed.notify_all();
            }
        });
        lines
    }

    /// Waits for a line that holds each of `needles`, and gives it. The wait ends at `HANG_GUARD` with a failure.
    fn wait_for(&self, needles: &[&str]) -> String {
        let (list, changed) = &*self.0;
        let list = list.lock().unwrap_or_else(PoisonError::into_inner);
        let (list, timeout) = changed
            .wait_timeout_while(list, HANG_GUARD, |list| !list.iter().any(|line| needles.iter().all(|needle| line.contains(needle))))
            .unwrap_or_else(PoisonError::into_inner);
        assert!(!timeout.timed_out(), "no line with {needles:?} in the stderr of the shard:\n{}", list.join("\n"));
        list.iter().find(|line| needles.iter().all(|needle| line.contains(needle))).cloned().unwrap_or_default()
    }

    /// Waits until `done` is true of the lines; the wait ends at `HANG_GUARD` with a failure.
    fn wait_until(&self, what: &str, done: impl Fn(&[String]) -> bool) {
        let (list, changed) = &*self.0;
        let list = list.lock().unwrap_or_else(PoisonError::into_inner);
        let (list, timeout) = changed.wait_timeout_while(list, HANG_GUARD, |list| !done(list)).unwrap_or_else(PoisonError::into_inner);
        assert!(!timeout.timed_out(), "no {what} in the stderr of the shard:\n{}", list.join("\n"));
    }

    /// The count of the lines that hold each of `needles` now.
    fn count(&self, needles: &[&str]) -> usize {
        let (list, _) = &*self.0;
        list.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|line| needles.iter().all(|needle| line.contains(needle))).count()
    }

    /// All lines now, for a message.
    fn text(&self) -> String {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner).join("\n")
    }
}

/// The three socket paths in `dir`.
fn socket_paths(dir: &Path) -> [PathBuf; 3] {
    [dir.join("config.sock"), dir.join("http.sock"), dir.join("listen.sock")]
}

/// The arguments of `ferrobase shard` with the sockets `paths` and the arguments `more`.
fn shard_args(paths: &[PathBuf; 3], more: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = ["shard", "--config-socket", "", "--http-socket", "", "--listen-socket", ""].map(String::from).to_vec();
    for (index, path) in paths.iter().enumerate() {
        args[2 + 2 * index] = path.to_str().unwrap().to_string();
    }
    args.extend(more.iter().map(|arg| (*arg).to_string()));
    args
}

/// A shard in a child process.
struct ShardChild {
    child: Child,
    stdin: Option<ChildStdin>,
    stderr: Lines,
    /// The directory of the sockets (mode 0700).
    _sockets: tempfile::TempDir,
    paths: [PathBuf; 3],
}

impl ShardChild {
    /// Starts `ferrobase shard` with the arguments `more` and waits for its ready line.
    fn start(more: &[&str]) -> ShardChild {
        let sockets = ferrobase_testlog::private_tempdir();
        let paths = socket_paths(sockets.path());
        ShardChild::start_in(sockets, paths, more)
    }

    /// Starts `ferrobase shard` with the arguments `more` and the variables `env` in its environment, and waits for its
    /// ready line.
    fn start_with_env(more: &[&str], env: &[(&str, &str)]) -> ShardChild {
        let sockets = ferrobase_testlog::private_tempdir();
        let paths = socket_paths(sockets.path());
        ShardChild::start_full(sockets, paths, more, env)
    }

    /// Starts `ferrobase shard` with the sockets `paths` in `sockets` and the arguments `more`, and waits for its ready
    /// line.
    fn start_in(sockets: tempfile::TempDir, paths: [PathBuf; 3], more: &[&str]) -> ShardChild {
        ShardChild::start_full(sockets, paths, more, &[])
    }

    /// As [`ShardChild::start_in`], with the variables `env` in the environment of the shard.
    fn start_full(sockets: tempfile::TempDir, paths: [PathBuf; 3], more: &[&str], env: &[(&str, &str)]) -> ShardChild {
        let args = shard_args(&paths, more);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut command = ferrobase(&args);
        command.envs(env.iter().copied());
        ShardChild::spawn(command, sockets, paths)
    }

    /// Starts `command`, a shard with the sockets `paths` in `sockets`, and waits for its ready line.
    fn spawn(mut command: Command, sockets: tempfile::TempDir, paths: [PathBuf; 3]) -> ShardChild {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = Lines::read(child.stderr.take().unwrap());
        let stdin = child.stdin.take();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}\n{}", stderr.text()));
        let expected = json!({
            "event": "ready",
            "configSocket": paths[0],
            "httpSocket": paths[1],
            "listenSocket": paths[2],
        });
        assert_eq!(ready, expected, "the ready line names the three sockets");
        for path in &paths {
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the socket {} has the mode 0600", path.display());
        }
        ShardChild { child, stdin, stderr, _sockets: sockets, paths }
    }

    /// A request on the config socket: the status and the JSON body. `None` when the connection closed with no answer.
    fn try_request(&self, method: &str, path: &str, body: Option<&Value>) -> Option<(u16, Value)> {
        let mut stream = UnixStream::connect(&self.paths[0]).ok()?;
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let body = body.map_or_default(Value::to_string);
        let head = format!(
            "{method} {path} HTTP/1.1\r\nhost: shard\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).ok()?;
        stream.write_all(body.as_bytes()).ok()?;
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).ok()?;
        let text = String::from_utf8_lossy(&answer).into_owned();
        let (head, body) = text.split_once("\r\n\r\n")?;
        let status = head.split(' ').nth(1)?.parse().ok()?;
        let value = serde_json::from_str(body).unwrap_or_else(|_| panic!("{method} {path}: not JSON: {text}"));
        Some((status, value))
    }

    /// The status of a `GET` of `path` of the org `org` on the HTTP socket, which must be answered.
    fn org_get(&self, org: &str, path: &str) -> u16 {
        let mut stream = UnixStream::connect(&self.paths[1]).unwrap();
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let head = format!("GET {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\nferrobase-org: {org}\r\n\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let text = String::from_utf8_lossy(&answer).into_owned();
        let status = text.split(' ').nth(1).and_then(|code| code.parse().ok());
        status.unwrap_or_else(|| panic!("GET {path} of {org}: no answer: {text}\n{}", self.stderr.text()))
    }

    /// A request on the config socket that must be answered.
    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
        self.try_request(method, path, body).unwrap_or_else(|| panic!("{method} {path}: no answer\n{}", self.stderr.text()))
    }

    /// `POST /shard/open` of `org`.
    fn open(&self, org: &Org) -> (u16, Value) {
        self.request("POST", "/shard/open", Some(&org.body()))
    }

    /// The names of `GET /shard/orgs`.
    fn org_names(&self) -> Vec<String> {
        let (status, orgs) = self.request("GET", "/shard/orgs", None);
        assert_eq!(status, 200, "{orgs}");
        orgs["orgs"].as_array().unwrap().iter().map(|org| org["org"].as_str().unwrap().to_string()).collect()
    }

    /// Sends SIGTERM and waits for the end, within the guard.
    fn terminate(&mut self) -> ExitStatus {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.child.id()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
        self.wait()
    }

    /// Waits for the end, within the guard.
    fn wait(&mut self) -> ExitStatus {
        wait_guarded(&mut self.child).unwrap_or_else(|message| panic!("{message}\n{}", self.stderr.text()))
    }
}

impl Drop for ShardChild {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        if let Ok(pid) = i32::try_from(self.child.id()) {
            let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM);
        }
        if let Err(message) = wait_guarded(&mut self.child)
            && !std::thread::panicking()
        {
            panic!("{message}");
        }
    }
}

/// An org: its name, its data directory and the private directory of its supervisor, which holds the env file.
struct Org {
    name: String,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
}

impl Org {
    /// The org `name` with a new data directory.
    fn new(name: &str) -> Org {
        Org::on(name, ferrobase_testlog::private_tempdir())
    }

    /// The org `name` on the data directory `data`.
    fn on(name: &str, data: tempfile::TempDir) -> Org {
        Org::with_env(name, data, "")
    }

    /// The org `name` on the data directory `data`, with the lines `env` in the env file of its supervisor.
    fn with_env(name: &str, data: tempfile::TempDir, env_text: &str) -> Org {
        let supervisor = ferrobase_testlog::private_tempdir();
        let env = supervisor.path().join("supervisor.env");
        std::fs::write(&env, env_text).unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        Org { name: name.to_string(), data, supervisor }
    }

    /// The body of its open of [`shared`], with the public URL in the `set` of the supervisor.
    fn body(&self) -> Value {
        self.body_of(shared())
    }

    /// The body of its open of `app`, with the public URL in the `set` of the supervisor.
    fn body_of(&self, app: &Shared) -> Value {
        json!({
            "org": self.name,
            "appDir": app.app.path(),
            "data": self.data.path(),
            "prebuilt": app.prebuilt.path(),
            "set": {"http.publicUrl": PUBLIC_URL},
            "envFile": self.supervisor.path().join("supervisor.env"),
        })
    }
}

/// The code of a refusal.
fn code_of(answer: &Value) -> &str {
    answer["error"]["code"].as_str().unwrap_or_default()
}

/// O1: two orgs open and `GET /shard/orgs` lists both, each with its counters; each has its own log database (ruling
/// 16). A second open of an open org is `already_open`. `GET /shard/stats` gives the totals and the ceilings.
#[test]
fn open_two_orgs_and_list_them() {
    let shard = ShardChild::start(&[]);
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    for org in [&acme, &beta] {
        let (status, answer) = shard.open(org);
        assert_eq!((status, &answer), (200, &json!({"opened": true})), "{}: {}", org.name, shard.stderr.text());
        assert!(org.data.path().join("db/logs.sqlite").is_file(), "{} has its own log database", org.name);
    }
    assert_eq!(shard.org_names(), ["acme", "beta"]);
    let (_, orgs) = shard.request("GET", "/shard/orgs", None);
    let first = &orgs["orgs"][0];
    assert_eq!(first["state"], "open", "{orgs}");
    for counter in ["requests", "requestNanos", "sockets", "listenerConns", "keptRuntimes"] {
        assert_eq!(first[counter], 0, "{counter}: {orgs}");
    }
    assert!(first["lastActivityMs"].as_u64().is_some_and(|ms| ms > 0), "the time of the open: {orgs}");
    // 2 write runtimes of 64 MiB, and one call place of 16 MiB (the 80 MiB thread holds one, so it keeps one of the 2
    // idle runtimes of the default; g105), each with its growth cap of a quarter (G125) and the most loaded size of
    // 60 MiB (G148).
    assert_eq!(first["memoryMb"], 2 * 140 + 80, "{orgs}");
    let (status, again) = shard.open(&acme);
    assert_eq!((status, code_of(&again)), (409, "already_open"), "{again}");
    let (status, stats) = shard.request("GET", "/shard/stats", None);
    assert_eq!(status, 200, "{stats}");
    assert_eq!(stats["orgs"], 2, "{stats}");
    assert_eq!(stats["opening"], 0, "{stats}");
    assert_eq!(stats["memoryMb"], 2 * (2 * 140 + 80), "{stats}");
    assert_eq!(stats["stopping"], false, "{stats}");
    assert_eq!(stats["ceilings"], json!({"maxOrgs": 550, "maxKeptRuntimes": 32, "memoryMb": 8192}), "{stats}");
}

/// O2 (ruling 9): two opens of one org while its boot runs share the boot: the log of the shard has one boot of the org,
/// and both answer ok.
#[test]
fn concurrent_opens_share_one_boot() {
    let mut shard = ShardChild::start(&["--test-hold-boot"]);
    let acme = Org::new("acme");
    let mut release = shard.stdin.take().unwrap();
    let shard = &shard;
    std::thread::scope(|scope| {
        let first = ferrobase_log::spawn_scoped(scope, || shard.open(&acme));
        shard.stderr.wait_for(&["event=\"org_boot_held\"", "org=acme"]);
        let second = ferrobase_log::spawn_scoped(scope, || shard.open(&acme));
        // The second open joins the boot, starts a second one, or is refused: wait for one of these lines, then assert
        // which.
        let boots = |lines: &[String]| lines.iter().filter(|line| line.contains("event=\"org_boot\"") && line.contains("org=acme")).count();
        let ended = ["event=\"open_joined\"", "event=\"open_refused\""];
        shard.stderr.wait_until("a join, a second boot or a refusal", |lines| {
            boots(lines) > 1 || lines.iter().any(|line| line.contains("org=acme") && ended.iter().any(|event| line.contains(event)))
        });
        assert_eq!(shard.stderr.count(&["event=\"open_joined\"", "org=acme"]), 1, "the second open joined:\n{}", shard.stderr.text());
        assert_eq!(shard.stderr.count(&["event=\"org_boot\"", "org=acme"]), 1, "no second boot:\n{}", shard.stderr.text());
        release.write_all(b"go\n").unwrap();
        release.flush().unwrap();
        let (first, second) = (first.join().unwrap(), second.join().unwrap());
        assert_eq!(first, (200, json!({"opened": true})), "{}", shard.stderr.text());
        assert_eq!(second, (200, json!({"opened": true})), "{}", shard.stderr.text());
    });
    assert_eq!(shard.stderr.count(&["event=\"org_boot\"", "org=acme"]), 1, "one boot of acme:\n{}", shard.stderr.text());
    assert_eq!(shard.org_names(), ["acme"]);
}

/// O3 (ruling 10): a second open of a data directory, by another org of the shard or while a `serve` child holds it, is
/// `data_dir_locked`, and the first holder keeps serving.
#[test]
fn the_second_open_of_a_data_dir_is_locked() {
    let shard = ShardChild::start(&[]);
    let acme = Org::new("acme");
    assert_eq!(shard.open(&acme).0, 200, "{}", shard.stderr.text());
    let twin_body = json!({
        "org": "twin",
        "appDir": shared().app.path(),
        "data": acme.data.path(),
        "prebuilt": shared().prebuilt.path(),
        "set": {"http.publicUrl": PUBLIC_URL},
        "envFile": acme.supervisor.path().join("supervisor.env"),
    });
    let (status, answer) = shard.request("POST", "/shard/open", Some(&twin_body));
    assert_eq!((status, code_of(&answer)), (409, "data_dir_locked"), "{answer}");
    assert_eq!(shard.org_names(), ["acme"], "the first org keeps its slot");
    assert_eq!(shard.org_get("acme", "/api/auth/config"), 200, "the first org keeps serving");
    // A data directory that a `serve` child holds.
    let held = ferrobase_testlog::private_tempdir();
    let server = start_app(shared().app.path(), held.path());
    let other = Org::on("other", held);
    let (status, answer) = shard.open(&other);
    assert_eq!((status, code_of(&answer)), (409, "data_dir_locked"), "{answer}");
    let index = ureq::get(&format!("{}/", server.url)).call().unwrap();
    assert_eq!(index.status(), 200, "the serve child keeps serving");
    assert_eq!(shard.org_names(), ["acme"]);
}

/// O4 (ruling 4): a name that is not a DNS label is `invalid_org`, and nothing opens. The twins (each DNS label passes)
/// are the unit test `an_org_name_is_a_dns_label` and the opens of O1.
#[test]
fn a_bad_org_name_is_invalid_org() {
    let shard = ShardChild::start(&[]);
    let long = "a".repeat(64);
    for name in ["", "Acme", "-acme", "acme_1", "acme.x", "../acme", "a/b", long.as_str()] {
        let org = Org::new(name);
        let (status, answer) = shard.open(&org);
        assert_eq!((status, code_of(&answer)), (400, "invalid_org"), "{name:?}: {answer}");
        assert!(!org.data.path().join("lock").exists(), "{name:?}: the data directory was not opened");
    }
    assert!(shard.org_names().is_empty());
}

/// O5 (ruling 12): with `shard.maxOrgs` 1, a second org is `shard_full`; the first org opened (the twin).
#[test]
fn the_org_cap_is_shard_full() {
    let shard = ShardChild::start(&["--set", "shard.maxOrgs=1"]);
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    assert_eq!(shard.open(&acme), (200, json!({"opened": true})), "{}", shard.stderr.text());
    let (status, answer) = shard.open(&beta);
    assert_eq!((status, code_of(&answer)), (503, "shard_full"), "{answer}");
    assert!(!beta.data.path().join("lock").exists(), "the data directory of beta was not opened");
    assert_eq!(shard.org_names(), ["acme"]);
}

/// O6 (ruling 20): an org whose app defines a JS listener cannot open in a shard: its open is `listener_in_shard`, the
/// message names the listener, the shard holds no slot of it, and the main database of the org was not made. The twin:
/// the same org opens on the same data directory with the app that has no JS listener, so the refusal released the
/// lock. Mutation: with no check of the JS listeners, the first open answers 200.
#[test]
fn a_js_listener_is_listener_in_shard() {
    let shard = ShardChild::start(&[]);
    let acme = Org::new("acme");
    let (status, answer) = shard.request("POST", "/shard/open", Some(&acme.body_of(with_listener())));
    assert_eq!((status, code_of(&answer)), (400, "listener_in_shard"), "{answer}\n{}", shard.stderr.text());
    let message = answer["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("notes.hello"), "the message names the JS listener: {answer}");
    assert!(shard.org_names().is_empty(), "the refused org holds no slot");
    assert!(!acme.data.path().join("db/data.sqlite").exists(), "the refusal made no main database");

    assert_eq!(shard.open(&acme), (200, json!({"opened": true})), "{}", shard.stderr.text());
    assert_eq!(shard.org_names(), ["acme"]);
}

/// Ruling 12: an open whose need passes `shard.memoryMb` is `memory_full` (an org of the default sizes counts 360 MiB).
/// The twin: the opens of O1 under the default 8192 MiB.
#[test]
fn the_memory_ceiling_is_memory_full() {
    let shard = ShardChild::start(&["--set", "shard.memoryMb=100"]);
    let acme = Org::new("acme");
    let (status, answer) = shard.open(&acme);
    assert_eq!((status, code_of(&answer)), (503, "memory_full"), "{answer}");
    assert!(shard.org_names().is_empty());
}

/// O7 (ruling 5): a socket directory that the group or others can reach, or that does not exist, stops the start with no
/// ready line, and no socket is bound. The twin: each other test starts in a directory of mode 0700.
#[test]
fn a_socket_directory_that_others_can_read_stops_the_start() {
    for (index, mode) in [(0, 0o755), (1, 0o750), (2, 0o701)] {
        let root = ferrobase_testlog::private_tempdir();
        let dirs: Vec<PathBuf> = ["config", "http", "listen"].iter().map(|name| root.path().join(name)).collect();
        for dir in &dirs {
            std::fs::create_dir(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::set_permissions(&dirs[index], std::fs::Permissions::from_mode(mode)).unwrap();
        let paths = [dirs[0].join("s"), dirs[1].join("s"), dirs[2].join("s")];
        let args = shard_args(&paths, &[]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = exit_output(&mut ferrobase(&args));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        let named = format!("the socket directory {} has the mode {mode:04o}", dirs[index].display());
        assert!(stderr.contains(&named), "{named}: {stderr}");
        assert!(paths.iter().all(|path| !path.exists()), "no socket is bound: {stderr}");
    }
    let root = ferrobase_testlog::private_tempdir();
    let paths = socket_paths(&root.path().join("missing"));
    let args = shard_args(&paths, &[]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = exit_output(&mut ferrobase(&args));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("cannot be read"), "a missing directory: {stderr}");
}

/// O8 (ruling 23): SIGTERM closes each org in order and the shard exits 0; the socket files go.
#[test]
fn sigterm_closes_each_org_and_exits_0() {
    let mut shard = ShardChild::start(&[]);
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    for org in [&acme, &beta] {
        assert_eq!(shard.open(org).0, 200, "{}", shard.stderr.text());
    }
    let status = shard.terminate();
    assert_eq!(status.code(), Some(0), "{}", shard.stderr.text());
    for name in ["acme", "beta"] {
        assert_eq!(shard.stderr.count(&["event=\"org_closed\"", &format!("org={name}")]), 1, "{name}:\n{}", shard.stderr.text());
    }
    assert!(shard.paths.iter().all(|path| !path.exists()), "the socket files are removed");
    // The global subscriber of the shard is its log routes (ruling 16): the open line of each org is in the log database
    // of that org, and not in the log database of the other org.
    for (org, other) in [(&acme, &beta), (&beta, &acme)] {
        let output = exit_output(&mut ferrobase(&["logs", "--data", org.data.path().to_str().unwrap(), "--grep", "listens on no port"]));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(stdout.contains("listens on no port") && stdout.contains(&org.name), "{}: {stdout}", org.name);
        assert!(!stdout.contains(&other.name), "{} has no line of {}: {stdout}", org.name, other.name);
    }
}

/// Ruling 12 and the Task 5 ruling I2: the kept runtimes of all orgs add up. Two orgs keep one runtime each, and with
/// `shard.maxKeptRuntimes` 1 the shard closes each org and exits 70; the bound is judged before the answer of the open,
/// so the exit code after SIGTERM shows it. The twin: one org that keeps one runtime does not pass the bound and exits 0.
#[test]
fn kept_runtimes_of_all_orgs_past_the_bound_end_the_shard_with_70() {
    let args = ["--set", "shard.maxKeptRuntimes=1", "--test-kept-at-open", "1"];
    let mut twin = ShardChild::start(&args);
    let alone = Org::new("alone");
    assert_eq!(twin.open(&alone).0, 200, "{}", twin.stderr.text());
    let (_, stats) = twin.request("GET", "/shard/stats", None);
    assert_eq!(stats["keptRuntimes"], 1, "{stats}");
    assert_eq!(twin.terminate().code(), Some(0), "one kept runtime is not past the bound:\n{}", twin.stderr.text());
    let mut shard = ShardChild::start(&args);
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    assert_eq!(shard.open(&acme).0, 200, "{}", shard.stderr.text());
    // The answer can come before the stop, or the stop can end the process first.
    let _ = shard.try_request("POST", "/shard/open", Some(&beta.body()));
    let status = shard.terminate();
    assert_eq!(status.code(), Some(70), "{}", shard.stderr.text());
    assert_eq!(shard.stderr.count(&["event=\"kept_runtimes_past_bound\""]), 1, "{}", shard.stderr.text());
    for name in ["acme", "beta"] {
        assert_eq!(shard.stderr.count(&["event=\"org_closed\"", &format!("org={name}")]), 1, "{name}:\n{}", shard.stderr.text());
    }
}

/// Ruling 9 and the Task 5 ruling I3: a boot that panics fails its open with `open_failed`, and quarantines the org and
/// its data directory for the life of the shard: a later open of the org, or of another org on that data directory, is
/// `open_failed` (quarantined). The twin: another org opens and is listed.
#[test]
fn a_panic_in_a_boot_quarantines_the_org_and_its_data() {
    let shard = ShardChild::start(&["--test-panic-boot", "acme"]);
    let acme = Org::new("acme");
    let (status, answer) = shard.open(&acme);
    assert_eq!((status, code_of(&answer)), (500, "open_failed"), "{answer}");
    assert!(answer["error"]["message"].as_str().unwrap_or_default().contains("panicked"), "{answer}");
    let (status, again) = shard.open(&Org::new("acme"));
    assert_eq!((status, code_of(&again)), (500, "open_failed"), "{again}");
    assert!(again["error"]["message"].as_str().unwrap_or_default().contains("quarantined"), "the org is quarantined: {again}");
    let mut on_data = acme.body();
    on_data["org"] = json!("other");
    let (status, other) = shard.request("POST", "/shard/open", Some(&on_data));
    assert_eq!((status, code_of(&other)), (500, "open_failed"), "{other}");
    assert!(other["error"]["message"].as_str().unwrap_or_default().contains("quarantined"), "the data is quarantined: {other}");
    let beta = Org::new("beta");
    assert_eq!(shard.open(&beta), (200, json!({"opened": true})), "{}", shard.stderr.text());
    assert_eq!(shard.org_names(), ["beta"]);
}

/// The events of `sentry` whose field `event` is `name`.
fn events_named(sentry: &SentryServer, name: &str) -> Vec<Value> {
    sentry.events().into_iter().filter(|event| event["contexts"]["fields"]["event"] == name).collect()
}

/// True for the panic event of the panic hook.
fn is_panic(event: &Value) -> bool {
    event["exception"]["values"][0]["type"] == "panic"
}

/// Plan ruling 16 and the final ruling I1: a line of the shard itself (with no org) goes to the Sentry of the shard,
/// whose DSN is in the process environment of the shard and whose environment is its `--set`. A boot that panics gives
/// the panic and `org_boot_failed`: both reach the Sentry of the shard, and neither reaches the Sentry of the open org
/// `beta` (its DSN is in its env file). The twin of the routing (a line of an org reaches only the Sentry of its org) is
/// I7 of `tests/shard_isolation.rs`.
#[test]
fn a_line_of_the_shard_goes_to_the_sentry_of_the_shard() {
    let (shard_sentry, beta_sentry) = (SentryServer::start(), SentryServer::start());
    let dsn = shard_sentry.dsn("shardkey");
    let args = ["--test-panic-boot", "acme", "--set", "log.sentry.environment=shard-env"];
    let mut shard = ShardChild::start_with_env(&args, &[("FERROBASE_LOG_SENTRY_DSN", &dsn)]);
    let beta =
        Org::with_env("beta", ferrobase_testlog::private_tempdir(), &format!("FERROBASE_LOG_SENTRY_DSN={}\n", beta_sentry.dsn("betakey")));
    assert_eq!(shard.open(&beta).0, 200, "{}", shard.stderr.text());
    assert_eq!(shard.open(&Org::new("acme")).0, 500, "{}", shard.stderr.text());
    // The stop closes each client, which sends each event that waits.
    assert_eq!(shard.terminate().code(), Some(0), "{}", shard.stderr.text());
    let failed = events_named(&shard_sentry, "org_boot_failed");
    assert_eq!(failed.len(), 1, "org_boot_failed is in the Sentry of the shard: {:?}", shard_sentry.events());
    assert_eq!(failed[0]["environment"], "shard-env", "the environment of --set: {}", failed[0]);
    assert_eq!(shard_sentry.events().iter().filter(|event| is_panic(event)).count(), 1, "the panic is in the Sentry of the shard");
    assert!(events_named(&beta_sentry, "org_boot_failed").is_empty(), "org_boot_failed is in the Sentry of beta");
    assert!(!beta_sentry.events().iter().any(is_panic), "the panic of the boot of acme is in the Sentry of beta");
}

/// Ruling 9 and the Task 5 ruling I1: a second open of an org whose boot runs joins it only when its request is equal
/// (the twin is O2); another data directory is `already_open`, named in the message, and the first open still opens.
#[test]
fn a_join_needs_an_equal_request() {
    let mut shard = ShardChild::start(&["--test-hold-boot"]);
    let acme = Org::new("acme");
    let other = Org::new("acme");
    let mut release = shard.stdin.take().unwrap();
    let shard = &shard;
    std::thread::scope(|scope| {
        let first = ferrobase_log::spawn_scoped(scope, || shard.open(&acme));
        shard.stderr.wait_for(&["event=\"org_boot_held\"", "org=acme"]);
        let second = ferrobase_log::spawn_scoped(scope, || shard.open(&other));
        // The second open is refused at once, or it joins the held boot: wait for either line, then assert which.
        shard.stderr.wait_until("a refusal or a join", |lines| {
            lines.iter().any(|line| {
                line.contains("org=acme") && (line.contains("event=\"open_refused\"") || line.contains("event=\"open_joined\""))
            })
        });
        assert_eq!(shard.stderr.count(&["event=\"open_joined\""]), 0, "a different request does not join:\n{}", shard.stderr.text());
        let (status, answer) = second.join().unwrap();
        assert_eq!((status, code_of(&answer)), (409, "already_open"), "{answer}");
        assert!(answer["error"]["message"].as_str().unwrap_or_default().contains("data differs"), "{answer}");
        release.write_all(b"go\n").unwrap();
        release.flush().unwrap();
        assert_eq!(first.join().unwrap(), (200, json!({"opened": true})), "{}", shard.stderr.text());
    });
    assert_eq!(shard.org_names(), ["acme"]);
}

/// Ruling 9: a boot runs to its end when the caller goes away. The client closes its connection while the boot is held;
/// after the release the org opens and is listed.
#[test]
fn a_boot_runs_to_its_end_when_the_caller_goes_away() {
    let mut shard = ShardChild::start(&["--test-hold-boot"]);
    let acme = Org::new("acme");
    let body = acme.body().to_string();
    let mut stream = UnixStream::connect(&shard.paths[0]).unwrap();
    let head = format!(
        "POST /shard/open HTTP/1.1\r\nhost: shard\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    shard.stderr.wait_for(&["event=\"org_boot_held\"", "org=acme"]);
    drop(stream);
    let stdin = shard.stdin.as_mut().unwrap();
    stdin.write_all(b"go\n").unwrap();
    stdin.flush().unwrap();
    shard.stderr.wait_for(&["event=\"org_open\"", "org=acme"]);
    assert_eq!(shard.org_names(), ["acme"]);
}

/// The Task 5 ruling on concern 5: an old socket file whose connect fails is removed and the shard starts (the twin);
/// a socket that answers belongs to a live process, and the start fails with `socket_in_use`.
#[test]
fn a_live_socket_is_in_use_and_a_stale_one_is_replaced() {
    let sockets = ferrobase_testlog::private_tempdir();
    let paths = socket_paths(sockets.path());
    drop(std::os::unix::net::UnixListener::bind(&paths[0]).unwrap());
    assert!(paths[0].exists(), "the stale socket file stays after its listener is gone");
    let shard = ShardChild::start_in(sockets, paths.clone(), &[]);
    assert!(shard.org_names().is_empty(), "the shard serves on the place of the stale socket");
    let second = ferrobase_testlog::private_tempdir();
    // The live socket comes last, so that the second start binds two sockets first; they go when it fails.
    let args = shard_args(&[second.path().join("c"), second.path().join("h"), paths[0].clone()], &[]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = exit_output(&mut ferrobase(&args));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("socket_in_use"), "{stderr}");
    assert!(!second.path().join("c").exists() && !second.path().join("h").exists(), "no socket of the second start stays: {stderr}");
    assert!(paths[0].exists(), "the live socket stays");
    assert!(shard.org_names().is_empty(), "the first shard still answers");
}

/// The refusals of the start (review I5), each with its twin: the other tests start with shard keys, three paths,
/// absolute paths in directories of mode 0700, and no file at the paths.
#[test]
fn the_start_refuses_bad_arguments_and_socket_paths() {
    let root = ferrobase_testlog::private_tempdir();
    let good = socket_paths(root.path());
    let real = ferrobase_testlog::private_tempdir();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();
    let plain = root.path().join("plain");
    std::fs::write(&plain, "").unwrap();
    let cases: Vec<([PathBuf; 3], Vec<&str>, &str)> = vec![
        (good.clone(), vec!["--set", "http.port=8080"], "the shard takes only the keys shard.*"),
        (
            good.clone(),
            vec!["--set", "log.sentry.dsn=http://k@127.0.0.1:1/1"],
            "give it in the environment variable FERROBASE_LOG_SENTRY_DSN",
        ),
        (good.clone(), vec!["--set", "log.sentry.sampleRate=2"], "log.sentry.sampleRate"),
        ([good[0].clone(), good[0].clone(), good[2].clone()], vec![], "is given for two sockets"),
        ([PathBuf::from("config.sock"), good[1].clone(), good[2].clone()], vec![], "is not absolute"),
        ([link.join("s"), good[1].clone(), good[2].clone()], vec![], "cannot be read as a directory that is not a link"),
        ([good[0].clone(), plain.clone(), good[2].clone()], vec![], "names a file that is not a socket"),
    ];
    for (paths, more, needle) in cases {
        let args = shard_args(&paths, &more);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = exit_output(&mut ferrobase(&args));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{needle}: {stderr}");
        assert!(stderr.contains(needle), "{needle}: {stderr}");
        assert!(!good[0].exists(), "{needle}: no socket stays after the failed start");
    }
    assert!(plain.is_file(), "the file that is not a socket is not removed");
}

/// The refusals of the body of an open (review I5): a relative path, a body that is not JSON, and an unknown field are
/// `invalid_request`, as is a `set` with no `http.publicUrl`; a data directory that is the app directory, or that holds or is inside the data directory of an
/// open org, is refused. The twins: O1 opens orgs on sibling data directories with a valid body.
#[test]
fn the_open_refuses_a_bad_body_and_a_nested_data_directory() {
    let shard = ShardChild::start(&[]);
    let root = ferrobase_testlog::private_tempdir();
    let acme = Org::on("acme", ferrobase_testlog::private_tempdir_in(root.path()));
    assert_eq!(shard.open(&acme).0, 200, "{}", shard.stderr.text());
    // Its env file stays while the test runs: a refusal that the shard missed would then open beta, not fail on it.
    let beta = Org::new("beta");
    let mut relative = beta.body();
    relative["envFile"] = json!("supervisor.env");
    let mut unknown = beta.body();
    unknown["extra"] = json!(1);
    // The final ruling M6: the supervisor owns the public URL of each org. The twin: each other open gives it.
    let mut no_url = beta.body();
    no_url["set"] = json!({});
    for (what, body) in [("a relative path", relative), ("an unknown field", unknown), ("no http.publicUrl in set", no_url)] {
        let (status, answer) = shard.request("POST", "/shard/open", Some(&body));
        assert_eq!((status, code_of(&answer)), (400, "invalid_request"), "{what}: {answer}");
    }
    let (status, answer) = raw_open(&shard, "{\"org\":");
    assert_eq!((status, code_of(&answer)), (400, "invalid_request"), "not JSON: {answer}");
    let mut on_app = beta.body();
    on_app["data"] = json!(shared().app.path());
    let (status, answer) = shard.request("POST", "/shard/open", Some(&on_app));
    assert_eq!((status, code_of(&answer)), (400, "invalid_request"), "the app directory: {answer}");
    let inside = acme.data.path().join("inner");
    let holds = root.path().to_path_buf();
    for (what, data) in [("inside", inside), ("holds", holds)] {
        let mut body = beta.body();
        body["data"] = json!(data);
        let (status, answer) = shard.request("POST", "/shard/open", Some(&body));
        assert_eq!((status, code_of(&answer)), (409, "data_dir_locked"), "{what}: {answer}");
    }
    assert_eq!(shard.org_names(), ["acme"]);
}

/// G1 and G2 of the re-review: a setting of the supervisor that its key refuses is `invalid_config` (400), not
/// `open_failed`, so that the supervisor does not take it for a fault of the shard. The twin, and G2: the same org with
/// valid settings opens on a data directory two levels below the first one that does not exist yet.
#[test]
fn a_bad_setting_is_invalid_config_and_a_deep_new_data_directory_opens() {
    let shard = ShardChild::start(&[]);
    let root = ferrobase_testlog::private_tempdir();
    let acme = Org::on("acme", ferrobase_testlog::private_tempdir());
    let mut body = acme.body();
    body["data"] = json!(root.path().join("new/acme"));
    let mut bad = body.clone();
    // A bind that does not parse: `listener_settings::parse_binds` refuses it before the database opens.
    bad["set"]["listeners.bind"] = json!("no-such-form");
    let (status, answer) = shard.request("POST", "/shard/open", Some(&bad));
    assert_eq!((status, code_of(&answer)), (400, "invalid_config"), "{answer}");
    let (status, answer) = shard.request("POST", "/shard/open", Some(&body));
    assert_eq!((status, answer), (200, json!({"opened": true})), "{}", shard.stderr.text());
    assert!(root.path().join("new/acme/lock").is_file(), "the boot made the data directory");
    assert_eq!(shard.org_names(), ["acme"]);
}

/// Fix G: a mistake in the app's settings (an unknown key of `ferrobase` in package.json, which the auth load refuses)
/// is `invalid_config` (400) with the key in the message, not `open_failed`. The twin: the shared app opens.
#[test]
fn an_unknown_package_json_key_is_invalid_config() {
    let shard = ShardChild::start(&[]);
    let app = example_copy();
    let package_path = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&package_path).unwrap()).unwrap();
    package["ferrobase"]["nope"] = json!(1);
    std::fs::write(&package_path, package.to_string()).unwrap();
    let acme = Org::new("acme");
    let mut bad = acme.body();
    bad["appDir"] = json!(app.path());
    let (status, answer) = shard.request("POST", "/shard/open", Some(&bad));
    assert_eq!((status, code_of(&answer)), (400, "invalid_config"), "{answer}");
    let message = answer["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("ferrobase.nope"), "{answer}");
    let (status, answer) = shard.open(&acme);
    assert_eq!((status, answer), (200, json!({"opened": true})), "{}", shard.stderr.text());
}

/// Plan 9-2, checklist 41, ruling R-6-D1b (Linux): the shard closes a descriptor that it inherited with no close-on-exec
/// before its runtime starts, so no org and no child of the shard gets it. A shell opens the descriptor (fd 7, with no
/// close-on-exec) and execs the shard in the same process: the test process itself leaks no descriptor to the children
/// of the other tests.
///
/// With no `TZ` the shard first execs itself with `TZ=UTC` (lane js-utc, R-9-UTC): the descriptor goes through that
/// exec, and the close after it still finds it. The line of `SHOW_REEXEC_ENV` proves that the exec ran.
#[cfg(target_os = "linux")]
#[test]
fn the_shard_closes_an_inherited_descriptor() {
    let stderr = shard_with_an_inherited_descriptor(None);
    assert!(stderr.lines().any(|line| line == ferrobase::utc_zone::REEXEC_LINE), "the exec to UTC ran first:\n{stderr}");
}

/// The twin with `TZ=UTC`, as the router starts each shard: no exec, and the close finds the descriptor.
#[cfg(target_os = "linux")]
#[test]
fn the_shard_closes_an_inherited_descriptor_with_no_exec() {
    let stderr = shard_with_an_inherited_descriptor(Some("UTC"));
    assert!(!stderr.lines().any(|line| line == ferrobase::utc_zone::REEXEC_LINE), "no exec with TZ=UTC:\n{stderr}");
}

/// Starts a shard with fd 7 open on a file and `TZ` = `tz` (none: no `TZ`), asserts that the ready shard holds no
/// descriptor of the file, and gives its stderr.
#[cfg(target_os = "linux")]
fn shard_with_an_inherited_descriptor(tz: Option<&str>) -> String {
    let dir = ferrobase_testlog::private_tempdir();
    let leaked = dir.path().join("leaked");
    std::fs::write(&leaked, b"leaked").unwrap();
    let leaked = std::fs::canonicalize(&leaked).unwrap();
    let sockets = ferrobase_testlog::private_tempdir();
    let paths = socket_paths(sockets.path());
    let args = shard_args(&paths, &[]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let shard_command = ferrobase(&args);
    let mut command = Command::new("/bin/sh");
    command.env_clear().envs(shard_command.get_envs().filter_map(|(key, value)| value.map(|value| (key, value))));
    command.env_remove("TZ").env(ferrobase::utc_zone::SHOW_REEXEC_ENV, "1");
    if let Some(tz) = tz {
        command.env("TZ", tz);
    }
    command.arg("-c").arg("exec 7<\"$0\" && exec \"$@\"").arg(&leaked).arg(shard_command.get_program()).args(shard_command.get_args());
    let shard = ShardChild::spawn(command, sockets, paths);
    let fd_dir = PathBuf::from(format!("/proc/{}/fd", shard.child.id()));
    let mut held = Vec::new();
    for entry in std::fs::read_dir(&fd_dir).unwrap() {
        let entry = entry.unwrap();
        if std::fs::read_link(entry.path()).is_ok_and(|target| target == leaked) {
            held.push(entry.file_name());
        }
    }
    assert!(held.is_empty(), "the shard holds the inherited file as {held:?}\n{}", shard.stderr.text());
    shard.stderr.text()
}

/// `POST /shard/open` with the raw body `body`.
fn raw_open(shard: &ShardChild, body: &str) -> (u16, Value) {
    let mut stream = UnixStream::connect(&shard.paths[0]).unwrap();
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let head = format!(
        "POST /shard/open HTTP/1.1\r\nhost: shard\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    (head.split(' ').nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap())
}
