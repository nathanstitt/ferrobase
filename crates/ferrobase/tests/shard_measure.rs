//! The org cap of a shard: a measurement (plan 9-1, Task 11; rulings 2, 11 and 12). The tests are ignored: run each one
//! by hand, in release mode, with
//! `cargo test --release -p ferrobase --test integration -- --ignored --exact --nocapture shard_measure::<test>`.
//! The variable `FERROBASE_MEASURE_MAX` sets the last count of orgs (the default is 200; at most 600).
//!
//! Each test starts `ferrobase shard` as a child process, with `shard.memoryMb` and `shard.maxOrgs` set so high that
//! no ceiling of the shard stops the run (the memory check counts limits, not use: an org of the default sizes counts
//! 160 MiB with its 2 idle runtimes, so the default 8192 MiB lets only 51 orgs open). It opens orgs of the example app
//! with no JS listener, each on a new data directory, up to each count of [`COUNTS`]. After each count it sends one
//! request to each open org on the HTTP socket (`GET /api/notes/digest/last`, which runs the server code of the org),
//! and then reads the resident size and the thread count of the shard: from `/proc/<pid>/status` on Linux, from `ps` on
//! macOS. It prints one line for each count.
//!
//! The three tests differ only by the builds of the orgs: each org has its own copy of one build; all orgs share one
//! build directory; or the orgs have ten distinct package sets (ruling 2: each org of a set has the operator package
//! `meas<i>` installed), with one build for each set.
//!
//! The tests assert correctness only (each open and each request passes). `HANG_GUARD` is a failure path only.
use crate::common;

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::{fs::PermissionsExt as _, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Stdio},
};

use common::{PUBLIC_URL, copy_dir, ferrobase, guarded_output, shard::example_copy_with_no_js_listener, start_app, wait_guarded};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

/// The counts of open orgs after which the tests read the numbers. A run stops at `FERROBASE_MEASURE_MAX` (the default
/// is 200, the last count of the plan); the counts above 200 check that the slope stays the same up to the cap.
const COUNTS: [usize; 9] = [1, 10, 50, 100, 200, 300, 400, 500, 600];

/// The last count of a run with no `FERROBASE_MEASURE_MAX`.
const DEFAULT_MAX: usize = 200;

/// The count of the distinct package sets of [`ten_distinct_builds`].
const SETS: usize = 10;

/// The opens that run at one time.
const PARALLEL_OPENS: usize = 8;

/// The route of the example app that each request asks for: public, and it runs the server code of the org.
const ROUTE: &str = "/api/notes/digest/last";

/// The orgs of each build: each org its own copy of one build.
#[test]
#[ignore = "a measurement: run by hand in release mode with --ignored --nocapture"]
fn own_build_for_each_org() {
    let app = example_copy_with_no_js_listener();
    let build = build_of(app.path(), ferrobase_testlog::private_tempdir().path());
    measure("own builds", app.path(), |_| {
        let data = ferrobase_testlog::private_tempdir();
        let copy = ferrobase_testlog::private_tempdir();
        copy_dir(build.path(), copy.path());
        OrgDirs { data, build: Build::Own(copy) }
    });
}

/// All orgs share one build directory.
#[test]
#[ignore = "a measurement: run by hand in release mode with --ignored --nocapture"]
fn one_shared_build() {
    let app = example_copy_with_no_js_listener();
    let build = build_of(app.path(), ferrobase_testlog::private_tempdir().path());
    let path = build.path().to_path_buf();
    measure("one shared build", app.path(), |_| OrgDirs { data: ferrobase_testlog::private_tempdir(), build: Build::Shared(path.clone()) });
}

/// The orgs have [`SETS`] distinct package sets: org `n` has the operator package `meas<n % SETS>`. Each set has one
/// data directory that a `serve` made once and that has the package installed; each org opens a copy of the data
/// directory of its set, with the build of the set.
#[test]
#[ignore = "a measurement: run by hand in release mode with --ignored --nocapture"]
fn ten_distinct_builds() {
    let app = example_copy_with_no_js_listener();
    let packages = ferrobase_testlog::private_tempdir();
    let sets: Vec<(tempfile::TempDir, tempfile::TempDir)> = (0..SETS)
        .map(|index| {
            let package = write_package(packages.path(), index);
            let data = ferrobase_testlog::private_tempdir();
            drop(start_app(app.path(), data.path()));
            let mut install = ferrobase(&["package", "install", path_text(&package), "--app", path_text(app.path()), "--data"]);
            install.arg(data.path()).arg("--json");
            let output = guarded_output(&mut install);
            assert!(output.status.success(), "the install of meas{index}: {}", String::from_utf8_lossy(&output.stdout));
            let build = build_of(app.path(), data.path());
            (data, build)
        })
        .collect();
    measure("ten distinct builds", app.path(), |n| {
        let (template, build) = &sets[n % SETS];
        let data = ferrobase_testlog::private_tempdir();
        copy_dir(template.path(), data.path());
        OrgDirs { data, build: Build::Shared(build.path().to_path_buf()) }
    });
}

