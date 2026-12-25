//! The manifest of a set and the set id (rulings 7, 10 and 12 of the plan).
//!
//! Each name that a manifest or a list gives is checked by its form before a path is built from it: a set id, a part name,
//! a hash. No text of a bad input goes into an error.

use crate::BackupError;
use data_encoding::HEXLOWER;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest as _, Sha256};

/// The most bytes of a manifest.
pub const MANIFEST_MAX_BYTES: usize = 64 * 1024;
/// The most parts of a set.
const MAX_PARTS: usize = 64;
/// The most bytes of the text members of a manifest.
const MAX_TEXT: usize = 128;
/// The length of a backup owner id: 16 bytes as lower-case hex.
pub const OWNER_HEX: usize = 32;

/// Whether `text` is a backup owner id: 32 lower-case hex characters.
#[must_use]
pub fn is_owner_id(text: &str) -> bool {
    is_lower_hex(text, OWNER_HEX)
}

/// The kind of a set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Made before a start that runs a pending migration.
    PreMigration,
    /// Made by the schedule.
    Scheduled,
    /// Made by `backup now`.
    Manual,
}

impl Kind {
    /// The text of the kind: `pre-migration`, `scheduled` or `manual`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::PreMigration => "pre-migration",
            Kind::Scheduled => "scheduled",
            Kind::Manual => "manual",
        }
    }

    /// The kind of a text, or `None`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Kind> {
        [Kind::PreMigration, Kind::Scheduled, Kind::Manual].into_iter().find(|kind| kind.as_str() == text)
    }
}

/// The id of a set: `<UTC time>-<kind>-<8 hex>` (ruling 7). The only way to make one is a form check, so no id holds a
/// separator or a dot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SetId {
    text: String,
    // Kept from the form check, so `kind` needs no second parse and has no fallback.
    kind: Kind,
}

/// `YYYYMMDDTHHMMSSZ` of `at_ms`; `BadName` before 1970 or after the year 9999.
pub(crate) fn stamp_of(at_ms: i64) -> Result<String, BackupError> {
    if at_ms < 0 {
        return Err(BackupError::BadName);
    }
    let days = at_ms.div_euclid(86_400_000);
    let seconds = at_ms.rem_euclid(86_400_000) / 1000;
    let (year, month, day) = civil_from_days(days);
    if !(0..=9999).contains(&year) {
        return Err(BackupError::BadName);
    }
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    Ok(format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z"))
}

impl SetId {
    /// A new id at `at_ms` (ruling 7).
    ///
    /// # Errors
    /// The time is before 1970 or after the year 9999 (`BadName`), or the OS gave no random bytes (`Random`).
    pub fn new(at_ms: i64, kind: Kind) -> Result<SetId, BackupError> {
        let stamp = stamp_of(at_ms)?;
        let mut random = [0_u8; 4];
        getrandom::fill(&mut random).map_err(|_| BackupError::Random)?;
        Ok(SetId { text: format!("{stamp}-{}-{}", kind.as_str(), HEXLOWER.encode(&random)), kind })
    }

    /// The id of a text that has the form of ruling 7; `None` else.
    #[must_use]
    pub fn parse(text: &str) -> Option<SetId> {
        let bytes = text.as_bytes();
        let stamp = bytes.get(..16)?;
        let stamp_ok = stamp.iter().enumerate().all(|(index, byte)| match index {
            8 => *byte == b'T',
            15 => *byte == b'Z',
            _ => byte.is_ascii_digit(),
        });
        let rest = text.get(16..)?.strip_prefix('-')?;
        let (kind, random) = rest.rsplit_once('-')?;
        let kind = Kind::parse(kind)?;
        (stamp_ok && is_lower_hex(random, 8)).then(|| SetId { text: text.to_string(), kind })
    }

    /// The text of the id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The kind in the id.
    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }
}

/// The year, month (1-12) and day of the month of a day count since 1970-01-01 (the algorithm of Howard Hinnant). It is
/// the `civil_from_days` of `crates/ferrobase-config/src/cron_spec.rs`, copied so that this crate needs no date crate.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = u32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 }).unwrap_or(1);
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// One part of a set in the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartEntry {
    /// `db.sqlite`, `blobs.txt` or `parts/<name>`.
    pub name: String,
    /// The length of the plain file.
    pub bytes: u64,
    /// The SHA-256 of the plain file, 64 lower-case hex characters.
    pub sha256: String,
    /// The count of lines, for `blobs.txt` only.
    pub count: Option<u64>,
}

/// The manifest, format 1 (ruling 10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// The id of the set.
    pub id: SetId,
    /// Its kind.
    pub kind: Kind,
    /// The time in ms since the epoch, UTC.
    pub at: i64,
    /// The version of the binary.
    pub binary: String,
    /// The schema version that the server serves, when it loaded an app.
    pub schema_version: Option<String>,
    /// The `database_id` of the copy, 16 lower-case hex characters. Information only: a data step, an unclean stop and
    /// `ferrobase data new-id` replace it, so no rule of a target uses it.
    pub database_id: String,
    /// The backup owner id of the deployment that made the set, 32 lower-case hex characters: the owner of the target,
    /// which the prune compares.
    pub owner: String,
    /// Whether the files of the target are encrypted.
    pub encrypted: bool,
    /// The check value of the key, 32 lower-case hex characters, for an encrypted set.
    pub key_check: Option<String>,
    /// The parts.
    pub parts: Vec<PartEntry>,
    /// The bytes of the blobs that this set copied to the pool (a blob that the pool had already is not counted).
    pub blob_bytes: u64,
}

