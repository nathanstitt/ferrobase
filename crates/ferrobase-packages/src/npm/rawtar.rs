//! A writer of raw tar headers, for tests (feature `test-support`; pre-flight F10).
//!
//! `tar::Builder` refuses the hostile entries that the unpack must refuse (`../x`, `/x`, devices, sparse entries), so
//! this writer sets the header bytes itself. Each header has mode 0644, uid and gid 0, mtime 0 and no user name, and
//! the gzip header has mtime 0 and no file name: equal inputs give equal bytes (ruling 26).

use std::io::Write;

use flate2::Compression;
use flate2::write::GzEncoder;

/// The size of a tar block.
const BLOCK: usize = 512;

/// The longest name that the name field of a header holds; a longer name gets a GNU long-name entry first.
const NAME_FIELD: usize = 100;

/// One raw tar entry. Each `Vec<u8>` is the bytes of a path or a link target, as the header holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawEntry {
    /// A regular file (type `0`): the path and the content.
    File(Vec<u8>, Vec<u8>),
    /// A directory (type `5`).
    Dir(Vec<u8>),
    /// A symbolic link (type `2`): the path and the target.
    Symlink(Vec<u8>, Vec<u8>),
    /// A hard link (type `1`): the path and the target.
    HardLink(Vec<u8>, Vec<u8>),
    /// A character device (type `3`).
    CharDevice(Vec<u8>),
    /// A FIFO (type `6`).
    Fifo(Vec<u8>),
    /// A GNU sparse file (type `S`) with no data and no blocks.
    Sparse(Vec<u8>),
    /// A pax global header (type `g`, path `pax_global_header`, as `git archive` writes it): its records, each
    /// `"<len> <key>=<value>\n"`.
    PaxGlobal(Vec<(String, Vec<u8>)>),
}

/// The gzip tar of `entries`, in order, with the header bytes as given (no path check).
#[must_use]
pub fn raw_tgz(entries: &[RawEntry]) -> Vec<u8> {
    let mut tar = Vec::new();
    for entry in entries {
        match entry {
            RawEntry::File(path, data) => push_entry(&mut tar, path, b'0', data, b""),
            RawEntry::Dir(path) => push_entry(&mut tar, path, b'5', b"", b""),
            RawEntry::Symlink(path, target) => push_entry(&mut tar, path, b'2', b"", target),
            RawEntry::HardLink(path, target) => push_entry(&mut tar, path, b'1', b"", target),
            RawEntry::CharDevice(path) => push_entry(&mut tar, path, b'3', b"", b""),
            RawEntry::Fifo(path) => push_entry(&mut tar, path, b'6', b"", b""),
            RawEntry::Sparse(path) => push_entry(&mut tar, path, b'S', b"", b""),
            RawEntry::PaxGlobal(records) => push_entry(&mut tar, b"pax_global_header", b'g', &pax_records(records), b""),
        }
    }
    // The end of the archive: two blocks of zero bytes.
    tar.resize(tar.len() + 2 * BLOCK, 0);
    gzip(&tar)
}

/// A deterministic gzip tar of `files`, each below `package/` (ruling 26).
#[must_use]
pub fn tgz(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let entries: Vec<RawEntry> =
        files.iter().map(|(path, data)| RawEntry::File(format!("package/{path}").into_bytes(), data.clone())).collect();
    raw_tgz(&entries)
}

/// A deterministic gzip tar as `git archive` writes it: a pax global header with `comment=<comment>` (none when
/// `comment` is `None`), the directory `<top>/`, then each directory and file of `files` below `<top>/`, in order.
#[must_use]
pub fn git_archive_tgz(top: &str, files: &[(String, Vec<u8>)], comment: Option<&str>) -> Vec<u8> {
    let mut entries = Vec::new();
    if let Some(comment) = comment {
        entries.push(RawEntry::PaxGlobal(vec![("comment".to_string(), comment.as_bytes().to_vec())]));
    }
    entries.push(RawEntry::Dir(format!("{top}/").into_bytes()));
    let mut dirs = std::collections::BTreeSet::new();
    for (path, data) in files {
        for (slash, _) in path.match_indices('/') {
            let parent = &path[..=slash];
            if dirs.insert(parent.to_string()) {
                entries.push(RawEntry::Dir(format!("{top}/{parent}").into_bytes()));
            }
        }
        entries.push(RawEntry::File(format!("{top}/{path}").into_bytes(), data.clone()));
    }
    raw_tgz(&entries)
}

