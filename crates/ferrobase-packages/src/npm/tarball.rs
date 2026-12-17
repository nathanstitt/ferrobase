//! The safe unpack of an npm tarball (ruling 12).
//!
//! The unpack reads the gzip tar stream twice. The first read takes every entry header (types, paths, links, counts)
//! and refuses the tarball by ruling 12 before a byte is written. The second read writes the files and directories,
//! and then the symbolic links. `tar`'s own `unpack` is never called.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;

use super::clip;

/// The longest path of an entry, and the longest target of a link, in bytes.
const MAX_PATH_BYTES: usize = 1024;

/// The most parts of a path of an entry, and of a target of a link.
const MAX_PATH_PARTS: usize = 64;

/// The code of a write to the disk that failed (not a refusal of the tarball); `Store::put` makes it an I/O error.
pub(crate) const WRITE_FAILED: &str = "store_write";

/// The limits of one unpack.
#[derive(Debug, Clone, Copy)]
pub struct UnpackLimits {
    /// The most bytes of the decompressed stream (and so of the files).
    pub max_bytes: u64,
    /// The most entries of the tarball.
    pub max_entries: u32,
}

/// What one unpack wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpackReport {
    /// The count of regular files.
    pub files: u32,
    /// The bytes of the regular files.
    pub bytes: u64,
}

/// A refusal of a tarball: a public code, the entry (clipped and escaped) and the reason.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {entry:?}: {reason}")]
pub struct TarballError {
    /// `tarball_entry`, `tarball_too_large` or `tarball_format`. (Inside this crate also `store_write`, which
    /// `Store::put` makes an I/O error.)
    pub code: &'static str,
    /// The path of the entry as the tarball gives it, clipped and escaped.
    pub entry: Option<String>,
    /// Why the tarball is refused.
    pub reason: String,
}

impl TarballError {
    fn entry(raw: &str, reason: impl Into<String>) -> TarballError {
        TarballError { code: "tarball_entry", entry: Some(clip(raw)), reason: reason.into() }
    }

    fn too_large(entry: Option<&str>, reason: impl Into<String>) -> TarballError {
        TarballError { code: "tarball_too_large", entry: entry.map(clip), reason: reason.into() }
    }

    fn format(entry: Option<&str>, reason: impl Into<String>) -> TarballError {
        TarballError { code: "tarball_format", entry: entry.map(clip), reason: reason.into() }
    }

    fn write(raw: &str, error: &io::Error) -> TarballError {
        TarballError { code: WRITE_FAILED, entry: Some(clip(raw)), reason: clip(&error.to_string()) }
    }
}

/// The kind of an entry that the unpack writes.
#[derive(Debug)]
enum Kind {
    File,
    Dir,
    Link { target: String, parts: Vec<String> },
}

/// One entry of the first read: its path below the first part, checked.
#[derive(Debug)]
struct Planned {
    /// The path as the tarball gives it (for errors and for the compare of the second read).
    raw: String,
    /// The parts of the path with the first part removed.
    parts: Vec<String>,
    kind: Kind,
}

impl Planned {
    fn key(&self) -> String {
        key_of(&self.parts)
    }
}

/// The compare key of a path: the parts in lower case, so two entries that a case-insensitive file system makes one
/// file are one key.
fn key_of(parts: &[String]) -> String {
    parts.join("/").to_lowercase()
}

/// Unpacks the gzip tar `tgz` into the empty directory `into` with the rules of ruling 12.
///
/// # Errors
/// `tarball_entry`, `tarball_too_large`, `tarball_format`; `store_write` when a write to the disk failed.
pub(crate) fn unpack(tgz: &[u8], into: &Path, limits: &UnpackLimits) -> Result<UnpackReport, TarballError> {
    let plan = read_plan(tgz, limits)?;
    check_plan(&plan)?;
    write_plan(tgz, into, limits, &plan)
}

