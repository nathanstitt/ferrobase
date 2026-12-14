//! The encrypted file format, version 1 (ruling 4 of the plan).
//!
//! A header of 40 bytes (the magic `FBBK`, the version, the check value of the key, 19 random bytes of nonce prefix),
//! then the chunks of XChaCha20-Poly1305 STREAM BE32. The associated data of each chunk is the header and the name of
//! the object, so a chunk, a header or a whole file cannot move to another place. A reader opens a chunk only after the
//! check value of the key and only after it knows whether the chunk is the last one (it looks one byte ahead), so a
//! dropped last chunk, a cut file and bytes after the end are all refused.

use crate::{BackupError, BackupKey};
use aead_stream::{DecryptorBE32, EncryptorBE32, Key, Nonce, StreamBE32};
use chacha20poly1305::XChaCha20Poly1305;
use sha2::{Digest as _, Sha256};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use subtle::ConstantTimeEq as _;

/// The magic of a header.
pub const MAGIC: &[u8; 4] = b"FBBK";
/// The version byte of the format.
pub const VERSION: u8 = 1;
/// The length of the header.
pub const HEADER_LEN: usize = 40;
/// The length of a plain chunk.
pub const CHUNK: usize = 65_536;
/// The length of the tag of a chunk.
pub const TAG_LEN: usize = 16;

const NAME_PREFIX: &[u8] = b"ferrobase/1/backup/";
const PREFIX_LEN: usize = 19;
const CHECK_AT: usize = 5;
const PREFIX_AT: usize = CHECK_AT + 16;

type Encryptor = EncryptorBE32<XChaCha20Poly1305>;
type Decryptor = DecryptorBE32<XChaCha20Poly1305>;

/// The associated data of each chunk: the header, the fixed text, the name of the object.
fn associated_data(header: &[u8; HEADER_LEN], name: &str) -> Vec<u8> {
    let mut ad = Vec::with_capacity(HEADER_LEN + NAME_PREFIX.len() + name.len());
    ad.extend_from_slice(header);
    ad.extend_from_slice(NAME_PREFIX);
    ad.extend_from_slice(name.as_bytes());
    ad
}

fn cipher_key(key: &BackupKey) -> &Key<XChaCha20Poly1305> {
    <&Key<XChaCha20Poly1305>>::from(key.encryption_key())
}

fn nonce_prefix(prefix: &[u8; PREFIX_LEN]) -> &Nonce<XChaCha20Poly1305, StreamBE32<XChaCha20Poly1305>> {
    <&Nonce<XChaCha20Poly1305, StreamBE32<XChaCha20Poly1305>>>::from(prefix)
}

