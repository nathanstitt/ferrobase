//! The root directory of the router (plan 9-2, rulings 3, 26, 35 and 53): its layout, the mode and the owner of each
//! entry, and the length of its longest socket path.
//!
//! With no `shards.uidBase` ([`PrivMode::Direct`]) each directory is 0700 and each file 0600, of the router's uid, and
//! [`Root::check`] makes each missing directory below the root. With `shards.uidBase` ([`PrivMode::Helper`]) the root
//! helper makes the top of the tree as root at its start: `<root>`, `helper/` and `builds/` are 0711 of root, `control/` is 0700 of the
//! router's uid, and `orgs/`, `run/` and `shards/` are 0711 of the router's uid (others can pass, not list). The router
//! cannot write in `<root>` then, so it only checks these entries and makes only the directories below `control/`.
use std::{
    fs::{self, DirBuilder, Permissions},
    io,
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _},
    path::{Component, Path, PathBuf},
};

use crate::settings::PrivMode;

/// The longest socket path that the platform takes, in bytes: the size of `sun_path` less its NUL (104 on macOS and
/// the BSDs, 108 on Linux), as `ferrobase_auth::control::MAX_SOCKET_PATH`.
pub const MAX_SOCKET_PATH: usize = if cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)) {
    103
} else {
    107
};

/// The longest name of a shard: `shard-<12 lower hex>-<1 to 6 digits>` (ruling 38).
pub const MAX_SHARD_NAME: usize = "shard-".len() + 12 + 1 + 6;

/// The longest generation of a shard: a `u64` in decimal.
pub const MAX_GENERATION: usize = 20;

/// The bytes that the longest socket path adds to the root: `/run/<shard>/<generation>/config.sock` (ruling 3).
pub const LONGEST_SOCKET_SUFFIX: usize = "/run/".len() + MAX_SHARD_NAME + 1 + MAX_GENERATION + "/config.sock".len();

/// The longest root: its longest socket path must fit the platform.
pub const MAX_ROOT: usize = MAX_SOCKET_PATH - LONGEST_SOCKET_SUFFIX;

/// The user that owns an entry of the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holder {
    /// Root (uid 0): the entries that the root helper makes.
    Root,
    /// The router's uid.
    Router,
}

/// The kind of an entry of the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A directory.
    Dir,
    /// A regular file; `required`: the start fails when it is absent.
    File {
        /// True when the start fails when the file is absent.
        required: bool,
    },
}

/// One entry of the layout of the root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// The path below the root (`""` is the root itself).
    pub path: &'static str,
    /// A directory or a file.
    pub kind: EntryKind,
    /// The owner.
    pub holder: Holder,
    /// The mode bits (`0o7777`).
    pub mode: u32,
    /// True when [`Root::check`] makes the directory when it is absent.
    pub make: bool,
    /// True when the mode 0400 also passes (B8: an env source, whose core rule takes 0600 or 0400).
    pub read_only_ok: bool,
}

/// A directory of the router's uid that the router makes.
const fn router_dir(path: &'static str, mode: u32, make: bool) -> Entry {
    Entry { path, kind: EntryKind::Dir, holder: Holder::Router, mode, make, read_only_ok: false }
}

/// A file of the router's uid, mode 0600.
const fn router_file(path: &'static str, required: bool) -> Entry {
    Entry { path, kind: EntryKind::File { required }, holder: Holder::Router, mode: 0o600, make: false, read_only_ok: false }
}

/// An env source of the router's uid, mode 0600 or 0400 (the rule of the core's env file).
const fn env_file(path: &'static str) -> Entry {
    Entry { read_only_ok: true, ..router_file(path, false) }
}

/// A directory of root that the helper makes, mode 0711.
const fn root_dir(path: &'static str) -> Entry {
    Entry { path, kind: EntryKind::Dir, holder: Holder::Root, mode: 0o711, make: false, read_only_ok: false }
}

/// The layout of the root in `Direct` mode: each directory 0700 and each file 0600 of the router's uid.
const DIRECT: &[Entry] = &[
    // The root holds `router.toml`, so a missing root is a start error, not a new empty root.
    router_dir("", 0o700, false),
    router_dir("control", 0o700, true),
    router_dir("control/orgs", 0o700, true),
    router_dir("control/deploy", 0o700, true),
    // The spool of the MX front (9-3 ruling 22, checklist 28).
    router_dir("control/spool", 0o700, true),
    router_dir("orgs", 0o700, true),
    router_dir("builds", 0o700, true),
    router_dir("run", 0o700, true),
    router_dir("shards", 0o700, true),
    // The binaries of a rollout (plan 9-3, ruling 29): in `Direct` mode of the router's uid.
    router_dir("bin", 0o700, true),
    router_file("router.toml", true),
    env_file("operator.env"),
];

