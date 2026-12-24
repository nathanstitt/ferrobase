//! The helpers that the test files of the router share.
pub mod root_bins;

use std::{
    collections::BTreeSet,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

/// The `ferrobase` binary of the workspace build: the file `ferrobase` in the nearest directory above the test binary
/// that holds one (`target/debug/ferrobase` for `target/debug/deps/<test>` and for the build directory layout
/// `target/debug/build/<package>/<hash>/<test>`). A test that needs it fails when it is absent; it never skips.
pub fn ferrobase_bin() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let found = exe.ancestors().skip(1).map(|dir| dir.join("ferrobase")).find(|bin| bin.is_file());
    found.unwrap_or_else(|| panic!("no file `ferrobase` above {}: run `cargo build -p ferrobase --features test-support`", exe.display()))
}

/// A fake `ferrobase` binary in `dir`: a `/bin/sh` script with the body `body`, mode 0700. The helper gives it the
/// arguments of a form; the script does not read them.
pub fn fake_bin(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    by_child("umask 077 && cat > \"$1\" && chmod 700 \"$1\"", &[path.as_os_str()], format!("#!/bin/sh\n{body}\n").as_bytes());
    path
}

/// Copies the binary `from` to `to` with the mode `mode` (octal text, for example `"755"`), as [`fake_bin`] does.
pub fn copy_bin(from: &Path, to: &Path, mode: &str) {
    by_child("cat \"$1\" > \"$2\" && chmod \"$3\" \"$2\"", &[from.as_os_str(), to.as_os_str(), std::ffi::OsStr::new(mode)], b"");
}

/// Runs `/bin/sh -c script` with the arguments `args` and the input `input`, and checks that it passed.
///
/// A test writes each file that it runs in a child process, not in its own process. The other threads of the test
/// process start children all the time. A child started while this process holds the file open for a write keeps that
/// descriptor until its `exec`, and an `exec` of the file in that time fails with `ETXTBSY`. A probe saw 95 of 2000
/// such starts fail (fix round 2). The descriptor of a child writer is in no other process.
fn by_child(script: &str, args: &[&std::ffi::OsStr], input: &[u8]) {
    use std::io::Write as _;
    let mut child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .arg("sh")
        .args(args)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "/bin/sh -c {script}: {status}");
}

/// Makes each directory below `dir` writable again (0700), with no follow of a link: a seal locks a build (0555), and a
/// `TempDir` cannot remove the entries of a locked directory, so each test root with a build stayed in `/tmp`. Each
/// harness calls it in its `Drop`, before its `TempDir` goes. An error leaves the rest as it is (the drop of a test).
pub fn unlock_tree(dir: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return };
    if !meta.is_dir() {
        return;
    }
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            unlock_tree(&entry.path());
        }
    }
}

/// A new temporary directory of the test, mode 0700 and of the test's own group, below the canonical path of `parent`.
///
/// The router refuses a root below a symbolic link (`/tmp` of macOS is a link to `/private/tmp`), so the path has no
/// link. A new directory takes the group of its parent on macOS (`wheel` in `/private/tmp`), and on Linux below a
/// set-group-id directory; the helper refuses a top directory of 0711 of another group than its own, so the directory
/// gets the test's own group (each directory below it then has it), and its mode is set again with no set-group-id bit.
pub fn private_dir_in(parent: &Path) -> tempfile::TempDir {
    let parent = std::fs::canonicalize(parent).unwrap_or_else(|e| panic!("the canonical path of {}: {e}", parent.display()));
    let dir = ferrobase_testlog::private_tempdir_in_with_prefix(&parent, "router-");
    std::os::unix::fs::chown(dir.path(), None, Some(nix::unistd::getegid().as_raw()))
        .unwrap_or_else(|e| panic!("the own group of {}: {e}", dir.path().display()));
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
        .unwrap_or_else(|e| panic!("the mode 0700 of {}: {e}", dir.path().display()));
    dir
}

/// A new temporary directory of the test, mode 0700, below `/tmp`: a short path, so that each socket path of a shard
/// below it fits `sun_path` (103 bytes on macOS, where the temporary directory of the system is long). On macOS its
/// path starts with `/private/tmp` (see [`private_dir_in`]).
pub fn private_dir() -> tempfile::TempDir {
    private_dir_in(Path::new("/tmp"))
}

/// The smallest `router.toml`: the keys that have no default.
pub const MINIMAL: &str = r#"
[router]
baseDomain = "example.test"
ferrobaseBin = "/usr/local/bin/ferrobase"

[router.http]
bind = "127.0.0.1:0"
"#;

/// [`MINIMAL`] for a router that starts (`ferrobase-router serve`): its start reads the SHA-256 of `router.ferrobaseBin`
/// (ruling 8), so the binary is a file that exists (`/bin/sh`; the test starts no shard with it).
pub fn minimal_to_serve() -> String {
    MINIMAL.replace("/usr/local/bin/ferrobase", "/bin/sh")
}

