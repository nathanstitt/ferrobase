//! The lock of `e2e-native/fixture/node_modules` for the tests that read that tree
//! (`ferrobase_build::fixture_lock`). `e2e-native/build-binaries.sh` deletes, installs and patches the tree in place;
//! it and the tests hold one lock, so a test never reads a tree that a build is changing. The lock is a kernel lock,
//! flock(2), on one lock file (review 18, item 1): the shell holds it on a descriptor that it opened
//! (`e2e-native/lib/fixture-lock.sh`), Rust on its own open file. A holder that ends (also by kill -9) frees it at once,
//! so there is no stale lock to take over. The tests (readers of the tree) hold the lock shared, also from many
//! processes; the shell holds it exclusive.
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
};

use ferrobase_build::fixture_lock::{hold, lock_file, native_fixture};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn lib() -> PathBuf {
    repo_root().join("e2e-native/lib/fixture-lock.sh")
}

/// `fixture_lock_take` and then `fixture_lock_release` of the shell, as `build-binaries.sh` runs them, on `file`.
fn shell_take(file: &Path) -> std::process::Output {
    Command::new("/bin/sh")
        .args(["-c", ". \"$1\"; fixture_lock_take build-binaries-test && fixture_lock_release", "sh"])
        .arg(lib())
        .env("FIXTURE_LOCK", file)
        .output()
        .unwrap()
}

/// A shell that holds the lock `file` until its stdin ends. `child` (when set) is a command that the shell starts in
/// the background after the take, with the lock's descriptor inherited; its pid is in the line `locked <shell> <child>`.
struct ShellHolder {
    process: Child,
    _lines: BufReader<ChildStdout>,
    shell: u32,
    child: Option<u32>,
}

impl ShellHolder {
    fn start(file: &Path, child: Option<&str>) -> ShellHolder {
        let script = format!(
            ". \"$1\"; fixture_lock_take 'shell holder' || exit 1; {}; echo \"locked $$ ${{CHILD:-}}\"; read _; fixture_lock_release",
            child.map_or_else(|| ":".to_string(), |command| format!("{command} < /dev/null > /dev/null & CHILD=$!"))
        );
        let mut process = Command::new("/bin/sh")
            .args(["-c", &script, "sh"])
            .arg(lib())
            .env("FIXTURE_LOCK", file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap());
        let mut line = String::new();
        lines.read_line(&mut line).unwrap();
        let words: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(words.first(), Some(&"locked"), "the shell did not take the lock: {line:?}");
        let shell = words[1].parse().unwrap();
        let child = words.get(2).map(|pid| pid.parse().unwrap());
        ShellHolder { process, _lines: lines, shell, child }
    }
}

fn kill_9(pid: u32) {
    let status = Command::new("/bin/kill").args(["-9", &pid.to_string()]).status().unwrap();
    assert!(status.success(), "kill -9 {pid}");
}

/// Blocks until no process holds the lock `file`: a blocking flock(2) of a new open file, which the kernel grants when
/// the last holder ended (an event, not a poll).
fn wait_until_free(file: &Path) {
    let waited = Command::new("python3")
        .args(["-I", "-c", "import fcntl, sys; f = open(sys.argv[1], 'a'); fcntl.flock(f, fcntl.LOCK_EX)"])
        .arg(file)
        .status()
        .unwrap();
    assert!(waited.success());
}

#[test]
fn the_native_fixture_holds_the_lock_of_its_node_modules() {
    let fixture = native_fixture();
    assert!(fixture.join("node_modules/one/package.json").is_file());
    // A build that starts now is refused, with a line that names the holder.
    let output = shell_take(&lock_file());
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("uses e2e-native/fixture/node_modules now"), "{stderr}");
    assert!(stderr.contains(&std::process::id().to_string()), "{stderr}");
}

