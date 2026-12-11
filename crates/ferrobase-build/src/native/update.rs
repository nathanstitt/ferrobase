//! The update id and the One.Updates manifest of a native bundle (spec `docs/specs/2026-12-07-build-5c-ota-design.md`,
//! sections 6 and 7): pure functions of `native.json`, so two servers with the same bundle write the same bytes.
//!
//! **Update id.** The first 32 hex characters (lower case) of the SHA-256 over `ferrobase-update-1\n`, the runtime
//! version and `\n`, the launch file's hash and `\n`, and for each asset in the order of the manifest its path, `\n`,
//! its hash and `\n`. The fields are joined with a line feed and have no length prefix, so each field has a grammar
//! that holds no line feed ([`check_update_fields`]); the patched launcher refuses a manifest that breaks it, so the
//! server never writes one.
use sha2::{Digest, Sha256};

use super::output::NativeManifest;
use crate::output::hex;

/// The `createdAt` of each manifest: a constant, so that the manifest is a pure function of the bundle.
pub const UPDATE_CREATED_AT: &str = "1970-01-01T00:00:00.000Z";
/// The `metadata.format` of each manifest.
pub const UPDATE_FORMAT: u32 = 1;
/// The `path` of the launch file in each manifest (the name One's launcher gives the launch file).
pub const UPDATE_LAUNCH_PATH: &str = "main.jsbundle";

/// The first line of the text that the update id hashes.
const UPDATE_ID_PREFIX: &str = "ferrobase-update-1\n";

/// A One.Updates manifest. The fields are in the order of the JSON text that [`update_manifest_json`] writes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateManifest {
    /// The update id ([`update_id_of`]).
    pub id: String,
    /// [`UPDATE_CREATED_AT`].
    pub created_at: String,
    /// The fingerprint of the bundle.
    pub runtime_version: String,
    /// The launch file, with the path [`UPDATE_LAUNCH_PATH`].
    pub launch_asset: UpdateAsset,
    /// Each other file of the bundle, sorted by the bytes of the path.
    pub assets: Vec<UpdateAsset>,
    /// The bundle id, the bytecode version and the format.
    pub metadata: UpdateMetadata,
}

/// One file of an update.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAsset {
    /// The SHA-256 of the file as base64url with no padding ([`asset_hash`]).
    pub hash: String,
    /// `assets/<hash>`, relative to the manifest.
    pub url: String,
    /// The path of the file in the bundle.
    pub path: String,
}

/// The `metadata` of a manifest: text, number and boolean values only (One's parser accepts no `null`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateMetadata {
    /// The bundle id of `native.json` (for logs).
    pub bundle_id: String,
    /// The Hermes bytecode version of the launch file; left out for plain JavaScript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytecode_version: Option<u32>,
    /// [`UPDATE_FORMAT`].
    pub format: u32,
}

/// Why a bundle gives no manifest.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum UpdateError {
    /// `native.json` has no fingerprint.
    #[error("the bundle has no fingerprint: build it with --fingerprint")]
    NoFingerprint,
    /// A path, or the runtime version, has a control character (U+0000 to U+001F, U+007F).
    #[error("the path {path:?} has a control character")]
    ControlCharacter {
        /// The field.
        path: String,
    },
    /// A hash is not the SHA-256 that the grammar wants.
    #[error("the sha256 of {path:?} is not 64 hex characters")]
    BadHash {
        /// The path of the file.
        path: String,
    },
    /// A path is not relative, or has a part that is empty, `.` or `..` (cut at each `/`).
    #[error("the path {path:?} is not a relative path with no empty, `.` or `..` part")]
    BadPath {
        /// The path.
        path: String,
    },
    /// Two assets have one path, also when the two differ only by their Unicode normal form (NFC and NFD), an asset
    /// has the path of the launch file, or a directory part of a path is the path of a file: the phone stages each file
    /// by its path.
    #[error("the path {path:?} names a file of the update that another path or the launch file names too, or a directory that is a file")]
    DuplicatePath {
        /// The path.
        path: String,
    },
}

impl UpdateError {
    /// The stable code of the error.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoFingerprint => "ota_no_fingerprint",
            Self::ControlCharacter { .. } | Self::BadHash { .. } | Self::BadPath { .. } | Self::DuplicatePath { .. } => {
                "ota_bundle_invalid"
            }
        }
    }
}