/// Reads until `buf` is full or the input ends; gives the count. A short count is the end of the input.
fn fill<R: Read>(input: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Encrypts a stream of plain bytes into the format of ruling 4. Holds at most one chunk.
pub struct SealWriter<W: Write> {
    out: W,
    encryptor: Option<Encryptor>,
    ad: Vec<u8>,
    // The held plain chunk. Its capacity holds the tag, so sealing it in place never allocates.
    chunk: Vec<u8>,
    broken: bool,
}

impl<W: Write> SealWriter<W> {
    /// Writes the header (a new random nonce prefix) to `out`. `name` is the object name of the associated data.
    ///
    /// # Errors
    /// `Random` when the OS gives no random bytes, `Io` when `out` fails.
    pub fn new(key: &BackupKey, name: &str, mut out: W) -> Result<SealWriter<W>, BackupError> {
        let mut prefix = [0u8; PREFIX_LEN];
        getrandom::fill(&mut prefix).map_err(|_| BackupError::Random)?;
        let mut header = [0u8; HEADER_LEN];
        header[..4].copy_from_slice(MAGIC);
        header[4] = VERSION;
        header[CHECK_AT..PREFIX_AT].copy_from_slice(&key.check_value());
        header[PREFIX_AT..].copy_from_slice(&prefix);
        out.write_all(&header)?;
        Ok(SealWriter {
            out,
            encryptor: Some(Encryptor::new(cipher_key(key), nonce_prefix(&prefix))),
            ad: associated_data(&header, name),
            chunk: Vec::with_capacity(CHUNK + TAG_LEN),
            broken: false,
        })
    }

    fn check_usable(&self) -> Result<(), BackupError> {
        if self.broken { Err(BackupError::Io(std::io::ErrorKind::Other)) } else { Ok(()) }
    }

    /// Seals the held full chunk as a chunk that is not the last, and writes it.
    fn flush_chunk(&mut self) -> Result<(), BackupError> {
        let encryptor = self.encryptor.as_mut().ok_or(BackupError::Tampered)?;
        // A counter overflow: it cannot happen below 256 TiB.
        encryptor.encrypt_next_in_place(&self.ad, &mut self.chunk).map_err(|_| BackupError::Tampered)?;
        self.out.write_all(&self.chunk)?;
        self.chunk.clear();
        Ok(())
    }

    /// Adds plain bytes.
    ///
    /// # Errors
    /// `Io` when the output fails; after an error the writer takes no more bytes.
    pub fn write_all(&mut self, bytes: &[u8]) -> Result<(), BackupError> {
        self.check_usable()?;
        let result = self.add(bytes);
        self.broken = result.is_err();
        result
    }

    fn add(&mut self, mut rest: &[u8]) -> Result<(), BackupError> {
        while !rest.is_empty() {
            // The chunk is sealed only when more bytes come: the last chunk is never sealed as a chunk that is not last.
            if self.chunk.len() == CHUNK {
                self.flush_chunk()?;
            }
            let take = (CHUNK - self.chunk.len()).min(rest.len());
            self.chunk.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
        }
        Ok(())
    }

    /// Writes the last chunk (0 to `CHUNK` bytes) and gives back the output.
    ///
    /// # Errors
    /// `Io` when the output fails.
    pub fn finish(mut self) -> Result<W, BackupError> {
        self.check_usable()?;
        let encryptor = self.encryptor.take().ok_or(BackupError::Tampered)?;
        encryptor.encrypt_last_in_place(&self.ad, &mut self.chunk).map_err(|_| BackupError::Tampered)?;
        self.out.write_all(&self.chunk)?;
        Ok(self.out)
    }
}

/// Decrypts the format of ruling 4. Holds at most one encrypted chunk and one byte of look-ahead.
pub struct SealReader<R: Read> {
    input: R,
    decryptor: Option<Decryptor>,
    ad: Vec<u8>,
    // The first byte of the next chunk, read to know that the chunk before it is not the last.
    peeked: Option<u8>,
    done: bool,
    failed: bool,
}

impl<R: Read> SealReader<R> {
    /// Reads and checks the header: `BackupError::WrongKey` when the check value is of another key (before any decrypt).
    ///
    /// # Errors
    /// `NotSealed` for a short header, another magic or another version, `WrongKey`, `Io`.
    pub fn new(key: &BackupKey, name: &str, mut input: R) -> Result<SealReader<R>, BackupError> {
        let mut header = [0u8; HEADER_LEN];
        if fill(&mut input, &mut header)? < HEADER_LEN || &header[..4] != MAGIC || header[4] != VERSION {
            return Err(BackupError::NotSealed);
        }
        if !bool::from(header[CHECK_AT..PREFIX_AT].ct_eq(&key.check_value())) {
            return Err(BackupError::WrongKey);
        }
        let mut prefix = [0u8; PREFIX_LEN];
        prefix.copy_from_slice(&header[PREFIX_AT..]);
        Ok(SealReader {
            input,
            decryptor: Some(Decryptor::new(cipher_key(key), nonce_prefix(&prefix))),
            ad: associated_data(&header, name),
            peeked: None,
            done: false,
            failed: false,
        })
    }

    /// The next plain chunk (at most `CHUNK` bytes), or `None` after the last chunk opened.
    ///
    /// # Errors
    /// `Tampered` for a chunk that does not open, a file that ends with no last chunk and bytes after the last chunk;
    /// `Io` when the input fails. After an error each call gives `Tampered`.
    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, BackupError> {
        if self.failed {
            return Err(BackupError::Tampered);
        }
        let result = self.read_chunk();
        self.failed = result.is_err();
        result
    }

    fn peek_byte(&mut self) -> Result<Option<u8>, BackupError> {
        let mut byte = [0u8; 1];
        Ok((fill(&mut self.input, &mut byte)? == 1).then_some(byte[0]))
    }

    fn read_chunk(&mut self) -> Result<Option<Vec<u8>>, BackupError> {
        if self.done {
            return match self.peek_byte()? {
                None => Ok(None),
                Some(_) => Err(BackupError::Tampered),
            };
        }
        let mut chunk = vec![0u8; CHUNK + TAG_LEN];
        let mut filled = 0;
        if let Some(byte) = self.peeked.take() {
            chunk[0] = byte;
            filled = 1;
        }
        filled += fill(&mut self.input, &mut chunk[filled..])?;
        chunk.truncate(filled);
        if chunk.len() < TAG_LEN {
            return Err(BackupError::Tampered);
        }
        // A full chunk is the last one only when the input ends right after it.
        let is_last = if chunk.len() == CHUNK + TAG_LEN {
            self.peeked = self.peek_byte()?;
            self.peeked.is_none()
        } else {
            true
        };
        if is_last {
            let decryptor = self.decryptor.take().ok_or(BackupError::Tampered)?;
            decryptor.decrypt_last_in_place(&self.ad, &mut chunk).map_err(|_| BackupError::Tampered)?;
            self.done = true;
        } else {
            let decryptor = self.decryptor.as_mut().ok_or(BackupError::Tampered)?;
            decryptor.decrypt_next_in_place(&self.ad, &mut chunk).map_err(|_| BackupError::Tampered)?;
        }
        Ok(Some(chunk))
    }
}

fn create_private(path: &Path) -> Result<std::fs::File, BackupError> {
    Ok(std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?)
}

/// The plain bytes of a small sealed object that is held in memory (a manifest, an owner), at most `max` bytes.
pub(crate) fn open_bytes(key: &BackupKey, name: &str, stored: &[u8], max: usize) -> Result<Vec<u8>, BackupError> {
    let mut reader = SealReader::new(key, name, std::io::Cursor::new(stored))?;
    let mut plain = Vec::new();
    while let Some(chunk) = reader.next_chunk()? {
        if plain.len() + chunk.len() > max {
            return Err(BackupError::TooLarge);
        }
        plain.extend_from_slice(&chunk);
    }
    Ok(plain)
}

/// Runs `work` and, when it fails, removes the output file that this call made.
fn removing_on_error<T>(output: &Path, work: impl FnOnce() -> Result<T, BackupError>) -> Result<T, BackupError> {
    let result = work();
    if result.is_err() {
        // The call made the file (`create_new`), so it is the call's to remove. A failed removal leaves a file that no
        // later step reads as a set member (a set counts only with its seal).
        let _ = std::fs::remove_file(output);
    }
    result
}

/// Encrypts the file `plain` into the new file `sealed` (0600, synced). Gives the SHA-256 and length of the PLAIN bytes.
///
/// # Errors
/// `Io` (also when `sealed` exists), `Random`. No output file is left after an error.
pub fn seal_file(key: &BackupKey, name: &str, plain: &Path, sealed: &Path) -> Result<([u8; 32], u64), BackupError> {
    seal_file_until(key, name, plain, sealed, &AtomicBool::new(false))
}

/// [`seal_file`] that reads `cancel` before each chunk: a set flag ends it with `Cancelled` (and no output file).
///
/// # Errors
/// As [`seal_file`], and `Cancelled`.
pub fn seal_file_until(
    key: &BackupKey,
    name: &str,
    plain: &Path,
    sealed: &Path,
    cancel: &AtomicBool,
) -> Result<([u8; 32], u64), BackupError> {
    let mut input = std::fs::File::open(plain)?;
    let output = create_private(sealed)?;
    removing_on_error(sealed, || {
        let mut writer = SealWriter::new(key, name, output)?;
        let mut hasher = Sha256::new();
        let mut length = 0u64;
        let mut buf = vec![0u8; CHUNK];
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(BackupError::Cancelled);
            }
            let n = fill(&mut input, &mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            length += n as u64;
            writer.write_all(&buf[..n])?;
        }
        writer.finish()?.sync_all()?;
        Ok((hasher.finalize().into(), length))
    })
}

