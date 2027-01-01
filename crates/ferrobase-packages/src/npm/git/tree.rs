//! The integrity value of a git package: `ftree-sha512-<base64>`, the SHA-512 of the canonical list of the files and
//! links below its `path:` directory (decision P2, R11). Forges do not keep archive bytes stable, so the value is of the
//! tree, not of the archive.

use std::collections::BTreeMap;

use data_encoding::{BASE64, HEXLOWER};
use sha2::{Digest, Sha512};
use subtle::ConstantTimeEq;

use crate::npm::{NpmError, clip};

/// The prefix of the text form.
pub(crate) const TREE_PREFIX: &str = "ftree-sha512-";

/// The first line of the hash input; a new form of the input gets a new line.
const TREE_VERSION: &[u8] = b"ferrobase-tree-v1\n";

/// The `ftree-sha512` value of a tree: exactly one SHA-512.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TreeIntegrity([u8; 64]);

impl TreeIntegrity {
    /// Parses exactly `ftree-sha512-<standard base64 of 64 bytes>`: one value, no space, no option.
    ///
    /// # Errors
    /// `npm_metadata`.
    pub fn parse(text: &str) -> Result<TreeIntegrity, NpmError> {
        let refused = |reason: &str| NpmError::new("npm_metadata", format!("the tree integrity \"{}\" {reason}", clip(text)));
        let value = text.strip_prefix(TREE_PREFIX).ok_or_else(|| refused("does not start with ftree-sha512-"))?;
        // The decode is strict: a space, a new line, a `?` option or missing padding is not base64.
        let bytes = BASE64.decode(value.as_bytes()).map_err(|_| refused("is not one standard base64 value"))?;
        let digest: [u8; 64] = bytes.try_into().map_err(|_| refused("is not 64 bytes"))?;
        Ok(TreeIntegrity(digest))
    }

    /// The text form `ftree-sha512-<standard base64>`.
    #[must_use]
    pub fn to_text(&self) -> String {
        format!("{TREE_PREFIX}{}", BASE64.encode(&self.0))
    }

    /// The 128 lower-case hex digits: the name of the store entry.
    #[must_use]
    pub fn hex(&self) -> String {
        HEXLOWER.encode(&self.0)
    }

    /// True when `other` is the same value, compared in constant time.
    #[must_use]
    pub fn matches(&self, other: &TreeIntegrity) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl std::fmt::Debug for TreeIntegrity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hex = self.hex();
        write!(formatter, "{TREE_PREFIX}{}…", hex.get(..12).unwrap_or_default())
    }
}

/// One item of a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TreeItem {
    /// A regular file: its length and the SHA-512 of its content.
    File { len: u64, digest: [u8; 64] },
    /// A symbolic link: its target as written.
    Link { target: String },
}

/// The files and links of a tree, sorted by path bytes. Each path is relative to the `path:` directory, its parts split
/// by `/`. Directories and modes are not in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeDigest {
    items: BTreeMap<String, TreeItem>,
}

impl TreeDigest {
    /// Adds the file `path` of `len` bytes whose content has the SHA-512 `digest`.
    pub(crate) fn add_file(&mut self, path: String, len: u64, digest: [u8; 64]) {
        self.items.insert(path, TreeItem::File { len, digest });
    }

    /// Adds the link `path` to `target`.
    pub(crate) fn add_link(&mut self, path: String, target: String) {
        self.items.insert(path, TreeItem::Link { target });
    }

    /// The value of the tree. The input is `ferrobase-tree-v1\n`, then for each item in the order of its path bytes:
    /// a file `f\0<path>\0<len in decimal>\0<128 lower-case hex of its SHA-512>`, a link `l\0<path>\0<target>\0`.
    #[must_use]
    pub fn integrity(&self) -> TreeIntegrity {
        let mut hasher = Sha512::new();
        hasher.update(TREE_VERSION);
        // A `String` key sorts by its UTF-8 bytes.
        for (path, item) in &self.items {
            match item {
                TreeItem::File { len, digest } => {
                    hasher.update(b"f\0");
                    hasher.update(path.as_bytes());
                    hasher.update(b"\0");
                    hasher.update(len.to_string().as_bytes());
                    hasher.update(b"\0");
                    hasher.update(HEXLOWER.encode(digest).as_bytes());
                }
                TreeItem::Link { target } => {
                    hasher.update(b"l\0");
                    hasher.update(path.as_bytes());
                    hasher.update(b"\0");
                    hasher.update(target.as_bytes());
                    hasher.update(b"\0");
                }
            }
        }
        TreeIntegrity(hasher.finalize().into())
    }
}