/// A real `ferrobase shard` with its sockets in `dir` (0700), and its pid after the ready line.
pub async fn real_shard(dir: &Path) -> (tokio::process::Child, u32) {
    use tokio::io::AsyncBufReadExt as _;
    let socket = |name: &str| dir.join(name);
    let mut child = tokio::process::Command::new(ferrobase_bin())
        .arg("shard")
        .arg("--config-socket")
        .arg(socket("config.sock"))
        .arg("--http-socket")
        .arg(socket("http.sock"))
        .arg("--listen-socket")
        .arg(socket("listen.sock"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, stdout.read_line(&mut line)).await.expect("the ready line").unwrap();
    assert!(line.contains("\"ready\""), "{line}");
    let pid = child.id().unwrap();
    (child, pid)
}

/// Ends when the child `pid` of this process ended (D3): a `waitpid` on a thread, with [`HANG_GUARD`] as the failure
/// bound only. `ECHILD` is an end too: the orphan reaper of tokio reaped it first. Call it after the end of the runtime
/// that started the child, which must kill it.
///
/// [`HANG_GUARD`]: ferrobase_sync::test_support::HANG_GUARD
pub fn wait_child_gone(pid: u32) {
    let raw = nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap());
    let (sender, receiver) = std::sync::mpsc::channel();
    ferrobase_spawn::spawn_thread(move || {
        let _ = sender.send(nix::sys::wait::waitpid(raw, None));
    });
    let waited = receiver.recv_timeout(ferrobase_sync::test_support::HANG_GUARD).expect("the child ended");
    assert!(matches!(waited, Ok(_) | Err(nix::errno::Errno::ECHILD)), "the wait of {pid}: {waited:?}");
}

/// Asserts (Linux) that the process `pid` is dead or dying now: `/proc/<pid>` is gone, its state is `Z` or `X`, or a
/// SIGKILL is pending for it (bit 8, signal 9, of `SigPnd` or `ShdPnd`). Call it right after the step that must kill it:
/// a kill is synchronous, so no wait is needed.
#[cfg(target_os = "linux")]
pub fn assert_killed(pid: u32) {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else { return };
    let field = |name: &str| status.lines().find_map(|line| line.strip_prefix(name)).map_or_default(str::trim).to_string();
    let state = field("State:");
    let pending = |name: &str| u64::from_str_radix(&field(name), 16).is_ok_and(|mask| mask & (1 << 8) != 0);
    assert!(
        state.starts_with('Z') || state.starts_with('X') || pending("SigPnd:") || pending("ShdPnd:"),
        "the process {pid} lives with no SIGKILL: {status}"
    );
}

/// True when the process group `pid` has no process (`killpg` with no signal gives `ESRCH`).
pub fn group_gone(pid: u32) -> bool {
    let raw = nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap());
    nix::sys::signal::killpg(raw, None) == Err(nix::errno::Errno::ESRCH)
}

/// The env variable of an fd child ([`run_fd_child`]). The parent sets it on the `Command` of the child only.
pub const FD_CHILD_ENV: &str = "FERROBASE_ROUTER_FD_CHILD";

/// Runs the ignored test `name` of this binary as a child process (`--exact`, one thread) with [`FD_CHILD_ENV`], and
/// checks that it passed. A test of checklist 41 runs so: it proves that the router leaks none of its own descriptors,
/// so its child process first closes the descriptors that the test process inherited ([`fd_child_runtime`]), as a
/// clean launcher would not pass them (ruling R-6-D1b). That close in this process would close the descriptors of the
/// runtimes of the other tests.
///
/// A shell starts the child with fd 9 open on `/dev/null` with no close-on-exec, on every host: the close of the child
/// must take it, so the test fails when the close does not run.
pub async fn run_fd_child(name: &str) {
    let output = tokio::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"exec 9</dev/null; exec "$0" "$@""#)
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", name, "--ignored", "--nocapture", "--test-threads", "1"])
        .env(FD_CHILD_ENV, "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, output).await.expect("the fd child ended").unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{name}: {}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
    assert!(stdout.contains("1 passed"), "{name} ran: {stdout}");
}

/// In an fd child of [`run_fd_child`]: closes the descriptors that the test process inherited (one thread, before the
/// runtime; CI's runner passes in descriptors with no close-on-exec), so that the child stands in for a router that a
/// clean launcher started, then gives a runtime.
pub fn fd_child_runtime() -> tokio::runtime::Runtime {
    assert!(std::env::var_os(FD_CHILD_ENV).is_some(), "an fd child runs only as a child of run_fd_child");
    ferrobase_spawn::close_inherited_fds().unwrap();
    // Only 0, 1, 2 and the descriptor of this listing are open now (fd 9 of `run_fd_child` is gone).
    let dir = if cfg!(target_os = "linux") { "/proc/self/fd" } else { "/dev/fd" };
    let names: BTreeSet<String> =
        std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    let above: Vec<&String> = names.iter().filter(|name| !["0", "1", "2"].contains(&name.as_str())).collect();
    assert!(above.len() <= 1, "the descriptors after the close: {names:?}");
    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
}

/// The mode bits (`0o7777`) of `path`, with no follow of a link.
pub fn mode_of(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}