/// The build of `app` for the package set of the data directory `data` (`ferrobase build --data`, Task 9).
fn build_of(app: &Path, data: &Path) -> tempfile::TempDir {
    let out = ferrobase_testlog::private_tempdir();
    let mut build = ferrobase(&["build", "--app", path_text(app), "--data", path_text(data), "--out", path_text(out.path())]);
    let output = guarded_output(&mut build);
    assert!(output.status.success(), "the build of {}: {}", data.display(), String::from_utf8_lossy(&output.stderr));
    out
}

/// Writes the operator package `meas<index>` (one public route) in `root`, and gives its directory.
fn write_package(root: &Path, index: usize) -> PathBuf {
    let dir = root.join(format!("meas{index}"));
    std::fs::create_dir_all(dir.join("server")).unwrap();
    let manifest = format!(
        "import {{ defineManifest }} from '@ferrobase/client/manifest'\n\nexport default defineManifest({{\n    name: 'meas{index}',\n    version: '1.0.0',\n    description: 'A package of the measurement',\n    peerVersions: {{ ferrobase: '*' }},\n    server: 'server/index.ts',\n}})\n"
    );
    std::fs::write(dir.join("manifest.ts"), manifest).unwrap();
    let server = format!(
        "import {{ routes }} from 'ferrobase:server'\n\nroutes.get('/hello', async () => new Response('meas{index}'), {{ public: true }})\n"
    );
    std::fs::write(dir.join("server/index.ts"), server).unwrap();
    dir
}

/// The text of a path that a test made.
fn path_text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The build of one org: a directory of its own, or a directory that other orgs share.
enum Build {
    Own(tempfile::TempDir),
    Shared(PathBuf),
}

impl Build {
    fn path(&self) -> &Path {
        match self {
            Build::Own(dir) => dir.path(),
            Build::Shared(path) => path,
        }
    }
}

/// The directories of one org: its data directory, its build and the private directory of its supervisor.
struct OrgDirs {
    data: tempfile::TempDir,
    build: Build,
}

/// An org of the run.
struct Org {
    name: String,
    dirs: OrgDirs,
    supervisor: tempfile::TempDir,
}

impl Org {
    fn new(n: usize, dirs: OrgDirs) -> Org {
        let supervisor = ferrobase_testlog::private_tempdir();
        let env = supervisor.path().join("supervisor.env");
        std::fs::write(&env, "").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        Org { name: format!("org{n}"), dirs, supervisor }
    }

    fn body(&self, app: &Path) -> Value {
        json!({
            "org": self.name,
            "appDir": app,
            "data": self.dirs.data.path(),
            "prebuilt": self.dirs.build.path(),
            "set": {"http.publicUrl": PUBLIC_URL},
            "envFile": self.supervisor.path().join("supervisor.env"),
        })
    }
}

/// A shard in a child process, with its stderr in a file.
struct ShardChild {
    child: Child,
    /// The directory of the sockets (mode 0700) and of the stderr file.
    dir: tempfile::TempDir,
}

impl ShardChild {
    /// Starts `ferrobase shard` with ceilings that do not stop the run, and waits for its ready line.
    fn start() -> ShardChild {
        let dir = ferrobase_testlog::private_tempdir();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
        let stderr = std::fs::File::create(dir.path().join("stderr.log")).unwrap();
        let args = [
            "shard".to_string(),
            "--config-socket".to_string(),
            path("config.sock"),
            "--http-socket".to_string(),
            path("http.sock"),
            "--listen-socket".to_string(),
            path("listen.sock"),
            "--set".to_string(),
            "shard.memoryMb=10000000".to_string(),
            "--set".to_string(),
            "shard.maxOrgs=100000".to_string(),
        ];
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut child = ferrobase(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(stderr).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let shard = ShardChild { child, dir };
        let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}\n{}", shard.stderr()));
        assert_eq!(ready["event"], "ready", "{line}");
        shard
    }

