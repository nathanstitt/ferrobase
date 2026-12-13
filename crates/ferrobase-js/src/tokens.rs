//! Signed tokens and one-time codes of public routes (docs/plans/2026-12-12-js-runtime-3b.md, rulings 23, 35 and 37).
//!
//! A token is stateless: `fb1.<payload>.<mac>`, with the payload as base64url (no padding) of the JSON
//! `{"p":purpose,"s":subject,"d":data,"e":expires_at_ms}` and the MAC as base64url of `token_mac` over the name of the
//! form, the package and the text of the payload. A token needs no table, so it cannot be revoked before its end: a use
//! that must be revocable is a code.
//!
//! A code is stored by its keyed hash only (`_route_codes`, the data core), so a read of the database gives no code. Its
//! digits come from rejection sampling over random bytes, which has no modulo bias.
//!
//! The one compare of a MAC is `ferrobase_data::mac_eq` (ruling 37). Nothing here compares a MAC value with `==`.
//!
//! A key, a code and a MAC are never put into a span, an event or an error message. The key bytes and the plain code are
//! in `Zeroizing` memory while Rust holds them.
use std::io::{self, Read, Write};
use std::path::Path;

use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::{DbError, mac_eq};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha2::Sha256;
use zeroize::Zeroizing;

/// The keys of tokens and codes (ruling 23). Each MAC takes parts, each prefixed by its length.
pub trait TokenKey: Send + Sync {
    /// The MAC of a token.
    fn token_mac(&self, parts: &[&[u8]]) -> [u8; 32];
    /// The MAC of a code.
    fn code_mac(&self, parts: &[&[u8]]) -> [u8; 32];
}

/// The name of the key file in the data directory.
pub const KEY_FILE: &str = "server-code.key";
/// The fixed labels of the two keys that come from the key file.
const TOKEN_LABEL: &[u8] = b"ferrobase/route-token";
const CODE_LABEL: &[u8] = b"ferrobase/route-code";

type HmacSha256 = Hmac<Sha256>;

/// The key of `<data>/server-code.key` (before 1c, ruling 23): 32 random bytes, made at the first start with mode 0600; a
/// file that another user can read, or that does not hold 32 bytes, is refused. Two HMAC-SHA-256 keys come from it with the
/// fixed labels `ferrobase/route-token` and `ferrobase/route-code`. The keys are `Hmac` states that wipe their bytes when
/// they drop.
pub struct FileTokenKey {
    token: HmacSha256,
    code: HmacSha256,
}

impl FileTokenKey {
    /// Opens `<data>/server-code.key`, or makes it (32 random bytes, mode 0600) when it does not exist.
    ///
    /// # Errors
    ///
    /// A failure of the file system; `PermissionDenied` for a file that a user other than its owner can read (or a link);
    /// `InvalidData` for a file that does not hold 32 bytes. The error names the file and never holds its bytes.
    pub fn open_or_create(data: &Path) -> io::Result<FileTokenKey> {
        std::fs::create_dir_all(data)?;
        let path = data.join(KEY_FILE);
        let root = match create_new(&path) {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => read_existing(&path)?,
            Err(error) => return Err(error),
        };
        FileTokenKey::from_root(&root)
    }

    /// The two keys of the labels, from the root bytes.
    fn from_root(root: &[u8; 32]) -> io::Result<FileTokenKey> {
        let derive = |label: &[u8]| -> io::Result<HmacSha256> {
            let mut root_mac = <HmacSha256 as KeyInit>::new_from_slice(root).map_err(|_| io::Error::other("the key is not valid"))?;
            root_mac.update(label);
            let derived = Zeroizing::new(<[u8; 32]>::from(root_mac.finalize().into_bytes()));
            <HmacSha256 as KeyInit>::new_from_slice(&derived[..]).map_err(|_| io::Error::other("the derived key is not valid"))
        };
        Ok(FileTokenKey { token: derive(TOKEN_LABEL)?, code: derive(CODE_LABEL)? })
    }
}

