//! The command `ferrobase shard`, its config socket and the open of an org (plan 9-1, Task 5; rulings 4-12, 21 and 23).
//!
//! Each test runs the shard as a child process (ruling P1 of the lane: the ready line, the check of the socket
//! directories, the stop at SIGTERM and the exit codes are of the process) and talks to it with a small HTTP/1.1 client
//! over the config socket. Each org opens a copy of the example app with one build that all tests share (an org never
//! builds, ruling 2b; orgs with the same packages share one build).
//!
//! Test rules: no sleep, no poll, no fixed port. A test waits on a line of the shard. `HANG_GUARD` is a failure path only.
//! Each refusal has a twin that passes.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::{fs::PermissionsExt as _, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ExitStatus, Stdio},
    sync::{Arc, Condvar, Mutex, OnceLock, PoisonError},
};

use common::{PUBLIC_URL, example_copy, exit_output, ferrobase, in_process::prebuilt_of, private_dir, start_app, wait_guarded};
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
        let sockets = private_dir();
        let paths = socket_paths(sockets.path());
        let args = shard_args(&paths, more);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut child = ferrobase(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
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
        let body = body.map(Value::to_string).unwrap_or_default();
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
        Org::on(name, private_dir())
    }

    /// The org `name` on the data directory `data`.
    fn on(name: &str, data: tempfile::TempDir) -> Org {
        let supervisor = private_dir();
        let env = supervisor.path().join("supervisor.env");
        std::fs::write(&env, "").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        Org { name: name.to_string(), data, supervisor }
    }

    /// The body of its open, with the public URL in the `set` of the supervisor.
    fn body(&self) -> Value {
        json!({
            "org": self.name,
            "appDir": shared().app.path(),
            "data": self.data.path(),
            "prebuilt": shared().prebuilt.path(),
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
    assert_eq!(first["memoryMb"], 2 * 64 + 16, "{orgs}");
    let (status, again) = shard.open(&acme);
    assert_eq!((status, code_of(&again)), (409, "already_open"), "{again}");
    let (status, stats) = shard.request("GET", "/shard/stats", None);
    assert_eq!(status, 200, "{stats}");
    assert_eq!(stats["orgs"], 2, "{stats}");
    assert_eq!(stats["opening"], 0, "{stats}");
    assert_eq!(stats["memoryMb"], 2 * (2 * 64 + 16), "{stats}");
    assert_eq!(stats["stopping"], false, "{stats}");
    assert_eq!(stats["ceilings"], json!({"maxOrgs": 50, "maxKeptRuntimes": 32, "memoryMb": 8192}), "{stats}");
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
        shard.stderr.wait_for(&["event=\"open_joined\"", "org=acme"]);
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
    // A data directory that a `serve` child holds.
    let held = private_dir();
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

/// Ruling 12: an open whose need passes `shard.memoryMb` is `memory_full` (an org of the default sizes counts 144 MiB).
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
        let root = private_dir();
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
    let root = private_dir();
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

/// Ruling 12: when the kept runtimes of all orgs pass `shard.maxKeptRuntimes`, the shard closes each org and exits 70.
/// The twin: O8, whose orgs keep no runtime, exits 0.
#[test]
fn kept_runtimes_past_the_bound_end_the_shard_with_70() {
    let mut shard = ShardChild::start(&["--set", "shard.maxKeptRuntimes=1", "--test-kept-at-open", "2"]);
    let acme = Org::new("acme");
    // The answer can come before the stop, or the stop can close the connection first.
    let _ = shard.try_request("POST", "/shard/open", Some(&acme.body()));
    let status = shard.wait();
    assert_eq!(status.code(), Some(70), "{}", shard.stderr.text());
    shard.stderr.wait_for(&["event=\"kept_runtimes_past_bound\""]);
    assert_eq!(shard.stderr.count(&["event=\"org_closed\"", "org=acme"]), 1, "{}", shard.stderr.text());
}
