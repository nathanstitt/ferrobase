//! The backup key (ruling 3 of the plan).
//!
//! One key, three uses, each with its own sub-key from HMAC-SHA-256 (the key bytes never serve as a cipher key, a check
//! value or a name directly): the encryption of a file, the check value of a header, and the names of pool objects.

use crate::BackupError;
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use hmac::{Hmac, Mac as _};
use sha2::Sha256;
use zeroize::{Zeroize as _, Zeroizing};

/// The env name of the backup key (ruling 3).
pub const BACKUP_KEY_ENV: &str = "FERROBASE_BACKUP_KEY";

const ENCRYPT_LABEL: &[u8] = b"ferrobase/1/backup/encrypt";
const CHECK_LABEL: &[u8] = b"ferrobase/1/backup/check";
/// The label of the sub-key of the names of pool objects (the controller ruling of part 1e-6: a pool object on S3 is
/// named by a MAC of the content hash, so the bucket owner cannot see whether a known file is in the pool).
const NAME_LABEL: &[u8] = b"ferrobase/1/backup/name";

/// The backup key: 32 bytes, erased on drop. `Debug` prints `BackupKey(..)`.
///
/// The key itself is not kept: the sub-keys are made once in [`BackupKey::parse`] and each is erased on drop.
pub struct BackupKey {
    encrypt: Zeroizing<[u8; 32]>,
    // The MAC state of the name sub-key: made once, so a name has no failure path. It erases its key on drop (the
    // `zeroize` feature of `hmac`).
    name: Hmac<Sha256>,
    check: [u8; 16],
}

// Each field that holds secret bytes erases them on drop: `Zeroizing` and the MAC state of `hmac` with its `zeroize`
// feature. The check value is public by design (it is in each header).
impl zeroize::ZeroizeOnDrop for BackupKey {}

/// Why a text is not a backup key. The text is never part of the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    /// The text is not base64url with no padding.
    #[error("FERROBASE_BACKUP_KEY is not base64url with no padding")]
    NotBase64,
    /// The text does not decode to 32 bytes.
    #[error("FERROBASE_BACKUP_KEY must hold 32 bytes")]
    WrongLength,
}

impl std::fmt::Debug for BackupKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BackupKey(..)")
    }
}

/// `HMAC-SHA-256(key, text)`. HMAC takes a key of any length, so the error cannot happen; it maps to `WrongLength`
/// because this function has no panic and no other error to give.
fn mac(key: &[u8], text: &[u8]) -> Result<Zeroizing<[u8; 32]>, KeyError> {
    let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).map_err(|_| KeyError::WrongLength)?;
    mac.update(text);
    let mut digest = mac.finalize().into_bytes();
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&digest);
    digest.as_mut_slice().zeroize();
    Ok(out)
}

impl BackupKey {
    fn from_bytes(bytes: &[u8; 32]) -> Result<BackupKey, KeyError> {
        let encrypt = mac(bytes, ENCRYPT_LABEL)?;
        let name_key = mac(bytes, NAME_LABEL)?;
        let name = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(name_key.as_slice()).map_err(|_| KeyError::WrongLength)?;
        let full_check = mac(bytes, CHECK_LABEL)?;
        let mut check = [0u8; 16];
        check.copy_from_slice(&full_check[..16]);
        Ok(BackupKey { encrypt, name, check })
    }

    /// The key of a text: base64url with no padding of exactly 32 bytes.
    ///
    /// # Errors
    /// `NotBase64` when the text is not base64url with no padding, `WrongLength` when it does not hold 32 bytes. Neither
    /// error holds any part of the text.
    pub fn parse(text: &str) -> Result<BackupKey, KeyError> {
        let decoded = Zeroizing::new(BASE64URL_NOPAD.decode(text.as_bytes()).map_err(|_| KeyError::NotBase64)?);
        let mut bytes = Zeroizing::new([0u8; 32]);
        if decoded.len() != bytes.len() {
            return Err(KeyError::WrongLength);
        }
        bytes.copy_from_slice(&decoded);
        BackupKey::from_bytes(&bytes)
    }

    /// A new random key (for `backup new-key`), and its text.
    ///
    /// # Errors
    /// `Random` when the OS gives no random bytes.
    pub fn generate() -> Result<(BackupKey, Zeroizing<String>), BackupError> {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(bytes.as_mut_slice()).map_err(|_| BackupError::Random)?;
        let key = BackupKey::from_bytes(&bytes).map_err(|_| BackupError::Random)?;
        Ok((key, Zeroizing::new(BASE64URL_NOPAD.encode(bytes.as_slice()))))
    }

    /// The cipher key of the files (the sub-key of the label `ferrobase/1/backup/encrypt`).
    pub(crate) fn encryption_key(&self) -> &[u8; 32] {
        &self.encrypt
    }

    /// The check value: the first 16 bytes of HMAC-SHA-256(K, "ferrobase/1/backup/check").
    #[must_use]
    pub fn check_value(&self) -> [u8; 16] {
        self.check
    }

    /// The name of a pool object of a blob with the SHA-256 `hash` of its plain bytes: `HMAC-SHA-256` of the hash under
    /// the sub-key of the label `ferrobase/1/backup/name`, as 64 lower-case hex characters.
    #[must_use]
    pub fn pool_name(&self, hash: &[u8; 32]) -> String {
        let mut mac = self.name.clone();
        mac.update(hash);
        let mut digest = mac.finalize().into_bytes();
        let name = HEXLOWER.encode(&digest);
        digest.as_mut_slice().zeroize();
        name
    }

    /// The check value as 32 lower-case hex characters (the manifest member `keyCheck`).
    #[must_use]
    pub fn check_hex(&self) -> String {
        HEXLOWER.encode(&self.check)
    }
}
