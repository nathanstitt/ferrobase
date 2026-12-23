//! The binaries of the root tests (`tests/root_uid.rs`). The start checks of the helper need a binary whose path is of
//! root with no write bit for group or others, on a mount that permits exec, so each root test runs a copy of the
//! workspace's `ferrobase` (873 MB in a debug build) and of the test binary. A copy for each test filled the 2.5 GB
//! that was free on `/var/lib` of brokkr, so the tests share one copy of each binary:
//!
//! - The copies are in the directory [`SHARED_DIR`] below the base that [`choose_base`] takes.
//! - The name of a copy is the SHA-256 of the binary and its file name. A copy is used again when it exists with that
//!   hash and the mode 0755.
//! - A new copy is written to a temp file and renamed into place, while the test holds an `flock` of [`LOCK`] in the
//!   directory. This needs no state in the test process: the lock and the names are files.
//! - The copies stay between runs, so a run with the same build copies nothing. A new copy removes each older copy of
//!   the same file name.
use std::{
    io::Read as _,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use sha2::{Digest as _, Sha256};

/// The bases that [`exec_base`] checks, in this order. `/run` is `noexec` on many hosts (brokkr).
pub const BASES: [&str; 5] = ["/run", "/srv", "/var/lib", "/opt", "/usr/local/lib"];

/// The directory of the shared copies below the base.
pub const SHARED_DIR: &str = "ferrobase-router-root-bins";

/// The lock file of the shared directory.
pub const LOCK: &str = ".lock";

/// The facts of a base that [`choose_base`] compares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseFacts {
    /// The path.
    pub path: PathBuf,
    /// True when the path and each parent are directories of root with no write bit for group or others.
    pub of_root: bool,
    /// True when its mount is `noexec`, or the error of the read of the mount flags.
    pub no_exec: Result<bool, String>,
    /// The bytes that a write may use (`f_bavail` times the fragment size).
    pub free: u64,
}

/// The first base of `facts` that is of root, permits exec and has `needed` free bytes.
///
/// # Errors
///
/// One message that names `needed` and the facts of each base, when no base fits.
pub fn choose_base(facts: &[BaseFacts], needed: u64) -> Result<PathBuf, String> {
    let fits = |base: &&BaseFacts| base.of_root && base.no_exec == Ok(false) && base.free >= needed;
    match facts.iter().find(fits) {
        Some(base) => Ok(base.path.clone()),
        None => Err(format!("no base for the binaries of the root tests has {needed} free bytes, is of root and permits exec: {facts:?}")),
    }
}

/// The facts of the base `path` on this host.
pub fn host_facts(path: &Path) -> BaseFacts {
    use ferrobase_router::helper::checks::{HelperSystem as _, HostHelperSystem};
    let of_root =
        |dir: &Path| std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o022 == 0);
    // The root tests run on Linux only, where both counts are `u64`.
    #[cfg(target_os = "linux")]
    let free = nix::sys::statvfs::statvfs(path).map_or(0, |facts| facts.blocks_available().saturating_mul(facts.fragment_size()));
    #[cfg(not(target_os = "linux"))]
    let free = 0;
    BaseFacts {
        path: path.to_path_buf(),
        of_root: path.ancestors().all(of_root),
        no_exec: HostHelperSystem.no_exec(path).map_err(|error| error.to_string()),
        free,
    }
}

/// The base for the binaries of the root tests: the first of [`BASES`] that fits `needed` bytes.
///
/// # Panics
///
/// With the message of [`choose_base`], when no base fits.
pub fn exec_base(needed: u64) -> PathBuf {
    let facts: Vec<BaseFacts> = BASES.iter().map(|base| host_facts(Path::new(base))).collect();
    choose_base(&facts, needed).unwrap_or_else(|message| panic!("{message}"))
}

/// The lower hex SHA-256 of the file `path`.
fn sha256_of(path: &Path) -> String {
    let mut file = std::fs::File::open(path).unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 1 << 20];
    loop {
        let count = file.read(&mut chunk).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        if count == 0 {
            break;
        }
        hasher.update(&chunk[..count]);
    }
    hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The shared copy of the binary `from` in the directory `dir` (made with the mode 0755 when absent): the path of a
