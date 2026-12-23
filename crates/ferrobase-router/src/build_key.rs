//! The name of a sealed build (plan 9-2, rulings 10, 28 and 48): `<id>-<16 lower hex>`, with one parser.
//!
//! The id has the form of the `buildId` of `ferrobase-build` (`crates/ferrobase-build/src/output.rs`, `build_id`): the
//! lower hex text of a SHA-256, 64 characters. The seal does not take the `buildId` that the job wrote into
//! `build.json`: it puts the hash of the sealed tree there (the Task 5 ruling on the carried finding of the Task 3b
//! review), so that a job cannot claim the name of another build. The 16 lower hex characters are the first 8 bytes of
//! the SHA-256 of the canonical JSON of the `inputs` of `build.json` ([`canonical_json`]).
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

/// The length of a build id: the lower hex text of a SHA-256.
pub const BUILD_ID_LEN: usize = 64;

/// The length of the hash of the inputs in a build key.
pub const INPUTS_HASH_LEN: usize = 16;

/// The prefix of the name of a build directory that is not sealed: `tmp-<n>`.
pub const TMP_PREFIX: &str = "tmp-";

/// The output of a build in its `builds/tmp-<n>/` (`--out builds/tmp-<n>/out`): the seal renames it to `builds/<key>/`.
/// The build writes its temp directory beside its output (`.out.building-<pid>-<n>`, so that its last step is a rename),
/// and only `tmp-<n>/` is the slot's: the slot cannot write in `builds/`.
pub const BUILD_OUT: &str = "out";

/// The first number of `tmp-<n>` that the delete of a sealed build takes for its rename out of the store; the router's
/// own build numbers stay below it.
pub const FIRST_DELETE_NUMBER: u32 = 1 << 31;

/// The most entries (files and directories) of a tree that the seal takes; a larger tree is `limit`. A build of a large
/// app has some thousands; the bound keeps the walk and the list of hashes of the seal small.
pub const MAX_SEAL_ENTRIES: usize = 200_000;

/// The largest `maxMb` of a `SealBuild` that the helper takes (64 GiB); a larger one is `limit`. The router sends
/// `builds.maxMb`, but the helper runs as root and does not let the less trusted router make it hash for ever.
pub const MAX_SEAL_MB: u64 = 65_536;

/// True when `text` has `len` characters of lower hex.
fn is_lower_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// True when `text` has the form of a `buildId` of `ferrobase-build`: 64 characters of lower hex.
#[must_use]
pub fn is_build_id(text: &str) -> bool {
    is_lower_hex(text, BUILD_ID_LEN)
}

/// The canonical JSON of `value`: the keys of each object in byte order, no space. Two documents with the same values
/// give the same text, whatever the order of their keys (the crate keeps the order of the file, `preserve_order`).
#[must_use]
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    put_canonical(value, &mut out);
    out
}

/// Appends the canonical JSON of `value` to `out`.
fn put_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                if let Some(item) = map.get(key) {
                    put_canonical(item, out);
                }
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                put_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// The name of a sealed build: `<buildId>-<16 lower hex>`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BuildKey(String);

impl BuildKey {
    /// The key of the text `text`, or `None` when it does not have the form `<buildId>-<16 lower hex>`.
    #[must_use]
    pub fn parse(text: &str) -> Option<BuildKey> {
        let (id, hash) = text.split_once('-')?;
        (is_build_id(id) && is_lower_hex(hash, INPUTS_HASH_LEN)).then(|| BuildKey(text.to_string()))
    }

    /// The key of a build with the id `build_id` (the seal gives the hash of the sealed tree) and the inputs `inputs`, or
    /// `None` when `build_id` does not have the form of a build id.
    #[must_use]
    pub fn of(build_id: &str, inputs: &Value) -> Option<BuildKey> {
        if !is_build_id(build_id) {
            return None;
        }
        let digest = Sha256::digest(canonical_json(inputs).as_bytes());
        let hash: String = digest.iter().take(INPUTS_HASH_LEN / 2).map(|byte| format!("{byte:02x}")).collect();
        Some(BuildKey(format!("{build_id}-{hash}")))
    }

    /// The key as text: the name of its directory in `builds/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The id part of the key: the hash of the sealed tree.
    #[must_use]
    pub fn tree_id(&self) -> &str {
        self.0.get(..BUILD_ID_LEN).unwrap_or_default()
    }
}

impl fmt::Debug for BuildKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BuildKey({})", self.0)
    }
}

impl fmt::Display for BuildKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for BuildKey {
    type Error = String;

    fn try_from(text: String) -> Result<BuildKey, String> {
        BuildKey::parse(&text).ok_or_else(|| "not a build key: <64 lower hex>-<16 lower hex>".to_string())
    }
}

impl From<BuildKey> for String {
    fn from(key: BuildKey) -> String {
        key.0
    }
}

/// The name of a directory of `builds/` (ruling 48): a sealed build, or a build that is not sealed (`tmp-<n>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum BuildName {
    /// A sealed build.
    Key(BuildKey),
    /// The output directory of the build number `n`, before its seal.
    Tmp(u32),
}

impl BuildName {
    /// The name of the text `text` (`tmp-<n>` or a build key), or `None` for another text.
    #[must_use]
    pub fn parse(text: &str) -> Option<BuildName> {
        match text.strip_prefix(TMP_PREFIX) {
            Some(number) => crate::helper::checks::parse_number(number).map(BuildName::Tmp),
            None => BuildKey::parse(text).map(BuildName::Key),
        }
    }

    /// The name of the directory in `builds/`.
    #[must_use]
    pub fn dir_name(&self) -> String {
        match self {
            BuildName::Key(key) => key.as_str().to_string(),
            BuildName::Tmp(n) => format!("{TMP_PREFIX}{n}"),
        }
    }
}

impl TryFrom<String> for BuildName {
    type Error = String;

    fn try_from(text: String) -> Result<BuildName, String> {
        BuildName::parse(&text).ok_or_else(|| "not a build name: tmp-<n> or a build key".to_string())
    }
}

impl From<BuildName> for String {
    fn from(name: BuildName) -> String {
        name.dir_name()
    }
}

/// A sealed build (ruling 48): its key, and the build id and the inputs of its `build.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedBuild {
    /// The key: the name of the directory in `builds/`.
    pub key: BuildKey,
    /// The `buildId` that the job wrote into `build.json`: information only, the key does not take it.
    pub build_id: String,
    /// The `inputs` of `build.json` (`null` when absent).
    pub inputs: Value,
}