/// Decrypts the file `sealed` into the new file `plain` (0600, synced), at most `max_bytes` plain bytes. Gives the SHA-256
/// and length of the plain bytes.
///
/// # Errors
/// `WrongKey` (before any chunk is read), `NotSealed`, `Tampered`, `TooLarge`, `Io` (also when `plain` exists). No output
/// file is left after an error.
pub fn open_file(key: &BackupKey, name: &str, sealed: &Path, plain: &Path, max_bytes: u64) -> Result<([u8; 32], u64), BackupError> {
    open_reader(key, name, std::fs::File::open(sealed)?, plain, max_bytes)
}

/// [`open_file`] from a reader of the sealed bytes (a download): the plain bytes go straight into the new file `plain`,
/// with no other copy on a disk.
///
/// # Errors
/// As [`open_file`], and the errors of the reader as `Io`.
pub fn open_reader(key: &BackupKey, name: &str, sealed: impl Read, plain: &Path, max_bytes: u64) -> Result<([u8; 32], u64), BackupError> {
    let mut reader = SealReader::new(key, name, sealed)?;
    let mut output = create_private(plain)?;
    removing_on_error(plain, || {
        let mut hasher = Sha256::new();
        let mut length = 0u64;
        while let Some(chunk) = reader.next_chunk()? {
            length += chunk.len() as u64;
            if length > max_bytes {
                return Err(BackupError::TooLarge);
            }
            hasher.update(&chunk);
            output.write_all(&chunk)?;
        }
        output.sync_all()?;
        Ok((hasher.finalize().into(), length))
    })
}
