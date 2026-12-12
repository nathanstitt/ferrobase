//! The signing keys of the access tokens (spec section 10, "Signing keys" and "Rotation").
//!
//! Each key is a row of `_signing_keys`: an 8-character `kid`, the ed25519 public key, and the secret key wrapped with
//! the sub-key `ferrobase/1/wrap/signing-key` (table `_signing_keys`, row `kid`). The newest row that is not retired
//! signs. A rotation adds a key and retires the others at once: their secret becomes null, and their public key
//! verifies for [`RETIRED_LIFE_MS`] after the rotation (the longest life of an access token), by the clock, whether
//! or not [`SigningKeys::remove_retired`] has deleted the row yet.
use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, RwLock},
};

use data_encoding::BASE64URL_NOPAD;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use ferrobase_data::{Clock, Database, WriteError};
use zeroize::Zeroizing;

use crate::{
    error::{AuthError, AuthResult},
    random,
    secrets::{BindError, MasterKey, WrapLabel},
};

/// The table of the keys.
const TABLE: &str = "_signing_keys";

/// How long a retired key verifies: 60 minutes, the life of an impersonation token.
pub const RETIRED_LIFE_MS: i64 = 60 * 60 * 1000;

// The longest impersonation session cannot outlive a retired key (review 31, item 3).
const _: () = assert!(RETIRED_LIFE_MS >= crate::settings::IMPERSONATION_MAX_MINUTES as i64 * 60 * 1000);

/// One row of `_signing_keys`.
struct Row {
    kid: String,
    public: Vec<u8>,
    secret: Option<Vec<u8>>,
    created_at: i64,
    retired_at: Option<i64>,
}

/// A key that verifies: its public key, and when it was retired.
struct Verifier {
    key: VerifyingKey,
    retired_at: Option<i64>,
}

/// The keys in memory: the one that signs, and each that verifies (the signing key too).
struct KeySet {
    signer_kid: String,
    signer: SigningKey,
    verifiers: BTreeMap<String, Verifier>,
}

/// The signing keys of this server, loaded from `_signing_keys`.
pub struct SigningKeys {
    keys: RwLock<KeySet>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for SigningKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys = self.read();
        f.debug_struct("SigningKeys").field("signer", &keys.signer_kid).field("verifiers", &keys.verifiers.keys()).finish()
    }
}

fn storage(what: &str, error: impl fmt::Display) -> AuthError {
    AuthError::storage(format!("the signing keys cannot be {what}: {error}"))
}