/// A reader that counts the bytes of the decompressed stream and stops at `limit + 1`.
struct Counting<'a, R> {
    inner: R,
    count: u64,
    limit: u64,
    over: &'a Cell<bool>,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let room = self.limit.saturating_add(1).saturating_sub(self.count);
        if room == 0 {
            self.over.set(true);
            return Err(io::Error::other("the stream is larger than its limit"));
        }
        let take = usize::try_from(room).map_or(buf.len(), |room| room.min(buf.len()));
        let read = self.inner.read(&mut buf[..take])?;
        self.count = self.count.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        if self.count > self.limit {
            self.over.set(true);
            return Err(io::Error::other("the stream is larger than its limit"));
        }
        Ok(read)
    }
}

/// The error of a read of the stream: `tarball_too_large` when the count stopped it, else `tarball_format`.
fn stream_error(over: &Cell<bool>, limits: &UnpackLimits, entry: Option<&str>, error: &io::Error) -> TarballError {
    if over.get() {
        TarballError::too_large(entry, format!("the unpacked tarball is larger than {} bytes", limits.max_bytes))
    } else {
        TarballError::format(entry, format!("not a gzip tar stream: {}", clip(&error.to_string())))
    }
}

/// An entry type that the unpack writes.
enum Allowed {
    File,
    Dir,
    Link,
}

/// What the unpack does with an entry of one type (the allow-list of ruling 12).
enum TypeRule {
    Write(Allowed),
    /// Metadata that `tar` reads itself (PAX `x` and `g`, GNU `L` and `K`).
    Skip,
    Refuse,
}

fn type_rule(kind: u8) -> TypeRule {
    match kind {
        b'0' | b'\0' => TypeRule::Write(Allowed::File),
        b'5' => TypeRule::Write(Allowed::Dir),
        b'2' => TypeRule::Write(Allowed::Link),
        b'x' | b'g' | b'L' | b'K' => TypeRule::Skip,
        _ => TypeRule::Refuse,
    }
}

/// The text of a path or a link target: UTF-8, at most 1024 bytes, no control character.
fn path_text<'a>(raw: &'a [u8], shown: &str, what: &str) -> Result<&'a str, TarballError> {
    if raw.len() > MAX_PATH_BYTES {
        return Err(TarballError::entry(shown, format!("the {what} is longer than {MAX_PATH_BYTES} bytes")));
    }
    let text = std::str::from_utf8(raw).map_err(|_| TarballError::entry(shown, format!("the {what} is not UTF-8")))?;
    if text.chars().any(char::is_control) {
        return Err(TarballError::entry(shown, format!("the {what} has a NUL or a control character")));
    }
    if text.starts_with('/') {
        return Err(TarballError::entry(shown, format!("the {what} is absolute")));
    }
    Ok(text)
}

/// The parts of `text` with no empty part and no `.` part; at most 64.
fn parts_of(text: &str, shown: &str, what: &str) -> Result<Vec<String>, TarballError> {
    let parts: Vec<String> = text.split('/').filter(|part| !part.is_empty() && *part != ".").map(str::to_owned).collect();
    if parts.len() > MAX_PATH_PARTS {
        return Err(TarballError::entry(shown, format!("the {what} has more than {MAX_PATH_PARTS} parts")));
    }
    Ok(parts)
}