/// The layout of the root in `Helper` mode (rulings 3 and 35): the helper makes each entry of the top as root.
const HELPER: &[Entry] = &[
    root_dir(""),
    root_dir("helper"),
    root_dir("builds"),
    // The binaries of a rollout (plan 9-3, ruling 29): only root adds one; each child uid reads and runs them.
    Entry { mode: 0o755, ..root_dir("bin") },
    router_dir("control", 0o700, false),
    router_dir("control/orgs", 0o700, true),
    router_dir("control/deploy", 0o700, true),
    router_dir("control/spool", 0o700, true),
    router_dir("orgs", 0o711, false),
    router_dir("run", 0o711, false),
    router_dir("shards", 0o711, false),
    router_file("router.toml", true),
    env_file("operator.env"),
];

/// The layout of the root for the mode `mode`, the root first and each directory before its entries.
#[must_use]
pub fn layout(mode: PrivMode) -> &'static [Entry] {
    match mode {
        PrivMode::Direct => DIRECT,
        PrivMode::Helper => HELPER,
    }
}

/// The uids that [`Root::check`] compares the owners with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uids {
    /// The uid of root (0).
    pub root: u32,
    /// The router's uid.
    pub router: u32,
}

/// A start error of the root.
#[derive(Debug, thiserror::Error)]
pub enum RootError {
    /// The root is not an absolute path.
    #[error("the root {0} is not an absolute path")]
    NotAbsolute(PathBuf),
    /// The root is not in normal form: a trailing `/`, a `.`, a `..` or a double `/`.
    #[error("the root {0} is not in normal form: write it with no trailing /, no . or .. and no //")]
    NotNormal(PathBuf),
    /// The root is too long for the longest socket path (ruling 3).
    #[error(
        "the root {path} has {len} bytes; its longest socket path (<root>/run/<shard>/<generation>/config.sock) must fit {MAX_SOCKET_PATH} bytes, so the root can have at most {MAX_ROOT} bytes"
    )]
    TooLong {
        /// The root.
        path: PathBuf,
        /// Its length in bytes.
        len: usize,
    },
    /// An entry is a symbolic link.
    #[error("{0} is a symbolic link")]
    Link(PathBuf),
    /// A directory above the root is a symbolic link.
    #[error(
        "the root {root} is below the symbolic link {link}; the router refuses a symbolic link in the path of its root: give the path with no link"
    )]
    LinkAbove {
        /// The root.
        root: PathBuf,
        /// The first directory above the root that is a link.
        link: PathBuf,
    },
    /// An entry is not of its kind.
    #[error("{path} is not a {want}")]
    Kind {
        /// The entry.
        path: PathBuf,
        /// `directory` or `regular file`.
        want: &'static str,
    },
    /// A required entry is absent.
    #[error("{0} does not exist")]
    Missing(PathBuf),
    /// An entry has another owner.
    #[error("{path} belongs to the uid {found}, not to the uid {want}")]
    Owner {
        /// The entry.
        path: PathBuf,
        /// Its owner.
        found: u32,
        /// The owner of the layout.
        want: u32,
    },
    /// An entry has another mode.
    #[error("{path} has the mode {found:04o}; it must have the mode {want:04o}")]
    Mode {
        /// The entry.
        path: PathBuf,
        /// Its mode.
        found: u32,
        /// The mode of the layout.
        want: u32,
    },
    /// The system refused a read or a make.
    #[error("{path}: {source}")]
    Io {
        /// The entry.
        path: PathBuf,
        /// The error of the system.
        source: io::Error,
    },
}

/// The checked root directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    path: PathBuf,
}

impl Root {
    /// Checks the root `path` for the mode `mode` with the router's own uid: its length (ruling 3), and the kind, the
    /// owner and the mode of each entry of [`layout`]. A link is refused, also a directory above the root that is a link
    /// (`/tmp` of macOS is a link to `/private/tmp`). A missing directory that the router makes is
    /// made with its mode.
    ///
    /// # Errors
    ///
    /// The first [`RootError`].
    pub fn check(path: &Path, mode: PrivMode) -> Result<Root, RootError> {
        check_with(path, mode, Uids { root: 0, router: nix::unistd::geteuid().as_raw() })
    }