/// copy with the mode 0755 whose name is the SHA-256 of `from` and `file_name` (a fixed name: the file name of the test
/// binary changes with each build). An existing copy with that hash and mode is used again; else the copy is written to
/// a temp file and renamed into place. Each step runs under an `flock` of [`LOCK`]. A new copy removes each other copy
/// of the same `file_name`.
pub fn shared_copy(from: &Path, dir: &Path, file_name: &str) -> PathBuf {
    match std::fs::create_dir(dir) {
        Ok(()) => std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap(),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => panic!("make {}: {error}", dir.display()),
    }
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK)).unwrap();
    let _held = nix::fcntl::Flock::lock(lock, nix::fcntl::FlockArg::LockExclusive)
        .unwrap_or_else(|(_, error)| panic!("lock {}: {error}", dir.join(LOCK).display()));
    let hash = sha256_of(from);
    let name = format!("{hash}-{file_name}");
    let target = dir.join(&name);
    let reusable =
        std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o7777 == 0o755) && sha256_of(&target) == hash;
    if reusable {
        return target;
    }
    let temp = dir.join(format!(".tmp-{}-{name}", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    super::copy_bin(from, &temp, "755");
    std::fs::rename(&temp, &target).unwrap();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let other = entry.file_name().to_string_lossy().into_owned();
        let same_file = other.len() == hash.len() + 1 + file_name.len() && other.ends_with(&format!("-{file_name}"));
        if same_file && other != name && !other.starts_with('.') {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    target
}

/// The base: the first base that fits is taken; a base that is not of root, that is `noexec` or whose read of the
/// mount flags failed, or that has too few free bytes, is passed over. The twin: no base fits, and
/// the message names the bytes and each base.
#[test]
fn the_base_is_of_root_permits_exec_and_has_room() {
    let base = |path: &str, of_root, no_exec: Result<bool, String>, free| BaseFacts { path: path.into(), of_root, no_exec, free };
    let facts = vec![
        base("/run", true, Ok(true), 1 << 40),
        base("/srv", false, Ok(false), 1 << 40),
        base("/var/lib", true, Ok(false), 2_000),
        base("/opt", true, Err("no statvfs".into()), 1 << 40),
        base("/usr/local/lib", true, Ok(false), 5_000),
    ];
    assert_eq!(choose_base(&facts, 3_000), Ok(PathBuf::from("/usr/local/lib")));
    assert_eq!(choose_base(&facts, 2_000), Ok(PathBuf::from("/var/lib")), "exactly enough room fits");
    let error = choose_base(&facts, 6_000).expect_err("no base fits");
    assert!(error.contains("6000 free bytes"), "{error}");
    for path in BASES {
        assert!(error.contains(path), "{path}: {error}");
    }
}

/// The shared copy: a second call uses the copy again (the same inode: no new write); a copy that changed is written
/// again; a new binary gets a new copy, and the old copy of the same file name goes. A copy of another file name stays.
#[test]
fn a_shared_copy_is_used_again_and_replaced_when_the_binary_changes() {
    let parent = super::private_dir();
    let source = parent.path().join("src");
    std::fs::create_dir(&source).unwrap();
    let from = source.join("tool");
    std::fs::write(&from, "#!/bin/sh\necho one\n").unwrap();
    let other = source.join("other");
    std::fs::write(&other, "#!/bin/sh\necho other\n").unwrap();
    let dir = parent.path().join(SHARED_DIR);

    let first = shared_copy(&from, &dir, "tool");
    assert_eq!(std::fs::read(&first).unwrap(), std::fs::read(&from).unwrap());
    assert_eq!(std::fs::metadata(&first).unwrap().mode() & 0o7777, 0o755);
    let other_copy = shared_copy(&other, &dir, "other");
    let inode = std::fs::metadata(&first).unwrap().ino();
    let again = shared_copy(&from, &dir, "tool");
    assert_eq!(again, first);
    assert_eq!(std::fs::metadata(&again).unwrap().ino(), inode, "the copy is used again, not written again");

    // A copy that changed in place is written again.
    std::fs::write(&first, "changed").unwrap();
    std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mended = shared_copy(&from, &dir, "tool");
    assert_eq!(std::fs::read(&mended).unwrap(), std::fs::read(&from).unwrap());

    std::fs::write(&from, "#!/bin/sh\necho two\n").unwrap();
    let second = shared_copy(&from, &dir, "tool");
    assert_ne!(second, first);
    assert!(!first.exists(), "the old copy of the same file name goes");
    assert!(other_copy.exists(), "the copy of another file name stays");
}