/// The MAC of `parts`, each prefixed by its length (8 bytes, big endian), so that two lists of parts with the same bytes
/// in another split give another MAC.
fn mac_over(key: &HmacSha256, parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = key.clone();
    for part in parts {
        mac.update(&u64::try_from(part.len()).unwrap_or(u64::MAX).to_be_bytes());
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

impl TokenKey for FileTokenKey {
    fn token_mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        mac_over(&self.token, parts)
    }

    fn code_mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        mac_over(&self.code, parts)
    }
}

/// Makes the key file with 32 random bytes and mode 0600, and gives the bytes. `AlreadyExists` when the file is there.
///
/// The bytes go to a temporary file of the same directory and are synced; a hard link then gives them the final name, and
/// it fails with `AlreadyExists` when another start was first. So the key file is never visible in part: a crash leaves
/// no short key file, and a start that loses the race reads a whole file.
fn create_new(path: &Path) -> io::Result<Zeroizing<[u8; 32]>> {
    let mut root = Zeroizing::new([0_u8; 32]);
    getrandom::fill(&mut root[..]).map_err(io::Error::from)?;
    let mut suffix = [0_u8; 8];
    getrandom::fill(&mut suffix).map_err(io::Error::from)?;
    let temporary = path.with_extension(format!("{}.tmp", data_encoding::HEXLOWER.encode(&suffix)));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    let placed = file.write_all(&root[..]).and_then(|()| file.sync_all()).and_then(|()| std::fs::hard_link(&temporary, path));
    let _ = std::fs::remove_file(&temporary);
    placed?;
    // The name is in the directory only after the directory is synced.
    if let Some(directory) = path.parent().filter(|directory| !directory.as_os_str().is_empty()) {
        std::fs::File::open(directory).and_then(|directory| directory.sync_all())?;
    }
    Ok(root)
}

/// Reads the key file that is there: a file (not a link) that only its owner can read, with 32 bytes.
fn read_existing(path: &Path) -> io::Result<Zeroizing<[u8; 32]>> {
    let refuse = |kind: io::ErrorKind, why: &str| io::Error::new(kind, format!("{}: {why}", path.display()));
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(refuse(io::ErrorKind::PermissionDenied, "the key file is not a plain file"));
    }
    let mut file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    // The name was a plain file when it was checked: the file that is open must be that file, not a link put there since.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let named = std::fs::symlink_metadata(path)?;
        if (named.dev(), named.ino()) != (metadata.dev(), metadata.ino()) || !named.file_type().is_file() {
            return Err(refuse(io::ErrorKind::PermissionDenied, "the key file changed while it was read"));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let directory = path.parent().filter(|directory| !directory.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        if let Some(why) = unsafe_owner_or_mode(metadata.mode(), metadata.uid(), Some(std::fs::metadata(directory)?.uid())) {
            return Err(refuse(io::ErrorKind::PermissionDenied, why));
        }
    }
    if metadata.len() != 32 {
        return Err(refuse(io::ErrorKind::InvalidData, "the key file does not hold 32 bytes"));
    }
    let mut root = Zeroizing::new([0_u8; 32]);
    file.read_exact(&mut root[..])?;
    Ok(root)
}

/// Why a key file of this mode and owner is refused, or `None`: any access for the group or others, or an owner other than
/// the owner of the data directory (a file that another user made could hold a key that user knows).
#[cfg(unix)]
fn unsafe_owner_or_mode(mode: u32, file_uid: u32, directory_uid: Option<u32>) -> Option<&'static str> {
    if mode & 0o077 != 0 {
        return Some("the key file can be read by another user: set its mode to 0600");
    }
    if directory_uid.is_some_and(|directory| directory != file_uid) {
        return Some("the key file has another owner than the data directory");
    }
    None
}

