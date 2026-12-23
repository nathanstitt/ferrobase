//! The pure checks of the root helper (plan 9-2, rulings 35-38): names, values, paths, peers, the start checks of the
//! helper and the compare of a `Hello`. Each check is a function with no socket and no file, so a test calls it with its
//! own values; the start checks read the system through a [`HelperSystem`].
use std::{
    io,
    path::{Component, Path, PathBuf},
};

use crate::keys::{KEYS, Place};

/// The longest value of a `set` key or of an env variable of a child, in bytes (ruling 38).
pub const MAX_VALUE: usize = 4096;

/// The longest Sentry DSN of a shard, in bytes (ruling 38).
pub const MAX_DSN: usize = 1024;

/// The longest package spec, in bytes (ruling 38).
pub const MAX_SPEC: usize = 512;

/// The most env variables of a package form (ruling 38).
pub const MAX_ENV_NAMES: usize = 32;

/// The longest part of an env name after `FERROBASE_` (ruling 38).
pub const MAX_ENV_TAIL: usize = 64;

/// The prefix of each env name of a package form.
pub const ENV_PREFIX: &str = "FERROBASE_";

/// The master key of the core: never in the env of a child (ruling 11).
pub const SECRET_KEY_ENV: &str = "FERROBASE_SECRET_KEY";

/// The keys of the shard form that are not of a family (ruling 16).
const SHARD_KEYS: &[&str] = &["log.sentry.environment", "log.sentry.sampleRate"];

/// The families of the keys of the shard form (ruling 16).
const SHARD_FAMILIES: &[&str] = &["shard.", "convert."];

/// The controllers that `cgroup.subtree_control` of the cgroup root must hold (ruling 17).
pub const CGROUP_CONTROLLERS: [&str; 3] = ["memory", "pids", "cpu"];

/// True when `text` is a slug: the org name rule of the shard (ruling 24).
#[must_use]
pub fn is_slug(text: &str) -> bool {
    ferrobase_shard_protocol::is_org_name(text)
}

/// True when `text` is a shard name: `shard-<12 lower hex>-<1 to 6 digits>` (ruling 38).
#[must_use]
pub fn is_shard_name(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("shard-") else { return false };
    let Some((hex, digits)) = rest.split_once('-') else { return false };
    let hex_ok = hex.len() == 12 && hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    let digits_ok = (1..=6).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit());
    hex_ok && digits_ok
}

/// The number of the text `text` in its one decimal form (no sign, no leading zero), or `None`.
fn canonical<T: std::str::FromStr + ToString>(text: &str) -> Option<T> {
    let number: T = text.parse().ok()?;
    (number.to_string() == text).then_some(number)
}

/// The generation of a shard in the text `text`: a `u64` in its one decimal form (a pid file name, ruling 45).
#[must_use]
pub fn parse_generation(text: &str) -> Option<u64> {
    canonical(text)
}

/// A build number in the text `text`: a `u32` in its one decimal form (`tmp-<n>`).
#[must_use]
pub fn parse_number(text: &str) -> Option<u32> {
    canonical(text)
}

/// True when the helper takes a connection of the peer uid `peer`: only the router's uid (ruling 36). Root and each
/// uid of the range are refused.
#[must_use]
pub fn helper_peer_ok(peer: u32, router_uid: u32) -> bool {
    peer == router_uid
}

/// True when the router takes a helper of the peer uid `peer`: only root (ruling 36).
#[must_use]
pub fn router_peer_ok(peer: u32) -> bool {
    peer == 0
}

/// True when `value` can be a value of `set` or of the env of a child: no NUL, no line end, at most [`MAX_VALUE`]
/// bytes (ruling 38).
#[must_use]
pub fn value_ok(value: &str) -> bool {
    value.len() <= MAX_VALUE && !value.contains(['\0', '\n', '\r'])
}

/// True when `key` can be a key of `set` of a form: a key of the core that is not of place `Secret`; for the shard form
/// also a key of ruling 16 (`shard.*`, `convert.*`, `log.sentry.environment`, `log.sentry.sampleRate`).
#[must_use]
pub fn set_key_ok(key: &str, shard_form: bool) -> bool {
    let of_core = KEYS.get(key).is_some_and(|found| found.place != Place::Secret);
    let of_shard = SHARD_KEYS.contains(&key) || SHARD_FAMILIES.iter().any(|family| key.starts_with(family));
    of_core && (!shard_form || of_shard)
}