    fn socket(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn stderr(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("stderr.log")).unwrap_or_default()
    }

    /// The resident size of the shard in KiB and its thread count.
    fn numbers(&self) -> (u64, u64) {
        process_numbers(self.child.id())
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

/// The resident size in KiB and the thread count of the process `pid`, from `/proc/<pid>/status`.
#[cfg(target_os = "linux")]
fn process_numbers(pid: u32) -> (u64, u64) {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let field = |name: &str| -> u64 {
        let line = status.lines().find(|line| line.starts_with(name)).unwrap_or_else(|| panic!("no {name} in {status}"));
        line[name.len()..].trim().trim_end_matches("kB").trim().parse().unwrap()
    };
    (field("VmRSS:"), field("Threads:"))
}

/// The resident size in KiB (`ps -o rss=`) and the thread count (the lines of `ps -M` but its header) of the process
/// `pid`.
#[cfg(not(target_os = "linux"))]
fn process_numbers(pid: u32) -> (u64, u64) {
    let pid = pid.to_string();
    let rss = std::process::Command::new("ps").args(["-o", "rss=", "-p", &pid]).output().unwrap();
    let rss = String::from_utf8(rss.stdout).unwrap().trim().parse().unwrap();
    let threads = std::process::Command::new("ps").args(["-M", "-p", &pid]).output().unwrap();
    let lines = String::from_utf8(threads.stdout).unwrap().lines().count();
    (rss, u64::try_from(lines.saturating_sub(1)).unwrap())
}

/// One HTTP/1.1 request on the Unix socket `socket`: the status and the body.
fn request(socket: &Path, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&Value>) -> (u16, String) {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let body = body.map_or_default(Value::to_string);
    let mut head = format!("{method} {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\ncontent-length: {}\r\n", body.len());
    if !body.is_empty() {
        head.push_str("content-type: application/json\r\n");
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let text = String::from_utf8_lossy(&answer).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or_else(|| panic!("{method} {path}: no answer: {text}"));
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or_else(|| panic!("{method} {path}: {head}"));
    (status, body.to_string())
}

/// The last count of the run: `FERROBASE_MEASURE_MAX`, or [`DEFAULT_MAX`].
fn max_count() -> usize {
    std::env::var("FERROBASE_MEASURE_MAX").map_or(DEFAULT_MAX, |text| text.parse().unwrap())
}

/// Opens orgs of `app` in a new shard up to each count of [`COUNTS`] up to `FERROBASE_MEASURE_MAX`, with the
/// directories that `dirs_of` gives for the org `n`, and prints the numbers of the shard after each count.
fn measure(label: &str, app: &Path, dirs_of: impl Fn(usize) -> OrgDirs + Sync) {
    let max = max_count();
    let shard = ShardChild::start();
    let (base_rss, base_threads) = shard.numbers();
    println!("{label}: orgs 0, rss {base_rss} KiB, threads {base_threads}");
    let mut orgs: Vec<Org> = Vec::new();
    for count in COUNTS.into_iter().filter(|count| *count <= max) {
        let started = std::time::Instant::now();
        let new: Vec<Org> = (orgs.len()..count).map(|n| Org::new(n, dirs_of(n))).collect();
        for chunk in new.chunks(PARALLEL_OPENS) {
            std::thread::scope(|scope| {
                for org in chunk {
                    let config = shard.socket("config.sock");
                    ferrobase_log::spawn_scoped(scope, move || {
                        let (status, answer) = request(&config, "POST", "/shard/open", &[], Some(&org.body(app)));
                        assert_eq!(status, 200, "the open of {}: {answer}", org.name);
                    });
                }
            });
        }
        let opened = started.elapsed();
        orgs.extend(new);
        let http = shard.socket("http.sock");
        for org in &orgs {
            let (status, answer) = request(&http, "GET", ROUTE, &[("Ferrobase-Org", &org.name)], None);
            assert_eq!(status, 200, "{ROUTE} of {}: {answer}", org.name);
        }
        let (rss, threads) = shard.numbers();
        let added = u64::try_from(count).unwrap();
        let tenths = threads.saturating_sub(base_threads) * 10 / added;
        println!(
            "{label}: orgs {count}, rss {rss} KiB, threads {threads}, rss per org {} KiB, threads per org {}.{}, opens {:.1} s",
            rss.saturating_sub(base_rss) / added,
            tenths / 10,
            tenths % 10,
            opened.as_secs_f64(),
        );
    }
    assert!(!shard.stderr().contains("panicked"), "{}", shard.stderr());
}