/// A source of random bytes: [`SystemBytes`] in production, a fixed list in a test.
pub trait ByteSource {
    /// The next byte.
    ///
    /// # Errors
    ///
    /// The source has no byte (the system has no random source).
    fn next_byte(&mut self) -> io::Result<u8>;
}

/// The random bytes of the system (`getrandom`), read 32 at a time. The buffer is wiped when it drops.
pub(crate) struct SystemBytes {
    buffer: Zeroizing<[u8; 32]>,
    at: usize,
}

impl SystemBytes {
    pub(crate) fn new() -> SystemBytes {
        SystemBytes { buffer: Zeroizing::new([0; 32]), at: 32 }
    }
}

impl ByteSource for SystemBytes {
    fn next_byte(&mut self) -> io::Result<u8> {
        if self.at >= self.buffer.len() {
            getrandom::fill(&mut self.buffer[..]).map_err(io::Error::from)?;
            self.at = 0;
        }
        let byte = self.buffer[self.at];
        self.at += 1;
        Ok(byte)
    }
}

/// Scripted bytes (`Pool::script_code_bytes_for_tests`): each call takes the first byte.
#[cfg(feature = "test-support")]
impl ByteSource for std::collections::VecDeque<u8> {
    fn next_byte(&mut self) -> io::Result<u8> {
        self.pop_front().ok_or_else(|| io::Error::other("the scripted bytes ended"))
    }
}

/// The digit of one random byte, or `None` for a byte that is rejected. 256 is not a multiple of 10: a byte of 250 to 255
/// would make the digits 0 to 5 more likely than the digits 6 to 9, so those six bytes are rejected, and each digit comes
/// from exactly 25 of the 250 other bytes.
#[must_use]
pub fn digit_of(byte: u8) -> Option<u8> {
    if byte >= 250 { None } else { Some(byte % 10) }
}

/// A code of `digits` digits, each from the bytes of `source` by [`digit_of`]: a rejected byte is skipped and a new byte is
/// read.
///
/// # Errors
///
/// The source has no byte.
pub fn make_code(source: &mut dyn ByteSource, digits: usize) -> io::Result<Zeroizing<String>> {
    let mut code = Zeroizing::new(String::with_capacity(digits));
    while code.len() < digits {
        if let Some(digit) = digit_of(source.next_byte()?) {
            code.push(char::from(b'0' + digit));
        }
    }
    Ok(code)
}

/// The name of the form that a MAC covers, so that a MAC of one use is no MAC of another.
const TOKEN_FORM: &[u8] = b"ferrobase-route-token";
const CODE_FORM: &[u8] = b"ferrobase-route-code";
/// The marker of the first form of a token text.
const TOKEN_HEAD: &str = "fb1";

/// The most bytes of a token text: a longer text is `invalid_token` before any work.
pub(crate) const MAX_TOKEN_BYTES: usize = 4096;
/// The most bytes of the purpose of a token or a code.
pub(crate) const MAX_PURPOSE_BYTES: usize = 64;
/// The most bytes of the subject of a token or a code.
pub(crate) const MAX_SUBJECT_BYTES: usize = 256;
/// The most bytes of the JSON text of the data of a token.
pub(crate) const MAX_DATA_BYTES: usize = 2048;
/// The shortest time to live of a token or a code: 1 s.
pub(crate) const MIN_TTL_MS: i64 = 1000;
/// The longest time to live of a token: 30 days.
pub(crate) const MAX_TOKEN_TTL_MS: i64 = 30 * 86_400_000;
/// The longest time to live of a code: 1 h.
pub(crate) const MAX_CODE_TTL_MS: i64 = 3_600_000;
/// The fewest and the most digits of a code.
pub(crate) const MIN_DIGITS: usize = 6;
pub(crate) const MAX_DIGITS: usize = 10;

/// The one message of each refusal of a token that is not the expiry: it says nothing of which check failed. The JS half
/// throws the same text for a text that is too long.
const INVALID_TOKEN: &str = "the token is not valid";