/// True when `path` is absolute, UTF-8, has no `..` component and is not `root` or below it (ruling 38).
#[must_use]
pub fn outside_root(path: &Path, root: &Path) -> bool {
    path.is_absolute() && path.to_str().is_some() && !path.components().any(|part| part == Component::ParentDir) && !path.starts_with(root)
}

/// True when `spec` is a package spec that the helper passes on: 1 to [`MAX_SPEC`] bytes, no NUL and no control
/// character, not first a `-`; a spec that starts with `/` or `.` is a path, which must be absolute and outside `root`
/// (ruling 38).
#[must_use]
pub fn spec_ok(spec: &str, root: &Path) -> bool {
    if spec.is_empty() || spec.len() > MAX_SPEC || spec.starts_with('-') || spec.chars().any(char::is_control) {
        return false;
    }
    if spec.starts_with('/') || spec.starts_with('.') {
        return outside_root(Path::new(spec), root);
    }
    true
}

/// True when `grant` is `<package>:<capability>`, both parts not empty, of `[a-z0-9._@/-]` and with no leading `-`
/// (ruling 38; security review, item 7).
#[must_use]
pub fn grant_ok(grant: &str) -> bool {
    let part_ok = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._@/-".contains(&byte))
    };
    grant.split_once(':').is_some_and(|(package, capability)| part_ok(package) && part_ok(capability))
}

/// True when `name` is an env name of a package form: `FERROBASE_[A-Z0-9_]{1,64}`, not `FERROBASE_SECRET_KEY`
/// (ruling 38).
#[must_use]
pub fn env_name_ok(name: &str) -> bool {
    let Some(tail) = name.strip_prefix(ENV_PREFIX) else { return false };
    let tail_ok = (1..=MAX_ENV_TAIL).contains(&tail.len())
        && tail.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
    tail_ok && name != SECRET_KEY_ENV
}

/// True when `dsn` is a Sentry DSN of a shard: an `https://` text of at most [`MAX_DSN`] bytes with no space or control
/// character (ruling 38).
#[must_use]
pub fn dsn_ok(dsn: &str) -> bool {
    dsn.starts_with("https://") && dsn.len() <= MAX_DSN && !dsn.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The flags of `ferrobase-router helper` (ruling 35): the only settings of the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperFlags {
    /// `--root`.
    pub root: PathBuf,
    /// `--router-uid`.
    pub router_uid: u32,
    /// `--router-gid`.
    pub router_gid: u32,
    /// `--uid-base`.
    pub uid_base: u32,
    /// `--uid-range`.
    pub uid_range: u32,
    /// `--ferrobase-bin`.
    pub ferrobase_bin: PathBuf,
    /// `--cgroup-root`.
    pub cgroup_root: Option<PathBuf>,
}

/// The kind of a file of [`FileFacts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A directory.
    Dir,
    /// A regular file.
    File,
    /// A symbolic link.
    Link,
    /// Another kind.
    Other,
}

/// The owner, the mode and the kind of a file, with no follow of a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFacts {
    /// The owner.
    pub uid: u32,
    /// The mode bits (`0o7777`).
    pub mode: u32,
    /// The kind.
    pub kind: FileKind,
}

/// The answers of the system that the start checks of the helper read. [`HostHelperSystem`] asks the real system; a
/// test gives its own answers.
pub trait HelperSystem {
    /// The effective uid of the process.
    fn euid(&self) -> u32;
    /// True on Linux.
    fn is_linux(&self) -> bool;
    /// True when `uid` has a passwd entry.
    ///
    /// # Errors
    ///
    /// The error of the lookup.
    fn has_passwd_entry(&self, uid: u32) -> io::Result<bool>;
    /// The text of `/proc/sys/fs/protected_hardlinks`.
    ///
    /// # Errors
    ///
    /// The error of the read.
    fn protected_hardlinks(&self) -> io::Result<String>;
    /// The facts of `path` with no follow of a link, or `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// The error of the read.
    fn facts(&self, path: &Path) -> io::Result<Option<FileFacts>>;
    /// The text of the file `path` (`cgroup.subtree_control`).
    ///
    /// # Errors
    ///
    /// The error of the read.
    fn read_text(&self, path: &Path) -> io::Result<String>;
    /// The listed members of the group `gid`, or `None` when the group has no entry.
    ///
    /// # Errors
    ///
    /// The error of the lookup.
    fn group_members(&self, gid: u32) -> io::Result<Option<Vec<String>>>;
    /// True when the file system of `path` is mounted with `noexec`: no program on it can start.
    ///
    /// # Errors
    ///
    /// The error of the read of the mount flags.
    fn no_exec(&self, path: &Path) -> io::Result<bool>;
}