    /// [`Root::check`] with other uids: a test without root checks the layout of `Helper` mode with its own uid as root,
    /// and a wrong owner with another router uid.
    ///
    /// # Errors
    ///
    /// The first [`RootError`].
    #[cfg(feature = "test-support")]
    pub fn check_as(path: &Path, mode: PrivMode, uids: Uids) -> Result<Root, RootError> {
        check_with(path, mode, uids)
    }

    /// The path of the root.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The checks of [`Root::check`] with the uids `uids`.
fn check_with(path: &Path, mode: PrivMode, uids: Uids) -> Result<Root, RootError> {
    if !path.is_absolute() {
        return Err(RootError::NotAbsolute(path.to_path_buf()));
    }
    // `lstat` of `<link>/` or `<link>/.` follows the link, so the link check of the root holds only for a path in
    // normal form: the same bytes as its own rebuild from its components, and no `.` or `..`.
    let rebuilt: PathBuf = path.components().collect();
    let dots = path.components().any(|part| matches!(part, Component::CurDir | Component::ParentDir));
    if dots || rebuilt.as_os_str() != path.as_os_str() {
        return Err(RootError::NotNormal(path.to_path_buf()));
    }
    let len = path.as_os_str().len();
    if len > MAX_ROOT {
        return Err(RootError::TooLong { path: path.to_path_buf(), len });
    }
    // The store opens with no follow of a link in any part of its path, and gives only `CANTOPEN` for one; the start
    // names the link here.
    if let Some(link) = link_above(path).map_err(|source| RootError::Io { path: path.to_path_buf(), source })? {
        return Err(RootError::LinkAbove { root: path.to_path_buf(), link });
    }
    for entry in layout(mode) {
        let full = if entry.path.is_empty() { path.to_path_buf() } else { path.join(entry.path) };
        check_entry(&full, entry, uids)?;
    }
    Ok(Root { path: path.to_path_buf() })
}

/// The first directory above `path`, from the top, that is a symbolic link (`lstat`), or `None`. A missing directory
/// ends the walk with `None`: no directory below it exists, and the caller reports the missing path itself.
///
/// # Errors
///
/// The `lstat` of a directory fails with an error other than `NotFound`.
pub fn link_above(path: &Path) -> io::Result<Option<PathBuf>> {
    let mut above: Vec<&Path> = path.ancestors().skip(1).filter(|dir| !dir.as_os_str().is_empty()).collect();
    above.reverse();
    for dir in above {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(Some(dir.to_path_buf())),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// Checks one entry, and makes it first when it is a missing directory that the router makes.
fn check_entry(path: &Path, entry: &Entry, uids: Uids) -> Result<(), RootError> {
    let io_error = |source| RootError::Io { path: path.to_path_buf(), source };
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => match entry.kind {
            EntryKind::File { required: false } => return Ok(()),
            EntryKind::Dir if entry.make => {
                DirBuilder::new().mode(entry.mode).create(path).map_err(io_error)?;
                // The umask can take bits from the mode of the make; the mode is set again in full.
                fs::set_permissions(path, Permissions::from_mode(entry.mode)).map_err(io_error)?;
                fs::symlink_metadata(path).map_err(io_error)?
            }
            _ => return Err(RootError::Missing(path.to_path_buf())),
        },
        Err(error) => return Err(io_error(error)),
    };
    if meta.file_type().is_symlink() {
        return Err(RootError::Link(path.to_path_buf()));
    }
    match entry.kind {
        EntryKind::Dir if !meta.is_dir() => return Err(RootError::Kind { path: path.to_path_buf(), want: "directory" }),
        EntryKind::File { .. } if !meta.is_file() => return Err(RootError::Kind { path: path.to_path_buf(), want: "regular file" }),
        _ => {}
    }
    let want = match entry.holder {
        Holder::Root => uids.root,
        Holder::Router => uids.router,
    };
    if meta.uid() != want {
        return Err(RootError::Owner { path: path.to_path_buf(), found: meta.uid(), want });
    }
    let found = meta.mode() & 0o7777;
    if found != entry.mode && !(entry.read_only_ok && found == 0o400) {
        return Err(RootError::Mode { path: path.to_path_buf(), found, want: entry.mode });
    }
    Ok(())
}