fn refusal(code: &'static str, message: &str) -> DbError {
    DbError { code, message: message.to_string(), field: None, reason: None }
}

fn invalid_token() -> DbError {
    refusal("invalid_token", INVALID_TOKEN)
}

/// The one refusal of a code that is not right, for each cause: no row, a used or expired or ended code, another purpose,
/// a wrong text, a text of a wrong shape. The JS half throws the same text for a text of a wrong shape.
pub(crate) fn invalid_code() -> DbError {
    refusal("invalid_code", "the code is not valid")
}

/// A request that the JS half should have refused (it checks first): `server_error`.
fn malformed(why: &str) -> DbError {
    refusal("server_error", &format!("the request of a token or a code is not valid: {why}"))
}

/// True for a purpose: 1 to 64 bytes of `[a-z0-9_.:-]`.
pub(crate) fn purpose_ok(purpose: &str) -> bool {
    (1..=MAX_PURPOSE_BYTES).contains(&purpose.len())
        && purpose.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.:-".contains(&byte))
}

/// True for a subject: 1 to 256 bytes.
pub(crate) fn subject_ok(subject: &str) -> bool {
    (1..=MAX_SUBJECT_BYTES).contains(&subject.len())
}

/// What `tokens.sign` asks for.
pub(crate) struct SignRequest<'a> {
    pub(crate) purpose: &'a str,
    pub(crate) subject: &'a str,
    /// The JSON text of the data.
    pub(crate) data: &'a str,
    pub(crate) ttl_ms: i64,
}

/// What a verified token holds.
pub(crate) struct Verified {
    pub(crate) subject: String,
    pub(crate) data: Value,
    pub(crate) expires_at: i64,
}

/// The token of `request`, made at `now_ms`.
///
/// # Errors
///
/// `server_error` for a value out of its limit (the JS half checks first).
pub(crate) fn sign(key: &dyn TokenKey, package: &str, request: &SignRequest<'_>, now_ms: i64) -> Result<String, DbError> {
    if !purpose_ok(request.purpose) || !subject_ok(request.subject) || request.data.len() > MAX_DATA_BYTES {
        return Err(malformed("a purpose, a subject or the data is out of its limit"));
    }
    if !(MIN_TTL_MS..=MAX_TOKEN_TTL_MS).contains(&request.ttl_ms) {
        return Err(malformed("a ttl is 1 second to 30 days"));
    }
    let data: Value = serde_json::from_str(request.data).map_err(|_| malformed("the data is not JSON"))?;
    let expires_at = now_ms.checked_add(request.ttl_ms).ok_or_else(|| malformed("the clock is at its end"))?;
    let text = |value: &str| serde_json::to_string(value).map_err(|_| malformed("a text cannot be written"));
    let payload = format!(
        "{{\"p\":{},\"s\":{},\"d\":{},\"e\":{expires_at}}}",
        text(request.purpose)?,
        text(request.subject)?,
        serde_json::to_string(&data).map_err(|_| malformed("the data cannot be written"))?
    );
    let payload = BASE64URL_NOPAD.encode(payload.as_bytes());
    let mac = key.token_mac(&[TOKEN_FORM, package.as_bytes(), payload.as_bytes()]);
    let token = format!("{TOKEN_HEAD}.{payload}.{}", BASE64URL_NOPAD.encode(&mac));
    // `verify` refuses a longer text, so a longer token could never work. The escapes of a subject or of the data can
    // make a token longer than its inputs say.
    if token.len() > MAX_TOKEN_BYTES {
        return Err(malformed(&format!("the token would be {} bytes; the most is {MAX_TOKEN_BYTES}", token.len())));
    }
    Ok(token)
}