/// The JSON form. The order of the fields is the order of ruling 10.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Wire {
    format: u64,
    id: String,
    kind: String,
    at: i64,
    binary: String,
    #[serde(deserialize_with = "member")]
    schema_version: Option<String>,
    database_id: String,
    owner: String,
    encrypted: bool,
    #[serde(deserialize_with = "member")]
    key_check: Option<String>,
    parts: Vec<PartWire>,
    blob_bytes: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartWire {
    name: String,
    bytes: u64,
    sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<u64>,
}

/// A member that may be `null` and may not be missing: with a `deserialize_with`, serde gives a missing member as an
/// error, not as `None`.
fn member<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

/// Whether `text` is exactly `length` lower-case hex characters. The one check of hashes, ids and pool directories.
pub(crate) fn is_lower_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_plain_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_TEXT && text.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

impl Manifest {
    /// The JSON bytes, members in the order of ruling 10.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let wire = Wire {
            format: 1,
            id: self.id.as_str().to_string(),
            kind: self.kind.as_str().to_string(),
            at: self.at,
            binary: self.binary.clone(),
            schema_version: self.schema_version.clone(),
            database_id: self.database_id.clone(),
            owner: self.owner.clone(),
            encrypted: self.encrypted,
            key_check: self.key_check.clone(),
            parts: self
                .parts
                .iter()
                .map(|part| PartWire { name: part.name.clone(), bytes: part.bytes, sha256: part.sha256.clone(), count: part.count })
                .collect(),
            blob_bytes: self.blob_bytes,
        };
        // A struct of strings and numbers always serializes.
        serde_json::to_vec(&wire).unwrap_or_default()
    }

    /// The manifest of bytes, with each check of ruling 10 (at most 64 KiB).
    ///
    /// # Errors
    /// `BackupError::BadManifest` for each fault. The text of the input is never kept.
    pub fn parse(bytes: &[u8]) -> Result<Manifest, BackupError> {
        if bytes.len() > MANIFEST_MAX_BYTES {
            return Err(BackupError::BadManifest);
        }
        let wire: Wire = ferrobase_json::from_slice(bytes).map_err(|_| BackupError::BadManifest)?;
        let checked = Manifest::check(wire);
        checked.ok_or(BackupError::BadManifest)
    }

    fn check(wire: Wire) -> Option<Manifest> {
        let id = SetId::parse(&wire.id)?;
        let kind = Kind::parse(&wire.kind)?;
        let key_check_ok = match &wire.key_check {
            Some(check) => wire.encrypted && is_lower_hex(check, 32),
            None => !wire.encrypted,
        };
        let schema_ok = wire.schema_version.as_deref().is_none_or(is_plain_text);
        let parts = Manifest::check_parts(wire.parts)?;
        let valid = wire.format == 1
            && id.kind() == kind
            && stamp_of(wire.at).is_ok_and(|stamp| id.as_str().starts_with(&stamp))
            && is_plain_text(&wire.binary)
            && schema_ok
            && is_lower_hex(&wire.database_id, 16)
            && is_lower_hex(&wire.owner, OWNER_HEX)
            && key_check_ok;
        valid.then_some(Manifest {
            id,
            kind,
            at: wire.at,
            binary: wire.binary,
            schema_version: wire.schema_version,
            database_id: wire.database_id,
            owner: wire.owner,
            encrypted: wire.encrypted,
            key_check: wire.key_check,
            parts,
            blob_bytes: wire.blob_bytes,
        })
    }

    fn check_parts(wire: Vec<PartWire>) -> Option<Vec<PartEntry>> {
        if wire.is_empty() || wire.len() > MAX_PARTS {
            return None;
        }
        let mut parts: Vec<PartEntry> = Vec::with_capacity(wire.len());
        for part in wire {
            let valid = part_name_is_valid(&part.name)
                && is_lower_hex(&part.sha256, 64)
                && (part.count.is_some() == (part.name == "blobs.txt"))
                && !parts.iter().any(|seen| seen.name == part.name);
            if !valid {
                return None;
            }
            parts.push(PartEntry { name: part.name, bytes: part.bytes, sha256: part.sha256, count: part.count });
        }
        let has = |name: &str| parts.iter().any(|part| part.name == name);
        (has("db.sqlite") && has("blobs.txt")).then_some(parts)
    }

    /// The entry of a part name.
    #[must_use]
    pub fn part(&self, name: &str) -> Option<&PartEntry> {
        self.parts.iter().find(|part| part.name == name)
    }
}

/// The text of a seal for the stored bytes of a manifest: `sha256:<hex>` and a newline.
#[must_use]
pub fn seal_text(manifest_bytes: &[u8]) -> String {
    format!("sha256:{}\n", HEXLOWER.encode(&Sha256::digest(manifest_bytes)))
}

/// Whether a part name has a permitted form: `db.sqlite`, `blobs.txt`, `missing.txt` (the blobs that a set with blobs could
/// not read, task 5 of part 4c), or `parts/<name>` (ruling 12).
#[must_use]
pub fn part_name_is_valid(name: &str) -> bool {
    match name.strip_prefix("parts/") {
        Some(short) => short_part_name_is_valid(short),
        None => name == "db.sqlite" || name == "blobs.txt" || name == "missing.txt",
    }
}

/// `^[a-z][a-z0-9_-]{0,31}$`: the name of a registered part.
pub(crate) fn short_part_name_is_valid(name: &str) -> bool {
    let bytes = name.as_bytes();
    let Some((first, rest)) = bytes.split_first() else { return false };
    first.is_ascii_lowercase()
        && rest.len() < 32
        && rest.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'-')
}