/// The real system.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostHelperSystem;

impl HelperSystem for HostHelperSystem {
    fn euid(&self) -> u32 {
        nix::unistd::geteuid().as_raw()
    }

    fn is_linux(&self) -> bool {
        cfg!(target_os = "linux")
    }

    fn has_passwd_entry(&self, uid: u32) -> io::Result<bool> {
        nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid)).map(|user| user.is_some()).map_err(io::Error::from)
    }

    fn protected_hardlinks(&self) -> io::Result<String> {
        std::fs::read_to_string("/proc/sys/fs/protected_hardlinks")
    }

    fn facts(&self, path: &Path) -> io::Result<Option<FileFacts>> {
        use std::os::unix::fs::MetadataExt as _;
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let file_type = meta.file_type();
        let kind = if file_type.is_symlink() {
            FileKind::Link
        } else if file_type.is_dir() {
            FileKind::Dir
        } else if file_type.is_file() {
            FileKind::File
        } else {
            FileKind::Other
        };
        Ok(Some(FileFacts { uid: meta.uid(), mode: meta.mode() & 0o7777, kind }))
    }

    fn read_text(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn group_members(&self, gid: u32) -> io::Result<Option<Vec<String>>> {
        nix::unistd::Group::from_gid(nix::unistd::Gid::from_raw(gid)).map(|group| group.map(|group| group.mem)).map_err(io::Error::from)
    }

    fn no_exec(&self, path: &Path) -> io::Result<bool> {
        #[cfg(target_os = "linux")]
        {
            let flags = nix::sys::statvfs::statvfs(path).map_err(io::Error::from)?.flags();
            Ok(flags.contains(nix::sys::statvfs::FsFlags::ST_NOEXEC))
        }
        #[cfg(not(target_os = "linux"))]
        {
            // The helper runs on Linux only (the first start check).
            let _ = path;
            Ok(false)
        }
    }
}

/// A failed start check of the helper: the text names the check.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the helper does not start: {0}")]
pub struct StartError(pub String);

/// The last uid of a range of `count` uids from `base`, when it is below the largest uid (`u32::MAX` is -1 for `chown`:
/// "do not change").
#[must_use]
pub fn range_last(base: u32, count: u32) -> Option<u32> {
    count.checked_sub(1).and_then(|span| base.checked_add(span)).filter(|last| *last < u32::MAX)
}