/// base64url, no padding, of the 32 bytes that `sha256_hex` names (64 lower-case hex characters, as `native.json`
/// writes them); `None` when it is not 64 lower-case hex characters.
#[must_use]
pub fn asset_hash(sha256_hex: &str) -> Option<String> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let text = sha256_hex.as_bytes();
    if text.len() != 64 {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut bytes = Vec::with_capacity(32);
    for pair in text.chunks(2) {
        bytes.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    let mut out = String::with_capacity(43);
    for group in bytes.chunks(3) {
        let n = group.iter().enumerate().fold(0usize, |n, (i, b)| n | (usize::from(*b) << (16 - 8 * i)));
        // A group of k bytes gives k + 1 characters.
        for i in 0..=group.len() {
            out.push(char::from(ALPHABET[(n >> (18 - 6 * i)) & 63]));
        }
    }
    Some(out)
}

/// Whether `hash` has the grammar of a manifest hash: exactly 43 characters of `[A-Za-z0-9_-]`.
fn is_hash(hash: &str) -> bool {
    hash.len() == 43 && hash.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn has_control(text: &str) -> bool {
    text.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

/// Checks the field grammar of an update id (section 6): the runtime version and each asset path have no control
/// character; each path is relative, and each part between two `/` is not empty, `.` or `..` (the cut is at each
/// `/`, also when a combining mark follows it); each hash is exactly 43 characters of `[A-Za-z0-9_-]`. The launcher
/// checks the same rules (`ota-vectors.json`, group `manifest`).
///
/// # Errors
///
/// The first field that breaks a rule: [`UpdateError::ControlCharacter`], [`UpdateError::BadPath`],
/// [`UpdateError::BadHash`], or [`UpdateError::DuplicatePath`] (a path that an asset before it or the launch file has,
/// or whose directory part is such a path; compared in NFC).
pub fn check_update_fields(runtime_version: &str, launch_hash: &str, assets: &[(&str, &str)]) -> Result<(), UpdateError> {
    if has_control(runtime_version) {
        return Err(UpdateError::ControlCharacter { path: runtime_version.to_string() });
    }
    if !is_hash(launch_hash) {
        return Err(UpdateError::BadHash { path: UPDATE_LAUNCH_PATH.to_string() });
    }
    let nfc = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
    let mut seen = std::collections::HashSet::from([UPDATE_LAUNCH_PATH.to_string()]);
    for (path, hash) in assets {
        if has_control(path) {
            return Err(UpdateError::ControlCharacter { path: (*path).to_string() });
        }
        if path.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
            return Err(UpdateError::BadPath { path: (*path).to_string() });
        }
        if !is_hash(hash) {
            return Err(UpdateError::BadHash { path: (*path).to_string() });
        }
        if !seen.insert(nfc.normalize(path).into_owned()) {
            return Err(UpdateError::DuplicatePath { path: (*path).to_string() });
        }
    }
    // A path whose directory part is the path of a file (`assets/x` and `assets/x/y.png`; `main.jsbundle/x.png`).
    for (path, _) in assets {
        let normal = nfc.normalize(path);
        let mut ends = normal.match_indices('/').map(|(at, _)| at);
        if ends.any(|at| seen.contains(&normal[..at])) {
            return Err(UpdateError::DuplicatePath { path: (*path).to_string() });
        }
    }
    Ok(())
}

/// The update id from its parts; `assets` are (path, hash) in the order given. The caller checks the field grammar
/// ([`check_update_fields`]): the id of fields that break it is not unique.
#[must_use]
pub fn update_id_of(runtime_version: &str, launch_hash: &str, assets: &[(&str, &str)]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(UPDATE_ID_PREFIX);
    for part in [runtime_version, launch_hash] {
        hasher.update(part);
        hasher.update("\n");
    }
    for (path, hash) in assets {
        for part in [*path, *hash] {
            hasher.update(part);
            hasher.update("\n");
        }
    }
    let mut id = hex(&hasher.finalize());
    id.truncate(32);
    id
}

/// The manifest of the bundle that `native` describes (section 7).
///
/// # Errors
///
/// [`UpdateError::NoFingerprint`] when `native.json` has no fingerprint; [`UpdateError::BadHash`] when a SHA-256 is
/// not 64 lower-case hex characters; the errors of [`check_update_fields`].
pub fn update_manifest(native: &NativeManifest) -> Result<UpdateManifest, UpdateError> {
    let runtime_version = native.fingerprint.clone().ok_or(UpdateError::NoFingerprint)?;
    let hash_of = |path: &str, sha256: &str| asset_hash(sha256).ok_or_else(|| UpdateError::BadHash { path: path.to_string() });
    let asset = |hash: String, path: &str| UpdateAsset { url: format!("assets/{hash}"), hash, path: path.to_string() };
    let mut launch = None;
    let mut assets = vec![];
    for (path, entry) in &native.files {
        if has_control(path) {
            return Err(UpdateError::ControlCharacter { path: path.clone() });
        }
        let hash = hash_of(path, &entry.sha256)?;
        if *path == native.launch {
            launch = Some(asset(hash, UPDATE_LAUNCH_PATH));
        } else {
            assets.push(asset(hash, path));
        }
    }
    // `read_native_manifest` refuses a launch file that is not listed; a manifest made in memory may lack it.
    let launch_asset = launch.ok_or_else(|| UpdateError::BadPath { path: native.launch.clone() })?;
    // A `BTreeMap<String, _>` is sorted by the bytes of the path already; the sort states the rule.
    assets.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    let pairs: Vec<(&str, &str)> = assets.iter().map(|a| (a.path.as_str(), a.hash.as_str())).collect();
    check_update_fields(&runtime_version, &launch_asset.hash, &pairs)?;
    let id = update_id_of(&runtime_version, &launch_asset.hash, &pairs);
    Ok(UpdateManifest {
        id,
        created_at: UPDATE_CREATED_AT.to_string(),
        runtime_version,
        launch_asset,
        assets,
        metadata: UpdateMetadata { bundle_id: native.bundle_id.clone(), bytecode_version: native.bytecode_version, format: UPDATE_FORMAT },
    })
}

/// The update id of the bundle that `native` describes.
///
/// # Errors
///
/// As [`update_manifest`].
pub fn update_id(native: &NativeManifest) -> Result<String, UpdateError> {
    update_manifest(native).map(|manifest| manifest.id)
}

/// The bytes that the server sends: compact JSON, the keys in the order of the structs, no line feed at the end.
#[must_use]
pub fn update_manifest_json(manifest: &UpdateManifest) -> String {
    // A struct of strings, numbers and vectors always serializes.
    serde_json::to_string(manifest).unwrap_or_default()
}
