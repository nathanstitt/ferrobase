//! The rules that each walk of an app directory shares: the directories that no walk enters, and the tag of a
//! cache directory that Ferrobase makes.
use std::path::Path;

/// The directory of an app that Ferrobase owns (the seed snapshots of plan 4d: `.ferrobase/cache/seed`). It holds
/// no source.
pub const FERROBASE_DIR: &str = ".ferrobase";

/// The names of the directories that no walk of an app enters, at any depth below a root: the packages that the
/// package manager installs, the repository of git, and [`FERROBASE_DIR`]. A root itself is never skipped. The
/// watcher of dev, the classification of a change, the class scan of Tailwind, and the fingerprint of the app tree
/// (`fingerprint.rs`, `app_tree`) use this one list.
pub const NEVER_WALKED: [&str; 3] = ["node_modules", ".git", FERROBASE_DIR];

/// Whether `name` is one of [`NEVER_WALKED`].
pub fn is_never_walked(name: &std::ffi::OsStr) -> bool {
    NEVER_WALKED.iter().any(|never| name == *never)
}

/// Puts a cache directory tag (<https://bford.info/cachedir/>) in `dir`, when it has none, so that no scan of a
/// build reads it.
///
/// # Errors
///
/// The tag file cannot be written.
pub fn tag_cache_dir(dir: &Path) -> std::io::Result<()> {
    crate::react_compiler::cache::write_tag(dir)
}

/// Whether the walk error `error` is a file or directory below the root that went after its parent was listed
/// (another process removed it). The walk skips it; each other error stops the walk.
pub(crate) fn went_during_walk(error: &walkdir::Error) -> bool {
    error.depth() > 0 && error.io_error().is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
}