/// The start checks of the helper (ruling 35), with the answers of `system`: Linux; euid 0; `--router-uid` and
/// `--router-gid` are not 0; `--uid-base` is above 0 and the range stops below the largest uid; the range holds neither
/// `--router-uid` nor `--router-gid`; no uid of the range has a passwd entry; `fs.protected_hardlinks` is 1; `<root>`
/// is a directory of root with the mode 0711 (or is absent, and its parent is a directory of root with no write bit for
/// group or others); `--ferrobase-bin` is an absolute path to a regular file of root with no write bit for group or
/// others, and so is each parent directory, on a mount with no `noexec`; `--cgroup-root` is given (ruling R-3b-1: without a cgroup a process can
/// leave its process group with `setsid` and keep the uid of a slot that is given again) and is an absolute directory
/// whose `cgroup.subtree_control` holds `memory pids cpu`; the group `--router-gid` lists no member.
///
/// # Errors
///
/// The first [`StartError`].
pub fn start_checks(flags: &HelperFlags, system: &dyn HelperSystem) -> Result<(), StartError> {
    let fail = |text: String| Err(StartError(text));
    if !system.is_linux() {
        return fail("the helper runs on Linux only".to_string());
    }
    if system.euid() != 0 {
        return fail("the helper runs as root".to_string());
    }
    if flags.router_uid == 0 {
        return fail("--router-uid is 0".to_string());
    }
    if flags.router_gid == 0 {
        return fail("--router-gid is 0".to_string());
    }
    if flags.uid_base == 0 {
        return fail("--uid-base is 0: the range must not hold uid 0".to_string());
    }
    if flags.uid_range > crate::uids::MAX_UID_RANGE {
        return fail(format!("--uid-range {} is more than {} uids", flags.uid_range, crate::uids::MAX_UID_RANGE));
    }
    let Some(last) = range_last(flags.uid_base, flags.uid_range) else {
        return fail(format!("the range of {} uids from {} is empty or reaches the largest uid", flags.uid_range, flags.uid_base));
    };
    let range = flags.uid_base..=last;
    if range.contains(&flags.router_uid) {
        return fail(format!("the range {}..={last} holds --router-uid {}", flags.uid_base, flags.router_uid));
    }
    if range.contains(&flags.router_gid) {
        return fail(format!("the range {}..={last} holds --router-gid {}", flags.uid_base, flags.router_gid));
    }
    for uid in range {
        match system.has_passwd_entry(uid) {
            Ok(false) => {}
            Ok(true) => return fail(format!("the uid {uid} of the range has a passwd entry")),
            Err(error) => return fail(format!("the passwd lookup of the uid {uid} failed: {error}")),
        }
    }
    match system.protected_hardlinks() {
        Ok(text) if text.trim() == "1" => {}
        Ok(text) => return fail(format!("fs.protected_hardlinks is {}, not 1", text.trim())),
        Err(error) => return fail(format!("cannot read fs.protected_hardlinks: {error}")),
    }
    check_root(&flags.root, system)?;
    check_binary(&flags.ferrobase_bin, system)?;
    let Some(cgroup) = &flags.cgroup_root else {
        return fail("--cgroup-root is required: the helper ends each process of a child through its cgroup".to_string());
    };
    check_cgroup(cgroup, system)?;
    match system.group_members(flags.router_gid) {
        Ok(Some(members)) if !members.is_empty() => {
            fail(format!("the group --router-gid {} lists members ({}); it must hold no other user", flags.router_gid, members.join(", ")))
        }
        Ok(_) => Ok(()),
        Err(error) => fail(format!("the lookup of the group {} failed: {error}", flags.router_gid)),
    }
}

/// The facts of `path`, with the error of the read as a [`StartError`].
fn facts_of(path: &Path, system: &dyn HelperSystem) -> Result<Option<FileFacts>, StartError> {
    system.facts(path).map_err(|error| StartError(format!("cannot read {}: {error}", path.display())))
}

/// `path` is a directory or a file of root (as `kind`) with no write bit for group or others.
fn of_root(path: &Path, facts: Option<FileFacts>, kind: FileKind) -> Result<(), StartError> {
    let Some(facts) = facts else { return Err(StartError(format!("{} does not exist", path.display()))) };
    if facts.kind != kind {
        return Err(StartError(format!(
            "{} is not a {}",
            path.display(),
            if kind == FileKind::Dir { "directory" } else { "regular file" }
        )));
    }
    if facts.uid != 0 {
        return Err(StartError(format!("{} belongs to the uid {}, not to root", path.display(), facts.uid)));
    }
    if facts.mode & 0o022 != 0 {
        return Err(StartError(format!("{} has the mode {:04o}: group or others can write it", path.display(), facts.mode)));
    }
    Ok(())
}

/// The root: absolute; a directory of root with the mode 0711, or absent. Each parent directory is of root, and group
/// and others cannot write it, also when the root exists (security review, item 5): else another user could put
/// another directory in place of the root.
fn check_root(root: &Path, system: &dyn HelperSystem) -> Result<(), StartError> {
    if !root.is_absolute() || root.components().any(|part| matches!(part, Component::CurDir | Component::ParentDir)) {
        return Err(StartError(format!("--root {} is not an absolute path in normal form", root.display())));
    }
    if root.parent().is_none() {
        return Err(StartError("--root has no parent".to_string()));
    }
    for parent in root.ancestors().skip(1) {
        of_root(parent, facts_of(parent, system)?, FileKind::Dir)?;
    }
    if let Some(facts) = facts_of(root, system)? {
        of_root(root, Some(facts), FileKind::Dir)?;
        if facts.mode != 0o711 {
            return Err(StartError(format!("{} has the mode {:04o}; it must have the mode 0711", root.display(), facts.mode)));
        }
    }
    Ok(())
}

