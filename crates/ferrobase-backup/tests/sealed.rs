//! Tasks 1 of part 1e-6: the backup key and the encrypted file format (K1 to K5, and the checks of the review).

use ferrobase_backup::sealed::{CHUNK, HEADER_LEN, SealReader, SealWriter, TAG_LEN, open_file, seal_file};
use ferrobase_backup::{BackupError, BackupKey, KeyError};
use hmac::{Hmac, Mac as _};
use sha2::{Digest as _, Sha256};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn key_text(n: u8) -> String {
    data_encoding::BASE64URL_NOPAD.encode(&[n; 32])
}

fn key(n: u8) -> BackupKey {
    BackupKey::parse(&key_text(n)).unwrap()
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

fn sha(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn sealed_len(len: usize) -> usize {
    let chunks = len.div_ceil(CHUNK).max(1);
    HEADER_LEN + chunks * TAG_LEN + len
}

struct Case {
    dir: tempfile::TempDir,
}

impl Case {
    fn new() -> Case {
        Case { dir: private_dir() }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    /// Seals `len` bytes of the pattern under `name` and gives the sealed bytes.
    fn sealed(&self, key: &BackupKey, name: &str, len: usize) -> Vec<u8> {
        let plain = self.path("plain.in");
        std::fs::write(&plain, pattern(len)).unwrap();
        let sealed = self.path("sealed.out");
        let _ = std::fs::remove_file(&sealed);
        seal_file(key, name, &plain, &sealed).unwrap();
        let bytes = std::fs::read(&sealed).unwrap();
        std::fs::remove_file(&sealed).unwrap();
        std::fs::remove_file(&plain).unwrap();
        bytes
    }
    /// Opens `bytes` and gives the result; the plain output must not exist after an error.
    fn open(&self, key: &BackupKey, name: &str, bytes: &[u8], max: u64) -> Result<([u8; 32], u64), BackupError> {
        let sealed = self.path("sealed.in");
        std::fs::write(&sealed, bytes).unwrap();
        let plain = self.path("plain.out");
        let result = open_file(key, name, &sealed, &plain, max);
        match &result {
            Ok(_) => {}
            Err(_) => assert!(!plain.exists(), "an output file is left after an error"),
        }
        if plain.exists() {
            std::fs::remove_file(&plain).unwrap();
        }
        std::fs::remove_file(&sealed).unwrap();
        result
    }
}

fn round(len: usize) {
    let case = Case::new();
    let key = key(1);
    let plain = case.path("plain");
    let data = pattern(len);
    std::fs::write(&plain, &data).unwrap();
    let sealed = case.path("sealed");
    let (hash, count) = seal_file(&key, "db.sqlite", &plain, &sealed).unwrap();
    assert_eq!(hash, sha(&data), "length {len}");
    assert_eq!(count, len as u64);
    assert_eq!(std::fs::metadata(&sealed).unwrap().len(), sealed_len(len) as u64, "length {len}");
    let out = case.path("out");
    let (hash, count) = open_file(&key, "db.sqlite", &sealed, &out, u64::MAX).unwrap();
    assert_eq!(hash, sha(&data), "length {len}");
    assert_eq!(count, len as u64);
    assert_eq!(std::fs::read(&out).unwrap(), data, "length {len}");
}

#[test]
fn k1_round_trips() {
    for len in [0, 1, 65_535, 65_536, 65_537, 131_072, 200_000] {
        round(len);
    }
}

#[test]
fn k2_the_header() {
    let case = Case::new();
    let key = key(1);
    let first = case.sealed(&key, "db.sqlite", 1000);
    let second = case.sealed(&key, "db.sqlite", 1000);
    assert_eq!(&first[0..4], b"FBBK");
    assert_eq!(first[4], 1);
    assert_eq!(&first[5..21], &key.check_value());
    assert_ne!(first[21..40], second[21..40], "two seals use one nonce prefix");
    case.open(&key, "db.sqlite", &first, u64::MAX).unwrap();
    case.open(&key, "db.sqlite", &second, u64::MAX).unwrap();
}

#[test]
fn nonce_prefixes_never_repeat() {
    let key = key(1);
    let mut seen = HashSet::new();
    for _ in 0..2000 {
        let mut out = Vec::new();
        let writer = SealWriter::new(&key, "x", &mut out).unwrap();
        writer.finish().unwrap();
        assert!(seen.insert(out[21..40].to_vec()), "a nonce prefix repeats");
    }
    assert_eq!(seen.len(), 2000);
}

#[test]
fn k3_each_change_is_refused() {
    let case = Case::new();
    let key = key(1);
    let name = "sets/a/db.sqlite";
    let good = case.sealed(&key, name, 131_073);
    assert_eq!(good.len(), sealed_len(131_073));
    case.open(&key, name, &good, u64::MAX).unwrap();

    let chunk = CHUNK + TAG_LEN;
    let flip = |at: usize| {
        let mut bytes = good.clone();
        bytes[at] ^= 0x01;
        bytes
    };
    let expect = |bytes: &[u8], what: &str, check: &dyn Fn(&BackupError) -> bool| {
        let error = case.open(&key, name, bytes, u64::MAX).expect_err(what);
        assert!(check(&error), "{what}: {error:?}");
    };
    let is_tampered = |e: &BackupError| matches!(e, BackupError::Tampered);

    expect(&flip(0), "magic", &|e| matches!(e, BackupError::NotSealed));
    expect(&flip(4), "version", &|e| matches!(e, BackupError::NotSealed));
    expect(&flip(5), "check value", &|e| matches!(e, BackupError::WrongKey));
    expect(&flip(20), "last byte of check value", &|e| matches!(e, BackupError::WrongKey));
    expect(&flip(21), "nonce prefix", &is_tampered);
    expect(&flip(39), "last byte of nonce prefix", &is_tampered);
    expect(&flip(HEADER_LEN), "first byte of the first chunk", &is_tampered);
    expect(&flip(HEADER_LEN + 100), "inside the first chunk", &is_tampered);
    expect(&flip(HEADER_LEN + chunk - 1), "tag of the first chunk", &is_tampered);
    expect(&flip(HEADER_LEN + chunk), "first byte of the second chunk", &is_tampered);
    expect(&flip(good.len() - 1), "tag of the last chunk", &is_tampered);
    expect(&flip(good.len() - TAG_LEN - 1), "byte of the last chunk", &is_tampered);

    // A header cut short, and no bytes at all.
    expect(&good[..HEADER_LEN - 1], "short header", &|e| matches!(e, BackupError::NotSealed));
    expect(&[], "empty file", &|e| matches!(e, BackupError::NotSealed));
    // A header with no chunk.
    expect(&good[..HEADER_LEN], "header only", &is_tampered);
    // Cut by 1 byte; cut at the end of the first and of the second chunk (the last chunk is dropped).
    expect(&good[..good.len() - 1], "cut by one byte", &is_tampered);
    expect(&good[..HEADER_LEN + chunk], "last two chunks dropped", &is_tampered);
    expect(&good[..HEADER_LEN + 2 * chunk], "last chunk dropped", &is_tampered);
    // One byte added; a whole chunk added after the last chunk.
    let mut longer = good.clone();
    longer.push(0);
    expect(&longer, "one byte added", &is_tampered);
    let mut longer = good.clone();
    longer.extend_from_slice(&good[HEADER_LEN..HEADER_LEN + chunk]);
    expect(&longer, "a chunk added", &is_tampered);
    // The first two chunks swapped.
    let mut swapped = good.clone();
    swapped[HEADER_LEN..HEADER_LEN + chunk].copy_from_slice(&good[HEADER_LEN + chunk..HEADER_LEN + 2 * chunk]);
    swapped[HEADER_LEN + chunk..HEADER_LEN + 2 * chunk].copy_from_slice(&good[HEADER_LEN..HEADER_LEN + chunk]);
    expect(&swapped, "chunks swapped", &is_tampered);
    // The last chunk moved into the place of the first (the flag of a chunk is part of its nonce).
    let mut moved = good.clone();
    moved[HEADER_LEN..HEADER_LEN + TAG_LEN + 1].copy_from_slice(&good[good.len() - TAG_LEN - 1..]);
    expect(&moved, "last chunk moved", &is_tampered);
    // The file renamed to another object name.
    let error = case.open(&key, "blobs.txt", &good, u64::MAX).expect_err("renamed");
    assert!(matches!(error, BackupError::Tampered), "{error:?}");
    // A header of another key.
    let other = case.sealed(&self::key(2), name, 131_073);
    let error = case.open(&key, name, &other, u64::MAX).expect_err("other key");
    assert!(matches!(error, BackupError::WrongKey), "{error:?}");
    // The same file under the right key and the right name still opens (the twin of every refusal above).
    case.open(&key, name, &good, u64::MAX).unwrap();
}

#[test]
fn the_name_binds_the_file() {
    let case = Case::new();
    let key = key(1);
    let sealed = case.sealed(&key, "db.sqlite", 10);
    let error = case.open(&key, "db.sqlite2", &sealed, u64::MAX).expect_err("renamed");
    assert!(matches!(error, BackupError::Tampered), "{error:?}");
    let error = case.open(&key, "", &sealed, u64::MAX).expect_err("renamed to empty");
    assert!(matches!(error, BackupError::Tampered), "{error:?}");
}

/// A reader that counts what the consumer asks for.
struct Counting<R> {
    inner: R,
    total: usize,
    biggest: usize,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.biggest = self.biggest.max(buf.len());
        let n = self.inner.read(buf)?;
        self.total += n;
        Ok(n)
    }
}

#[test]
fn a_wrong_key_fails_before_any_chunk_is_read() {
    let case = Case::new();
    let sealed = case.sealed(&key(2), "x", 300_000);
    let mut counting = Counting { inner: sealed.as_slice(), total: 0, biggest: 0 };
    let error = SealReader::new(&key(1), "x", &mut counting).err().expect("wrong key");
    assert!(matches!(error, BackupError::WrongKey), "{error:?}");
    assert_eq!(counting.total, HEADER_LEN, "bytes past the header were read");
    // The twin: the right key reads the header and goes on.
    let mut right = SealReader::new(&key(2), "x", sealed.as_slice()).unwrap();
    assert!(right.next_chunk().unwrap().is_some());
}

/// A writer that records the size of each write.
struct Sizes {
    biggest: usize,
    total: usize,
}

impl Write for Sizes {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.biggest = self.biggest.max(buf.len());
        self.total += buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn streaming_holds_one_chunk() {
    let key = key(1);
    let input = pattern(5_000_000);
    let mut writer = SealWriter::new(&key, "x", Sizes { biggest: 0, total: 0 }).unwrap();
    for piece in input.chunks(1000) {
        writer.write_all(piece).unwrap();
    }
    let sizes = writer.finish().unwrap();
    assert!(sizes.biggest <= CHUNK + TAG_LEN, "a write of {} bytes", sizes.biggest);
    assert_eq!(sizes.total, sealed_len(input.len()));

    // Read the same bytes back through a reader that records the largest request.
    let case = Case::new();
    let sealed = case.sealed(&key, "x", 5_000_000);
    let mut counting = Counting { inner: sealed.as_slice(), total: 0, biggest: 0 };
    let mut reader = SealReader::new(&key, "x", &mut counting).unwrap();
    let mut seen = 0;
    while let Some(chunk) = reader.next_chunk().unwrap() {
        assert!(chunk.len() <= CHUNK);
        assert_eq!(chunk, pattern(5_000_000)[seen..seen + chunk.len()]);
        seen += chunk.len();
    }
    assert_eq!(seen, 5_000_000);
    drop(reader);
    assert!(counting.biggest <= CHUNK + TAG_LEN, "a read of {} bytes", counting.biggest);
    assert_eq!(counting.total, sealed.len());
}

#[test]
fn chunks_of_a_multiple_of_the_chunk_size_end_with_a_full_last_chunk() {
    let key = key(1);
    let mut out = Vec::new();
    let mut writer = SealWriter::new(&key, "x", &mut out).unwrap();
    writer.write_all(&pattern(2 * CHUNK)).unwrap();
    writer.finish().unwrap();
    assert_eq!(out.len(), HEADER_LEN + 2 * (CHUNK + TAG_LEN));
    let mut reader = SealReader::new(&key, "x", out.as_slice()).unwrap();
    assert_eq!(reader.next_chunk().unwrap().unwrap().len(), CHUNK);
    assert_eq!(reader.next_chunk().unwrap().unwrap().len(), CHUNK);
    assert!(reader.next_chunk().unwrap().is_none());
    assert!(reader.next_chunk().unwrap().is_none());
}

#[test]
fn files_are_private_and_never_replaced() {
    let case = Case::new();
    let key = key(1);
    let plain = case.path("plain");
    std::fs::write(&plain, pattern(10)).unwrap();
    let sealed = case.path("sealed");
    seal_file(&key, "x", &plain, &sealed).unwrap();
    assert_eq!(std::fs::metadata(&sealed).unwrap().permissions().mode() & 0o777, 0o600);
    let out = case.path("out");
    open_file(&key, "x", &sealed, &out, u64::MAX).unwrap();
    assert_eq!(std::fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);

    // An output that exists is refused and is not removed.
    let error = open_file(&key, "x", &sealed, &out, u64::MAX).unwrap_err();
    assert!(matches!(error, BackupError::Io(std::io::ErrorKind::AlreadyExists)), "{error:?}");
    assert_eq!(std::fs::read(&out).unwrap(), pattern(10));
    let error = seal_file(&key, "x", &plain, &sealed).unwrap_err();
    assert!(matches!(error, BackupError::Io(std::io::ErrorKind::AlreadyExists)), "{error:?}");
    assert!(sealed.exists());
}

#[test]
fn k4_the_key_text() {
    let marker = "mk-k4-";
    let pad = |n: usize| format!("{marker}{}", "A".repeat(n));
    // 31 bytes are 42 characters, 32 bytes 43 and 33 bytes 44.
    let short = pad(36);
    let valid = pad(37);
    let long = pad(38);
    assert_eq!(BackupKey::parse(&short).unwrap_err(), KeyError::WrongLength);
    assert_eq!(BackupKey::parse(&long).unwrap_err(), KeyError::WrongLength);
    let key = BackupKey::parse(&valid).unwrap();
    assert_eq!(format!("{key:?}"), "BackupKey(..)");

    let padded = data_encoding::BASE64URL.encode(&[7u8; 32]);
    assert!(padded.ends_with('='));
    let plus = format!("{marker}{}+", "A".repeat(36));
    let space = format!("{marker}{} ", "A".repeat(36));
    let mut errors = Vec::new();
    for text in [padded.as_str(), plus.as_str(), space.as_str()] {
        let error = BackupKey::parse(text).unwrap_err();
        assert_eq!(error, KeyError::NotBase64, "{text}");
        errors.push((text.to_owned(), error));
    }
    errors.push((short, KeyError::WrongLength));
    errors.push((long, KeyError::WrongLength));
    for (text, error) in &errors {
        for shown in [error.to_string(), format!("{error:?}")] {
            assert!(!shown.contains(marker), "{shown}");
            assert!(!shown.contains(text.as_str()), "{shown}");
            assert!(shown.is_ascii());
        }
        assert!(error.to_string().contains("FERROBASE_BACKUP_KEY"));
    }

    // A text that is not valid in its trailing bits is also refused, with no text in the answer.
    let bad_tail = format!("{marker}{}B", "A".repeat(36));
    let error = BackupKey::parse(&bad_tail).unwrap_err();
    assert_eq!(error, KeyError::NotBase64);

    let (generated, text) = BackupKey::generate().unwrap();
    let parsed = BackupKey::parse(&text).unwrap();
    assert_eq!(parsed.check_hex(), generated.check_hex());
    assert_eq!(parsed.check_value(), generated.check_value());
    assert_eq!(generated.check_hex().len(), 32);
    assert_eq!(generated.check_hex(), data_encoding::HEXLOWER.encode(&generated.check_value()));
    assert_eq!(text.len(), 43);
    assert!(!format!("{generated:?}").contains(text.as_str()));
    let (_, second) = BackupKey::generate().unwrap();
    assert_ne!(*text, *second);
}

#[test]
fn the_subkeys_follow_the_labels() {
    let key = key(9);
    let mac = |key: &[u8], text: &[u8]| -> [u8; 32] {
        let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).unwrap();
        mac.update(text);
        mac.finalize().into_bytes().into()
    };
    let master = [9u8; 32];
    let check = mac(&master, b"ferrobase/1/backup/check");
    assert_eq!(key.check_value(), check[..16]);
    assert_eq!(key.check_hex(), data_encoding::HEXLOWER.encode(&check[..16]));

    let name_key = mac(&master, b"ferrobase/1/backup/name");
    let hash = sha(b"content");
    assert_eq!(key.pool_name(&hash), data_encoding::HEXLOWER.encode(&mac(&name_key, &hash)));
}

#[test]
fn pool_names() {
    let a = key(1);
    let b = key(2);
    let hash = sha(b"one");
    let name = a.pool_name(&hash);
    assert_eq!(name.len(), 64);
    assert!(name.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_eq!(name, a.pool_name(&hash), "not stable");
    assert_ne!(name, b.pool_name(&hash), "one name for two keys");
    assert_ne!(name, a.pool_name(&sha(b"two")), "one name for two blobs");
    assert_ne!(name, data_encoding::HEXLOWER.encode(&hash), "the name is the hash");
}

#[test]
fn the_key_is_erased_on_drop() {
    fn zeroize_on_drop<T: zeroize::ZeroizeOnDrop>() {}
    zeroize_on_drop::<BackupKey>();
}

#[test]
fn k5_the_limit() {
    let case = Case::new();
    let key = key(1);
    let sealed = case.sealed(&key, "x", 101);
    let error = case.open(&key, "x", &sealed, 100).unwrap_err();
    assert!(matches!(error, BackupError::TooLarge), "{error:?}");
    // The twin: the same file within a limit of 101 opens.
    assert_eq!(case.open(&key, "x", &sealed, 101).unwrap().1, 101);
    // A limit inside the first chunk of a big file stops at the first chunk, not at the end.
    let big = case.sealed(&key, "x", 3 * CHUNK);
    let error = case.open(&key, "x", &big, CHUNK as u64).unwrap_err();
    assert!(matches!(error, BackupError::TooLarge), "{error:?}");
}

#[test]
fn the_error_codes() {
    assert_eq!(BackupError::WrongKey.code(), "wrong_key");
    assert_eq!(BackupError::NotSealed.code(), "not_sealed");
    assert_eq!(BackupError::Tampered.code(), "tampered");
    assert_eq!(BackupError::TooLarge.code(), "too_large");
    assert_eq!(BackupError::Io(std::io::ErrorKind::NotFound).code(), "io");
    assert_eq!(BackupError::Random.code(), "random");
    let io = BackupError::from(std::io::Error::other("/secret/path"));
    assert!(!io.to_string().contains("/secret"));
}