/// The data of a pax header: each record `"<len> <key>=<value>\n"`, where `<len>` counts the whole record, itself too.
fn pax_records(records: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut data = Vec::new();
    for (key, value) in records {
        // The bytes of the record but the length: the space, the key, `=`, the value and the new line.
        let rest = 1 + key.len() + 1 + value.len() + 1;
        let mut length = rest + 1;
        while length != rest + length.to_string().len() {
            length = rest + length.to_string().len();
        }
        data.extend_from_slice(format!("{length} {key}=").as_bytes());
        data.extend_from_slice(value);
        data.push(b'\n');
    }
    data
}

/// The gzip stream of `bytes`, with mtime 0 and no file name in its header.
fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    // A write into a `Vec` does not fail; an error leaves a short stream, which a test sees as `tarball_format`.
    if encoder.write_all(bytes).is_err() {
        return Vec::new();
    }
    encoder.finish().unwrap_or_default()
}

/// Appends one entry: a GNU long-name entry when `path` or `link` does not fit its field, then the header, then the
/// data padded to a block.
fn push_entry(tar: &mut Vec<u8>, path: &[u8], kind: u8, data: &[u8], link: &[u8]) {
    if link.len() >= NAME_FIELD {
        push_long(tar, b'K', link);
    }
    if path.len() >= NAME_FIELD {
        push_long(tar, b'L', path);
    }
    let header = header(path, kind, data.len(), link);
    tar.extend_from_slice(&header);
    push_data(tar, data);
}

/// A GNU long-name (`L`) or long-link (`K`) entry that holds `name` and a NUL.
fn push_long(tar: &mut Vec<u8>, kind: u8, name: &[u8]) {
    let mut data = name.to_vec();
    data.push(0);
    let header = header(b"././@LongLink", kind, data.len(), b"");
    tar.extend_from_slice(&header);
    push_data(tar, &data);
}

/// Appends `data` and the zero bytes up to the next block.
fn push_data(tar: &mut Vec<u8>, data: &[u8]) {
    tar.extend_from_slice(data);
    let rest = data.len() % BLOCK;
    if rest != 0 {
        tar.resize(tar.len() + BLOCK - rest, 0);
    }
}

/// One GNU header block. A name or link longer than its field is cut (its long-name entry came first).
fn header(path: &[u8], kind: u8, size: usize, link: &[u8]) -> [u8; BLOCK] {
    let mut block = [0_u8; BLOCK];
    copy_field(&mut block[0..100], path);
    octal(&mut block[100..108], 0o644);
    octal(&mut block[108..116], 0);
    octal(&mut block[116..124], 0);
    octal(&mut block[124..136], u64::try_from(size).unwrap_or(u64::MAX));
    octal(&mut block[136..148], 0);
    block[156] = kind;
    copy_field(&mut block[157..257], link);
    // The GNU magic and version: `ustar ` and ` \0`.
    block[257..263].copy_from_slice(b"ustar ");
    block[263..265].copy_from_slice(b" \0");
    if kind == b'S' {
        // The real size of a sparse file (no blocks in its map).
        octal(&mut block[483..495], 0);
    }
    // The checksum is the sum of the bytes with the checksum field as eight spaces.
    block[148..156].copy_from_slice(b"        ");
    let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
    let text = format!("{sum:06o}\0 ");
    block[148..156].copy_from_slice(text.as_bytes());
    block
}

/// Copies `value` into `field`, cut to the field.
fn copy_field(field: &mut [u8], value: &[u8]) {
    let count = value.len().min(field.len());
    field[..count].copy_from_slice(&value[..count]);
}

/// Writes `value` in octal into `field`: the digits, then a NUL.
fn octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let text = format!("{value:0width$o}");
    let bytes = text.as_bytes();
    let start = bytes.len().saturating_sub(width);
    field[..width].copy_from_slice(&bytes[start..]);
    field[width] = 0;
}