/// Each row, the newest first.
fn read_rows(db: &Database) -> AuthResult<Vec<Row>> {
    // A private table: read in the auth scope (spec 5.5).
    db.auth_read(|conn| {
        conn.prepare("SELECT kid, public, secret, created_at, retired_at FROM _signing_keys ORDER BY created_at DESC, kid DESC")?
            .query_map([], |row| {
                Ok(Row { kid: row.get(0)?, public: row.get(1)?, secret: row.get(2)?, created_at: row.get(3)?, retired_at: row.get(4)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .map_err(|error| storage("read", error))
}

/// A refusal of the key binding as the error of a system write: the write rolls back, and the message stays.
fn bind_failed(error: BindError) -> WriteError {
    WriteError::Storage(error.to_string())
}

/// A new key: its row, with the secret wrapped.
fn new_row(master: &MasterKey, now: i64) -> AuthResult<Row> {
    let kid = BASE64URL_NOPAD.encode(&random::bytes::<6>()?);
    let secret = Zeroizing::new(random::bytes::<32>()?);
    let signing = SigningKey::from_bytes(&secret);
    let sealed = master.wrap_key(WrapLabel::SigningKey).seal(TABLE, kid.as_bytes(), secret.as_slice())?;
    Ok(Row { public: signing.verifying_key().to_bytes().to_vec(), secret: Some(sealed), kid, created_at: now, retired_at: None })
}

fn insert(conn: &rusqlite::Connection, row: &Row) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO _signing_keys (kid, public, secret, created_at, retired_at) VALUES (?1, ?2, ?3, ?4, NULL)",
        rusqlite::params![row.kid, row.public, row.secret, row.created_at],
    )
}

/// Writes a new signing key, wrapped with `master`, in the transaction `tx`, and returns its `kid` (the reset of spec
/// 10). The caller deletes the other keys.
///
/// # Errors
///
/// `storage` when the key cannot be made or written.
pub(crate) fn insert_new(tx: &rusqlite::Transaction<'_>, master: &MasterKey, now: i64) -> AuthResult<String> {
    let row = new_row(master, now)?;
    insert(tx, &row).map_err(|error| storage("written", error))?;
    Ok(row.kid)
}

/// The key set of the rows: the newest row that is not retired signs.
fn key_set(rows: &[Row], master: &MasterKey) -> AuthResult<KeySet> {
    let mut verifiers = BTreeMap::new();
    for row in rows {
        let public: [u8; 32] = row
            .public
            .as_slice()
            .try_into()
            .map_err(|_| AuthError::storage(format!("the public key of the signing key {} is not 32 bytes", row.kid)))?;
        let key = VerifyingKey::from_bytes(&public)
            .map_err(|_| AuthError::storage(format!("the public key of the signing key {} is not valid", row.kid)))?;
        verifiers.insert(row.kid.clone(), Verifier { key, retired_at: row.retired_at });
    }
    let Some((row, sealed)) = rows.iter().find_map(|row| match (&row.secret, row.retired_at) {
        (Some(sealed), None) => Some((row, sealed)),
        _ => None,
    }) else {
        return Err(AuthError::storage("no signing key that is not retired exists"));
    };
    let secret = master.wrap_key(WrapLabel::SigningKey).open(TABLE, row.kid.as_bytes(), sealed)?;
    let secret: Zeroizing<[u8; 32]> = Zeroizing::new(
        secret
            .as_slice()
            .try_into()
            .map_err(|_| AuthError::storage(format!("the secret of the signing key {} is not 32 bytes", row.kid)))?,
    );
    let signer = SigningKey::from_bytes(&secret);
    if verifiers.get(&row.kid).map(|verifier| verifier.key) != Some(signer.verifying_key()) {
        return Err(AuthError::storage(format!("the secret and the public key of the signing key {} do not match", row.kid)));
    }
    Ok(KeySet { signer_kid: row.kid.clone(), signer, verifiers })
}

impl SigningKeys {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, KeySet> {
        self.keys.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Loads the keys of `_signing_keys`, and makes the first key when no key that is not retired exists. The first
    /// key and the key check of `master` commit in one transaction. `clock` is the time of the retired keys and of the
    /// trim.
    ///
    /// # Errors
    ///
    /// `storage` on a database error, or when a stored key does not open with `master` or does not fit its public key.
    pub fn load(db: &Database, master: &MasterKey, clock: Arc<dyn Clock>) -> AuthResult<SigningKeys> {
        let mut rows = read_rows(db)?;
        if !rows.iter().any(|row| row.secret.is_some() && row.retired_at.is_none()) {
            let row = new_row(master, clock.now_ms())?;
            let (kid, public, secret, created_at) = (row.kid.clone(), row.public.clone(), row.secret.clone(), row.created_at);
            let binding = master.binding();
            db.system_write(Vec::new(), move |tx| {
                insert(tx, &Row { kid, public, secret, created_at, retired_at: None })?;
                binding.write(tx).map_err(bind_failed)
            })
            .map_err(|error| storage("written", error))?;
            tracing::info!(kid = %row.kid, "made the first signing key");
            rows.insert(0, row);
        }
        Ok(SigningKeys { keys: RwLock::new(key_set(&rows, master)?), clock })
    }

    /// Loads the keys again. On an error the keys in memory stay as they were.
    ///
    /// # Errors
    ///
    /// As [`SigningKeys::load`], and `storage` when no key that is not retired exists.
    pub fn reload(&self, db: &Database, master: &MasterKey) -> AuthResult<()> {
        let keys = key_set(&read_rows(db)?, master)?;
        *self.keys.write().unwrap_or_else(std::sync::PoisonError::into_inner) = keys;
        Ok(())
    }

    /// Signs `message` with the signing key: its `kid` and the signature.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> (String, [u8; 64]) {
        let keys = self.read();
        (keys.signer_kid.clone(), keys.signer.sign(message).to_bytes())
    }

    /// Signs the message that `build` makes from the `kid` of the signing key: the `kid` and the signature come from one
    /// key also while a rotation runs. Returns the message and the signature.
    pub fn sign_with(&self, build: impl FnOnce(&str) -> String) -> (String, [u8; 64]) {
        let keys = self.read();
        let message = build(&keys.signer_kid);
        let signature = keys.signer.sign(message.as_bytes()).to_bytes();
        (message, signature)
    }

    /// The `kid` of the key that signs now.
    #[must_use]
    pub fn signer_kid(&self) -> String {
        self.read().signer_kid.clone()
    }

    /// The public key of `kid`, when this server holds it.
    #[must_use]
    pub fn public_key(&self, kid: &str) -> Option<[u8; 32]> {
        self.read().verifiers.get(kid).map(|verifier| verifier.key.to_bytes())
    }

    /// True when `signature` is a signature of `message` by the key `kid`, which this server holds and which was not
    /// retired [`RETIRED_LIFE_MS`] or more ago.
    #[must_use]
    pub fn verify(&self, kid: &str, message: &[u8], signature: &[u8]) -> bool {
        let Ok(signature) = <[u8; 64]>::try_from(signature) else { return false };
        let now = self.clock.now_ms();
        let keys = self.read();
        keys.verifiers.get(kid).is_some_and(|verifier| {
            verifier.retired_at.is_none_or(|retired| now < retired.saturating_add(RETIRED_LIFE_MS))
                && verifier.key.verify_strict(message, &Signature::from_bytes(&signature)).is_ok()
        })
    }

    /// Adds a signing key and retires each other key that is not retired, in one transaction: their secret becomes
    /// null. This server signs with the new key at once; another server loads it at its next reload. Returns the new
    /// `kid`.
    ///
    /// # Errors
    ///
    /// `storage` on a database error; the keys in memory then stay as they were.
    pub fn rotate(&self, db: &Database, master: &MasterKey) -> AuthResult<String> {
        let now = self.clock.now_ms();
        let row = new_row(master, now)?;
        let kid = row.kid.clone();
        let binding = master.binding();
        db.system_write(Vec::new(), move |tx| {
            insert(tx, &row)?;
            tx.execute(
                "UPDATE _signing_keys SET retired_at = ?1, secret = NULL WHERE retired_at IS NULL AND kid <> ?2",
                rusqlite::params![now, row.kid],
            )?;
            binding.write(tx).map_err(bind_failed)
        })
        .map_err(|error| storage("rotated", error))?;
        self.reload(db, master)?;
        tracing::info!(kid = %kid, "rotated the signing key");
        Ok(kid)
    }

    /// Deletes each key that was retired [`RETIRED_LIFE_MS`] or more ago, and returns the count. A clock that went
    /// back deletes none early.
    ///
    /// # Errors
    ///
    /// `storage` on a database error.
    pub fn remove_retired(&self, db: &Database) -> AuthResult<usize> {
        let before = self.clock.now_ms().saturating_sub(RETIRED_LIFE_MS);
        db.system_write(Vec::new(), move |tx| {
            Ok(tx.execute("DELETE FROM _signing_keys WHERE retired_at IS NOT NULL AND retired_at <= ?1", [before])?)
        })
        .map(|(_, removed)| removed)
        .map_err(|error| storage("removed", error))
    }
}
