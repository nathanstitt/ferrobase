//! The HEAD commit of a git repository, read from the files of its `.git` (no `git` program, no git crate, no env).
//! The reader reads only `HEAD`, a `.git` file, `commondir`, one validated ref name joined to the git dir or the
//! common dir, and `packed-refs`. The last part of each path must not be a link; a link in a directory part (for
//! example `.git/refs`) is followed, so a file outside the git dir can be read. Its output is 40 or 64 lower-case hex
//! characters or `None`: no other content of a file leaves it. Each failure is `None`, with no log line.
use std::fs::File;
use std::io::{BufRead as _, BufReader, ErrorKind, Read as _};
use std::path::{Path, PathBuf};

use super::{GIT_SMALL_CAP, PACKED_REFS_CAP, is_commit_hex};

/// The most bytes of one line of `packed-refs`, with its line end.
const PACKED_LINE_CAP: u64 = 4 * 1024;

/// The most bytes of a ref name.
const REF_NAME_CAP: usize = 1024;

/// The HEAD commit of the git repository that holds `dir` (its canonical path, so a link to a directory of another
/// repository gives that repository's HEAD). `None` when no repository holds it, or when a file of the repository
/// cannot be read by the rules of this module.
pub fn git_head(dir: &Path) -> Option<String> {
    let start = dir.canonicalize().ok()?;
    let git_dir = find_git_dir(&start)?;
    let commondir = git_dir.join("commondir");
    let common = if exists(&commondir)? { git_dir.join(read_capped(&commondir, GIT_SMALL_CAP)?) } else { git_dir.clone() };
    let head = read_capped(&git_dir.join("HEAD"), GIT_SMALL_CAP)?;
    if is_commit_hex(&head) {
        return Some(head);
    }
    let name = head.strip_prefix("ref: ")?;
    if !ref_name_ok(name) {
        return None;
    }
    for base in [&git_dir, &common] {
        let path = join_ref(base, name);
        if exists(&path)? {
            // One ref hop only: a loose ref that is itself `ref: …` is not followed.
            return read_capped(&path, GIT_SMALL_CAP).filter(|text| is_commit_hex(text));
        }
    }
    packed_ref(&common.join("packed-refs"), name)
}

/// The git dir of the nearest ancestor of `start` (itself first) that has a `.git`: the directory itself, or the path
/// that a `.git` file names (`gitdir: <path>`, relative to the ancestor). A `.git` of another kind (a link) stops the
/// walk with `None`.
fn find_git_dir(start: &Path) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        let metadata = match std::fs::symlink_metadata(&dot_git) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        let kind = metadata.file_type();
        if kind.is_dir() {
            return Some(dot_git);
        }
        if !kind.is_file() {
            return None;
        }
        let path = read_capped(&dot_git, GIT_SMALL_CAP)?;
        let path = path.strip_prefix("gitdir: ").filter(|path| !path.is_empty())?;
        return Some(ancestor.join(path));
    }
    None
}

/// Whether `path` exists (as any kind of file, a link not followed); `None` when that cannot be known.
fn exists(path: &Path) -> Option<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Some(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// Whether `name` is a ref name that this reader follows: below `refs/`, at most [`REF_NAME_CAP`] bytes, with no
/// empty part, no part `.` or `..`, no part that starts with `.` or ends with `.lock`, and no byte `\0`, `\\` or below
/// 0x20.
fn ref_name_ok(name: &str) -> bool {
    name.starts_with("refs/")
        && name.len() <= REF_NAME_CAP
        && !name.bytes().any(|byte| byte < 0x20 || byte == b'\\')
        && name.split('/').all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

/// `base` joined with each part of the ref name `name` (checked by [`ref_name_ok`]).
fn join_ref(base: &Path, name: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    for part in name.split('/') {
        path.push(part);
    }
    path
}

/// The file at `path`, opened only when it is a regular file (its last part is no link, no FIFO or device), with the
/// same `(dev, ino)` after the open as at the check, and at most `cap` bytes by its metadata. A link in a directory
/// part of `path` is followed.
fn open_checked(path: &Path, cap: u64) -> Option<File> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > cap {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // A file that became a link or a FIFO after the check: the open fails, or does not wait for a writer.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() {
        return None;
    }
    // A file put in place of the checked one after the check is not read.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if (opened.dev(), opened.ino()) != (metadata.dev(), metadata.ino()) {
            return None;
        }
    }
    Some(file)
}

/// The UTF-8 text of the regular file at `path`, when it has at most `cap` bytes (also when it grows after the
/// check), with one trailing run of `\n` and `\r` cut. `None` otherwise.
pub(super) fn read_capped(path: &Path, cap: u64) -> Option<String> {
    let file = open_checked(path, cap)?;
    let mut bytes = Vec::new();
    file.take(cap.checked_add(1)?).read_to_end(&mut bytes).ok()?;
    if u64::try_from(bytes.len()).ok()? > cap {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    Some(text.trim_end_matches(['\n', '\r']).to_string())
}

/// The commit of `name` in the `packed-refs` file at `path`: the first line `<hex> <name>`, after `#` and `^` lines and
/// the lines of other refs. `None` for no such line, a file over [`PACKED_REFS_CAP`], a line over
/// [`PACKED_LINE_CAP`], or a line of another form.
fn packed_ref(path: &Path, name: &str) -> Option<String> {
    let file = open_checked(path, PACKED_REFS_CAP)?;
    let mut reader = BufReader::new(file.take(PACKED_REFS_CAP.checked_add(1)?));
    let mut total: u64 = 0;
    let mut line = String::new();
    loop {
        line.clear();
        let read = (&mut reader).take(PACKED_LINE_CAP + 1).read_line(&mut line).ok()?;
        if read == 0 {
            return None;
        }
        let read = u64::try_from(read).ok()?;
        total = total.checked_add(read)?;
        if read > PACKED_LINE_CAP || total > PACKED_REFS_CAP {
            return None;
        }
        let text = line.trim_end_matches(['\n', '\r']);
        if text.starts_with('#') || text.starts_with('^') {
            continue;
        }
        let (hex, line_name) = text.split_once(' ')?;
        if !is_commit_hex(hex) {
            return None;
        }
        if line_name == name {
            return Some(hex.to_string());
        }
    }
}
