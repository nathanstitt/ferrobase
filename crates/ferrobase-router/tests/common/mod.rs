//! The helpers that the test files of the router share.
use std::{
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
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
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

/// A new temporary directory of the test, mode 0700, below `parent`.
pub fn private_dir_in(parent: &Path) -> tempfile::TempDir {
    tempfile::Builder::new().prefix("router-").permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in(parent).unwrap()
}

/// A new temporary directory of the test, mode 0700, below `/tmp`: a short path, so that each socket path of a shard
/// below it fits `sun_path` (103 bytes on macOS, where the temporary directory of the system is long).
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

/// The mode bits (`0o7777`) of `path`, with no follow of a link.
pub fn mode_of(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}