/// The first read: each entry header, checked alone. `None` for an entry that writes nothing (metadata, the
/// directory of the first part).
fn read_plan(tgz: &[u8], limits: &UnpackLimits) -> Result<Vec<Option<Planned>>, TarballError> {
    let over = Cell::new(false);
    let reader = Counting { inner: GzDecoder::new(tgz), count: 0, limit: limits.max_bytes, over: &over };
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(|error| stream_error(&over, limits, None, &error))?;
    let mut plan = Vec::new();
    let mut count: u32 = 0;
    let mut file_bytes: u64 = 0;
    for entry in entries {
        let entry = entry.map_err(|error| stream_error(&over, limits, None, &error))?;
        count = count.saturating_add(1);
        if count > limits.max_entries {
            return Err(TarballError::too_large(None, format!("the tarball has more than {} entries", limits.max_entries)));
        }
        let raw_path = entry.path_bytes();
        let shown = String::from_utf8_lossy(&raw_path).into_owned();
        let kind = entry.header().entry_type().as_byte();
        let allowed = match type_rule(kind) {
            // An old (v7) tarball marks a directory with a regular type and a path that ends in `/`.
            TypeRule::Write(Allowed::File) if raw_path.ends_with(b"/") => Allowed::Dir,
            TypeRule::Write(allowed) => allowed,
            TypeRule::Skip => {
                plan.push(None);
                continue;
            }
            TypeRule::Refuse => {
                let shown_kind = clip(&char::from(kind).to_string());
                return Err(TarballError::entry(&shown, format!("the entry type {shown_kind} is not allowed")));
            }
        };
        let text = path_text(&raw_path, &shown, "path")?;
        let mut parts = parts_of(text, &shown, "path")?;
        if parts.iter().any(|part| part == "..") {
            return Err(TarballError::entry(&shown, "the path has a `..` part"));
        }
        if !parts.is_empty() {
            parts.remove(0);
        }
        if parts.is_empty() {
            // The directory of the first part (`package/`) is the entry directory itself.
            if matches!(allowed, Allowed::Dir) {
                plan.push(None);
                continue;
            }
            return Err(TarballError::entry(&shown, "the path is empty after its first part"));
        }
        let kind = match allowed {
            Allowed::File => {
                file_bytes = file_bytes.saturating_add(entry.size());
                if file_bytes > limits.max_bytes {
                    return Err(TarballError::too_large(Some(&shown), format!("the files are larger than {} bytes", limits.max_bytes)));
                }
                Kind::File
            }
            Allowed::Dir => Kind::Dir,
            Allowed::Link => {
                let raw_target = entry.link_name_bytes().unwrap_or_default();
                // A file system that ignores normalization or folds case by its own table (APFS) could make a
                // non-ASCII part the twin of a link of the tarball, which the check of the link set cannot see. For
                // ASCII the lower case of `key_of` is the fold of each such file system.
                if !raw_path.is_ascii() || !raw_target.is_ascii() {
                    return Err(TarballError::entry(&shown, "a link with a non-ASCII byte in its path or its target"));
                }
                if raw_target.is_empty() {
                    return Err(TarballError::entry(&shown, "the link has no target"));
                }
                let target = path_text(&raw_target, &shown, "link target")?.to_owned();
                let target_parts = parts_of(&target, &shown, "link target")?;
                Kind::Link { target, parts: target_parts }
            }
        };
        plan.push(Some(Planned { raw: shown, parts, kind }));
    }
    Ok(plan)
}

/// The checks of the whole tarball: no two entries give one path (case ignored), no entry is below a link or a file
/// of the tarball, and each link target stays in the entry and names no link of the tarball.
fn check_plan(plan: &[Option<Planned>]) -> Result<(), TarballError> {
    let mut kinds: BTreeMap<String, &Kind> = BTreeMap::new();
    for planned in plan.iter().flatten() {
        if kinds.insert(planned.key(), &planned.kind).is_some() {
            return Err(TarballError::entry(&planned.raw, "two entries give this path (the compare ignores case)"));
        }
    }
    let links: BTreeSet<&String> = kinds.iter().filter(|(_, kind)| matches!(kind, Kind::Link { .. })).map(|(key, _)| key).collect();
    for planned in plan.iter().flatten() {
        for end in 1..planned.parts.len() {
            match kinds.get(&key_of(&planned.parts[..end])) {
                Some(Kind::Link { .. }) => {
                    return Err(TarballError::entry(&planned.raw, "a parent part is a symbolic link of the tarball"));
                }
                Some(Kind::File) => return Err(TarballError::entry(&planned.raw, "a parent part is a file of the tarball")),
                Some(Kind::Dir) | None => {}
            }
        }
        if let Kind::Link { parts, .. } = &planned.kind {
            check_target(planned, parts, &links)?;
        }
    }
    Ok(())
}

/// Resolves the target of a link part by part from the link's directory: a part that names a link of the tarball, or
/// a `..` above the entry, refuses it.
fn check_target(link: &Planned, target: &[String], links: &BTreeSet<&String>) -> Result<(), TarballError> {
    let mut place: Vec<String> = link.parts[..link.parts.len().saturating_sub(1)].to_vec();
    for part in target {
        if part == ".." {
            if place.pop().is_none() {
                return Err(TarballError::entry(&link.raw, "the link target leaves the entry"));
            }
            continue;
        }
        place.push(part.clone());
        if links.contains(&key_of(&place)) {
            return Err(TarballError::entry(&link.raw, "a part of the link target is a symbolic link of the tarball"));
        }
    }
    Ok(())
}