#[test]
fn two_holders_of_one_process_share_the_lock_and_the_last_frees_it() {
    let work = ferrobase_testlog::private_tempdir();
    let file = work.path().join("out/fixture-node-modules.lock");
    let first = hold(&file, "first").unwrap();
    let second = hold(&file, "second").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{} first\n", std::process::id()));
    drop(first);
    assert_eq!(shell_take(&file).status.code(), Some(1), "the second holder still holds it");
    drop(second);
    let output = shell_take(&file);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

/// Review 18, item 1: a holder in the shell against a taker in Rust.
#[test]
fn a_lock_that_the_shell_holds_is_refused_in_rust_with_its_owner() {
    let work = ferrobase_testlog::private_tempdir();
    let file = work.path().join("lock");
    let mut holder = ShellHolder::start(&file, None);
    let error = hold(&file, "a test").expect_err("the shell holds the lock");
    assert!(error.contains("shell holder") && error.contains(&holder.shell.to_string()), "{error}");
    drop(holder.process.stdin.take());
    assert!(holder.process.wait().unwrap().success());
    drop(hold(&file, "a test").expect("the shell released the lock"));
}

/// Review 18, item 1: a holder in Rust against a taker in the shell.
#[test]
fn a_lock_that_rust_holds_is_refused_in_the_shell_with_its_owner() {
    let work = ferrobase_testlog::private_tempdir();
    let file = work.path().join("lock");
    let held = hold(&file, "a rust holder").unwrap();
    let output = shell_take(&file);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("a rust holder") && stderr.contains(&std::process::id().to_string()), "{stderr}");
    drop(held);
    let output = shell_take(&file);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

/// The environment variable that makes the test `READER_TEST` of this binary a reader that holds the lock of the file
/// that the variable names until its stdin ends.
const READER: &str = "FERROBASE_FIXTURE_READER";
const READER_TEST: &str = "readers_in_two_processes_share_the_lock_and_the_shell_lock_excludes_them";

/// A reader of the tree in another process: this test binary, which runs `READER_TEST` with `READER` set to `file`.
struct ChildReader {
    process: Child,
    _lines: BufReader<ChildStdout>,
}

impl ChildReader {
    /// Starts the child and returns it with its answer: `held` (it holds the lock until `end`) or `refused`.
    fn start(file: &Path) -> (ChildReader, String) {
        let module = module_path!().split_once("::").map_or("", |(_, path)| path);
        let test = if module.is_empty() { READER_TEST.to_string() } else { format!("{module}::{READER_TEST}") };
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture", "--test-threads", "1"])
            .env(READER, file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let Some(stdout) = process.stdout.take() else {
            let status = process.wait();
            panic!("the child reader has no stdout ({status:?})");
        };
        let mut lines = BufReader::new(stdout);
        let mut seen = String::new();
        loop {
            let mut line = String::new();
            if lines.read_line(&mut line).unwrap_or(0) == 0 {
                let status = process.wait();
                panic!("the child reader ended before its answer ({status:?}): {seen}");
            }
            let answer = line.trim();
            if answer == "held" || answer == "refused" {
                return (ChildReader { process, _lines: lines }, answer.to_string());
            }
            seen.push_str(&line);
        }
    }

    /// Ends the child: the end of its stdin drops its lock.
    fn end(mut self) {
        drop(self.process.stdin.take());
        assert!(self.process.wait().unwrap().success(), "the child reader failed");
    }
}

/// The tests that read the tree run in many processes at one time (cargo-nextest runs each test in its own process):
/// each reader takes a shared lock, and the exclusive lock of the shell (a build of the binaries) excludes them all.
#[test]
fn readers_in_two_processes_share_the_lock_and_the_shell_lock_excludes_them() {
    if let Some(file) = std::env::var_os(READER) {
        // The test harness writes the name of the test with no line end before the first line of the child.
        let held = hold(Path::new(&file), "a reader in a child");
        println!("\n{}", if held.is_ok() { "held" } else { "refused" });
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        drop(held);
        return;
    }
    let work = ferrobase_testlog::private_tempdir();
    let file = work.path().join("lock");
    let (child, answer) = ChildReader::start(&file);
    assert_eq!(answer, "held", "the child reader was refused on a free lock");
    let held = hold(&file, "a reader in the parent");
    assert!(held.is_ok(), "a reader of another process holds the lock, and this reader is refused: {held:?}");
    let output = shell_take(&file);
    assert_eq!(output.status.code(), Some(1), "the shell took the lock while two readers hold it: {output:?}");
    drop(held);
    let output = shell_take(&file);
    assert_eq!(output.status.code(), Some(1), "the shell took the lock while the child reader holds it: {output:?}");
    child.end();
    let output = shell_take(&file);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    // While the shell holds the lock, a reader of this process and a reader of another process are both refused.
    let mut holder = ShellHolder::start(&file, None);
    let refused = hold(&file, "a reader in the parent");
    assert!(refused.is_err(), "a reader took the lock that the shell holds");
    let (child, answer) = ChildReader::start(&file);
    assert_eq!(answer, "refused", "a reader of another process took the lock that the shell holds");
    child.end();
    drop(holder.process.stdin.take());
    assert!(holder.process.wait().unwrap().success());
}

/// Review 18, item 1 (probe P23): a holder that is killed with kill -9 frees the lock at once, with no take-over.
#[test]
fn a_kill_9_of_the_shell_holder_frees_the_lock() {
    let work = ferrobase_testlog::private_tempdir();
    let file = work.path().join("lock");
    let mut holder = ShellHolder::start(&file, None);
    assert!(hold(&file, "a test").is_err(), "the shell holds the lock");
    kill_9(holder.shell);
    holder.process.wait().unwrap();
    drop(hold(&file, "a test").expect("a killed holder holds no lock"));
    let output = shell_take(&file);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("stale"), "{output:?}");
}

/// The lock belongs to the open file, which a child of the shell inherits: after kill -9 of the shell, the child that
/// can still change the tree still holds the lock; its end frees it.
#[test]
fn a_child_of_a_killed_shell_holder_keeps_the_lock_until_it_ends() {
    let work = ferrobase_testlog::private_tempdir();
    let file = work.path().join("lock");
    // A child that runs until it is killed (it waits on a file that never grows).
    let mut holder = ShellHolder::start(&file, Some("/usr/bin/tail -f /dev/null"));
    let child = holder.child.expect("the pid of the child");
    kill_9(holder.shell);
    holder.process.wait().unwrap();
    let error = hold(&file, "a test").expect_err("the child of the killed shell holds the lock");
    assert!(error.contains("lsof"), "a holder whose shell ended is named by lsof: {error}");
    kill_9(child);
    wait_until_free(&file);
    drop(hold(&file, "a test").expect("the child ended"));
}

/// The lines of a script of `e2e-native/` that are not comments, with their numbers (from 1).
fn script_lines(name: &str) -> Vec<(usize, String)> {
    let text = std::fs::read_to_string(repo_root().join("e2e-native").join(name)).unwrap();
    text.lines().enumerate().filter(|(_, l)| !l.trim_start().starts_with('#')).map(|(n, l)| (n + 1, l.to_string())).collect()
}

/// Review 19, item 1: `build-binaries.sh` runs xcodebuild and Gradle with the lock (descriptor 7 open), so their child
/// processes change node_modules only while the lock is held. The probe of review 19 showed that neither keeps the
/// lock after it ends (Gradle runs with `--no-daemon`).
#[test]
fn build_binaries_runs_its_build_tools_with_the_lock() {
    let lines = script_lines("build-binaries.sh");
    for tool in ["xcodebuild", "./gradlew"] {
        assert!(lines.iter().any(|(_, l)| l.contains(tool)), "build-binaries.sh has no {tool}");
    }
    let closed: Vec<_> = lines.iter().filter(|(_, l)| l.contains("7>&-")).collect();
    assert!(closed.is_empty(), "build-binaries.sh closes the lock's descriptor for a command: {closed:?}");
}

/// Review 19, item 2: `run.sh` reads `e2e-native/fixture/node_modules` (the node_modules checks, `ota patch --check`,
/// `fingerprint`, `build-native`, `ota embed`) only while it holds the lock, also in the flow ota (`lib/ota.sh`).
#[test]
fn run_sh_reads_the_fixture_only_with_the_lock() {
    for script in ["run.sh", "lib/ota.sh"] {
        let lines = script_lines(script);
        let at = |what: &str| lines.iter().find(|(_, l)| l.contains(what)).map(|(n, _)| *n);
        let last = |what: &str| lines.iter().rev().find(|(_, l)| l.contains(what)).map(|(n, _)| *n);
        let release = last("fixture_lock_release").unwrap_or_else(|| panic!("{script} does not release the fixture lock"));
        assert!(last("ota embed").is_some_and(|n| n < release), "{script}: the lock is released before its last ota embed");
        if script == "run.sh" {
            let take = at("fixture_lock_take").expect("run.sh does not take the fixture lock");
            let first = at("$FIXTURE/node_modules").expect("run.sh reads no node_modules");
            assert!(take < first, "run.sh reads $FIXTURE/node_modules (line {first}) before it takes the lock (line {take})");
        }
    }
}

#[test]
fn a_directory_at_the_lock_path_is_refused_with_a_message() {
    let work = ferrobase_testlog::private_tempdir();
    let file = work.path().join("lock");
    std::fs::create_dir(&file).unwrap();
    let error = hold(&file, "a test").expect_err("a directory is no lock file");
    assert!(error.contains(&file.display().to_string()), "{error}");
    let output = shell_take(&file);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("is a directory"), "{output:?}");
}