/// The binary: an absolute path to a regular file of root that group and others cannot write, and each parent
/// directory too.
fn check_binary(binary: &Path, system: &dyn HelperSystem) -> Result<(), StartError> {
    if !binary.is_absolute() || binary.components().any(|part| matches!(part, Component::CurDir | Component::ParentDir)) {
        return Err(StartError(format!("--ferrobase-bin {} is not an absolute path in normal form", binary.display())));
    }
    of_root(binary, facts_of(binary, system)?, FileKind::File)?;
    for parent in binary.ancestors().skip(1) {
        of_root(parent, facts_of(parent, system)?, FileKind::Dir)?;
    }
    // A binary on a `noexec` mount passes each check above, and then each spawn fails with `io`.
    match system.no_exec(binary) {
        Ok(false) => Ok(()),
        Ok(true) => Err(StartError(format!("--ferrobase-bin {} is on a mount with noexec: no child can start", binary.display()))),
        Err(error) => Err(StartError(format!("cannot read the mount flags of {}: {error}", binary.display()))),
    }
}

/// The facts of an existing directory of the top of the root that the start compares (A6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopDir {
    /// The owner.
    pub uid: u32,
    /// The group.
    pub gid: u32,
    /// The mode bits (`0o7777`).
    pub mode: u32,
}

/// A6: true when the existing directory `found` has the owner and the mode of `want`, and also its group when the mode
/// gives the group an access (else the members of another group could pass it).
#[must_use]
pub fn top_dir_ok(found: TopDir, want: TopDir) -> bool {
    found.uid == want.uid && found.mode == want.mode && (want.mode & 0o070 == 0 || found.gid == want.gid)
}

/// The cgroup root: an absolute directory whose `cgroup.subtree_control` holds `memory pids cpu`.
fn check_cgroup(cgroup: &Path, system: &dyn HelperSystem) -> Result<(), StartError> {
    if !cgroup.is_absolute() {
        return Err(StartError(format!("--cgroup-root {} is not absolute", cgroup.display())));
    }
    match facts_of(cgroup, system)? {
        // A5: the rule of the root: a directory of root that group and others cannot write, so that no other user can
        // put a child cgroup with other limits in place of one of the helper's.
        Some(facts) if facts.kind == FileKind::Dir => of_root(cgroup, Some(facts), FileKind::Dir)?,
        _ => return Err(StartError(format!("--cgroup-root {} is not a directory", cgroup.display()))),
    }
    let control = cgroup.join("cgroup.subtree_control");
    let text = system.read_text(&control).map_err(|error| StartError(format!("cannot read {}: {error}", control.display())))?;
    let words: Vec<&str> = text.split_whitespace().collect();
    match CGROUP_CONTROLLERS.iter().find(|wanted| !words.contains(wanted)) {
        Some(missing) => Err(StartError(format!("{} does not hold {missing} (it must hold memory pids cpu)", control.display()))),
        None => Ok(()),
    }
}

/// The six values that the router compares in the answer of `Hello` (rulings 37 and 42).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloFields {
    /// `uidBase`.
    pub uid_base: u32,
    /// `uidRange`.
    pub uid_range: u32,
    /// `routerUid`.
    pub router_uid: u32,
    /// `routerGid`.
    pub router_gid: u32,
    /// `binarySha256`: the lower hex SHA-256 of the `ferrobase` binary.
    pub binary_sha256: String,
    /// `cgroupRoot`.
    pub cgroup_root: Option<String>,
}

/// The name of the first of the six fields of a `Hello` answer `got` that differs from the router's own value in
/// `want`, or `None` when all six are equal (ruling 37).
#[must_use]
pub fn hello_mismatch(want: &HelloFields, got: &HelloFields) -> Option<&'static str> {
    if want.uid_base != got.uid_base {
        Some("uidBase")
    } else if want.uid_range != got.uid_range {
        Some("uidRange")
    } else if want.router_uid != got.router_uid {
        Some("routerUid")
    } else if want.router_gid != got.router_gid {
        Some("routerGid")
    } else if want.binary_sha256 != got.binary_sha256 {
        Some("binarySha256")
    } else if want.cgroup_root != got.cgroup_root {
        Some("cgroupRoot")
    } else {
        None
    }
}