fn join(into: &Path, parts: &[String]) -> PathBuf {
    let mut path = into.to_path_buf();
    path.extend(parts);
    path
}

/// Makes each directory of `parts` below `into` (mode 0755); a part that is there and is not a directory refuses the
/// entry.
fn make_dirs(into: &Path, parts: &[String], raw: &str) -> Result<(), TarballError> {
    let mut builder = DirBuilder::new();
    builder.mode(0o755);
    for end in 1..=parts.len() {
        let dir = join(into, &parts[..end]);
        match builder.create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let is_dir = std::fs::symlink_metadata(&dir).is_ok_and(|metadata| metadata.file_type().is_dir());
                if !is_dir {
                    return Err(TarballError::entry(raw, "a parent part is not a directory on this file system"));
                }
            }
            Err(error) => return Err(TarballError::write(raw, &error)),
        }
    }
    Ok(())
}

/// The second read: writes the files (mode 0444) and directories, then the links.
fn write_plan(tgz: &[u8], into: &Path, limits: &UnpackLimits, plan: &[Option<Planned>]) -> Result<UnpackReport, TarballError> {
    let over = Cell::new(false);
    let reader = Counting { inner: GzDecoder::new(tgz), count: 0, limit: limits.max_bytes, over: &over };
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(|error| stream_error(&over, limits, None, &error))?;
    let mut report = UnpackReport { files: 0, bytes: 0 };
    let mut planned_entries = plan.iter();
    for entry in entries {
        let mut entry = entry.map_err(|error| stream_error(&over, limits, None, &error))?;
        let Some(planned) = planned_entries.next() else {
            return Err(TarballError::format(None, "the second read of the stream has more entries"));
        };
        let Some(planned) = planned else { continue };
        if entry.path_bytes().as_ref() != planned.raw.as_bytes() {
            return Err(TarballError::format(Some(&planned.raw), "the second read of the stream differs"));
        }
        match planned.kind {
            Kind::Dir => make_dirs(into, &planned.parts, &planned.raw)?,
            Kind::File => {
                let size = entry.size();
                let bytes = write_file(&mut entry, into, planned, &over, limits)?;
                if bytes != size {
                    return Err(TarballError::format(Some(&planned.raw), "the stream ends inside the entry"));
                }
                report.files = report.files.saturating_add(1);
                report.bytes = report.bytes.saturating_add(bytes);
            }
            Kind::Link { .. } => {}
        }
    }
    for planned in plan.iter().flatten() {
        if let Kind::Link { target, .. } = &planned.kind {
            make_dirs(into, &planned.parts[..planned.parts.len().saturating_sub(1)], &planned.raw)?;
            match std::os::unix::fs::symlink(target, join(into, &planned.parts)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(TarballError::entry(&planned.raw, "two entries give one path on this file system"));
                }
                Err(error) => return Err(TarballError::write(&planned.raw, &error)),
            }
        }
    }
    Ok(report)
}

/// Writes one file (a new file, never through a link) and sets its mode to 0444; gives its bytes.
fn write_file(
    entry: &mut impl Read,
    into: &Path,
    planned: &Planned,
    over: &Cell<bool>,
    limits: &UnpackLimits,
) -> Result<u64, TarballError> {
    let raw = planned.raw.as_str();
    make_dirs(into, &planned.parts[..planned.parts.len().saturating_sub(1)], raw)?;
    let path = join(into, &planned.parts);
    let mut file = match OpenOptions::new().write(true).create_new(true).mode(0o644).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(TarballError::entry(raw, "two entries give one path on this file system"));
        }
        Err(error) => return Err(TarballError::write(raw, &error)),
    };
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut bytes: u64 = 0;
    loop {
        let read = match entry.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(stream_error(over, limits, Some(raw), &error)),
        };
        file.write_all(&buffer[..read]).map_err(|error| TarballError::write(raw, &error))?;
        bytes = bytes.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
    }
    file.set_permissions(Permissions::from_mode(0o444)).map_err(|error| TarballError::write(raw, &error))?;
    Ok(bytes)
}