/// Checks `text` as a token of `purpose` at `now_ms`: the shape, the MAC, the payload, the purpose and then the expiry.
///
/// # Errors
///
/// `invalid_token` (one fixed message) for each failure but the expiry; `token_expired` after the end of the token.
pub(crate) fn verify(key: &dyn TokenKey, package: &str, text: &str, purpose: &str, now_ms: i64) -> Result<Verified, DbError> {
    if text.len() > MAX_TOKEN_BYTES {
        return Err(invalid_token());
    }
    let mut parts = text.split('.');
    let (Some(TOKEN_HEAD), Some(payload), Some(mac), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(invalid_token());
    };
    let given = BASE64URL_NOPAD.decode(mac.as_bytes()).map_err(|_| invalid_token())?;
    let expected = key.token_mac(&[TOKEN_FORM, package.as_bytes(), payload.as_bytes()]);
    if !mac_eq(&expected, &given) {
        return Err(invalid_token());
    }
    let bytes = BASE64URL_NOPAD.decode(payload.as_bytes()).map_err(|_| invalid_token())?;
    let Ok(Value::Object(mut fields)) = serde_json::from_slice::<Value>(&bytes) else { return Err(invalid_token()) };
    let (Some(Value::String(made_for)), Some(Value::String(subject)), Some(data), Some(expires_at)) =
        (fields.remove("p"), fields.remove("s"), fields.remove("d"), fields.remove("e").and_then(|value| Value::as_i64(&value)))
    else {
        return Err(invalid_token());
    };
    if made_for != purpose {
        return Err(invalid_token());
    }
    if now_ms >= expires_at {
        return Err(refusal("token_expired", "the token has expired"));
    }
    Ok(Verified { subject, data, expires_at })
}

/// True for the text of a code: 6 to 10 digits `0` to `9` (ASCII only).
pub(crate) fn code_shape_ok(code: &str) -> bool {
    (MIN_DIGITS..=MAX_DIGITS).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_digit())
}

/// The keyed hash of a code, which is what the row stores.
pub(crate) fn code_hash(key: &dyn TokenKey, package: &str, id: &str, code: &str) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(key.code_mac(&[CODE_FORM, package.as_bytes(), id.as_bytes(), code.as_bytes()]))
}

#[cfg(test)]
mod tests {
    use super::{FileTokenKey, TokenKey};

    /// The uid cannot be made different without root, so the rule is checked on injected metadata.
    #[cfg(unix)]
    #[test]
    fn a_key_file_of_another_owner_or_with_group_or_other_access_is_refused() {
        use super::unsafe_owner_or_mode;
        assert_eq!(unsafe_owner_or_mode(0o100_600, 501, Some(501)), None);
        assert_eq!(unsafe_owner_or_mode(0o100_400, 501, Some(501)), None);
        assert!(unsafe_owner_or_mode(0o100_600, 0, Some(501)).unwrap().contains("another owner"));
        assert!(unsafe_owner_or_mode(0o100_600, 501, Some(0)).unwrap().contains("another owner"));
        for mode in [0o100_644, 0o100_640, 0o100_604, 0o100_660, 0o100_601, 0o100_610] {
            assert!(unsafe_owner_or_mode(mode, 501, Some(501)).unwrap().contains("another user"), "{mode:o}");
        }
    }

    #[test]
    fn the_two_keys_differ_and_a_part_that_moves_gives_another_mac() {
        let key = FileTokenKey::from_root(&[7; 32]).unwrap();
        let parts: [&[u8]; 2] = [b"ab", b"c"];
        assert_ne!(key.token_mac(&parts), key.code_mac(&parts), "the two labels give two keys");
        assert_ne!(key.token_mac(&parts), key.token_mac(&[b"a", b"bc"]), "the length of each part is in the MAC");
        assert_eq!(key.token_mac(&parts), key.token_mac(&parts));
        let other = FileTokenKey::from_root(&[8; 32]).unwrap();
        assert_ne!(key.token_mac(&parts), other.token_mac(&parts), "another root gives another key");
    }
}
