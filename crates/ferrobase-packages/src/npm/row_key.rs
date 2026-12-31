//! The key of a lock row (spec section 13, R2): the npm name and a [`RowKey`], so that a git row and a registry row of
//! one version, or two git rows of two commits, are two keys. Every map, set and sort of lock rows (the resolver, the
//! module tree, the trim) keys by [`RowId`], never by the version alone.

use ferrobase_data::{GitIdentity, LockRow};
use sha2::{Digest, Sha512};

use super::{Edge, EdgeTarget, NpmName};

/// The hex digits of the identity hash in the entry directory of a git row.
const GIT_DIR_HEX: usize = 16;

/// What tells the rows of one npm name apart.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum RowKey {
    /// A registry row: the version text (the primary-key text, ruling RL1; not `NpmVersion`, whose `Eq` ignores build
    /// metadata).
    Registry(String),
    /// A git row: its identity.
    Git(GitIdentity),
}

/// The npm name of a row and its key.
pub type RowId = (String, RowKey);

/// The key of a lock row.
#[must_use]
pub fn row_id(row: &LockRow) -> RowId {
    let key = match &row.git {
        Some(git) => RowKey::Git(git.clone()),
        None => RowKey::Registry(row.version.clone()),
    };
    (row.name.clone(), key)
}

/// The key of the row that an edge `key` reaches; `None` for an edge to the app.
#[must_use]
pub fn edge_id(key: &str, edge: &Edge) -> Option<RowId> {
    let EdgeTarget::Version(version) = &edge.to else {
        return None;
    };
    let row = match &edge.git {
        Some(git) => RowKey::Git(git.clone()),
        None => RowKey::Registry(version.clone()),
    };
    Some((edge.target(key).to_owned(), row))
}

/// The entry directory of a row below `modules/`: `<dir_part>@<version>` for a registry row, and
/// `<dir_part>@<version>-git-<first 16 hex of sha512(identity text)>` for a git row, so that it equals no registry
/// directory and no directory of another git row.
#[must_use]
pub fn entry_dir_name(name: &NpmName, version: &str, git: Option<&GitIdentity>) -> String {
    let base = format!("{}@{version}", name.dir_part());
    match git {
        None => base,
        Some(git) => {
            let hex = data_encoding::HEXLOWER.encode(&Sha512::digest(git.text().as_bytes()));
            format!("{base}-git-{}", &hex[..GIT_DIR_HEX])
        }
    }
}

/// The text of a row in a message: `<name>@<version>`, with ` from <identity>` for a git row.
pub(crate) fn row_label(name: &str, version: &str, git: Option<&GitIdentity>) -> String {
    match git {
        None => format!("{name}@{version}"),
        Some(git) => format!("{name}@{version} from {}", git.text()),
    }
}
