//! The key of a lock row (spec section 13, R2): the npm name and a [`RowKey`], so that a git row and a registry row of
//! one version, or two git rows of two commits, are two keys. Every map, set and sort of lock rows (the resolver, the
//! module tree, the trim) keys by [`RowId`], never by the version alone.

use ferrobase_data::{GitIdentity, LockRow};
use sha2::{Digest, Sha512};

use super::{Edge, EdgeTarget, NpmName};

/// The hex digits of the identity hash in the entry directory of a git row.
const GIT_DIR_HEX: usize = 16;

/// The part between the version and the hash of a git row. No npm version holds `_` (security NOTE 5: a registry
/// pre-release `1.0.0-git-<hex>` is a valid version, so `-git-` could equal the name of a git row).
const GIT_SEPARATOR: &str = "_git_";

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
/// `<dir_part>@<version>_git_<first 16 hex of sha512(identity text)>` for a git row, so that it equals no registry
/// directory and no directory of another git row.
#[must_use]
pub fn entry_dir_name(name: &NpmName, version: &str, git: Option<&GitIdentity>) -> String {
    let base = format!("{}@{version}", name.dir_part());
    match git {
        None => base,
        Some(git) => {
            let hex = data_encoding::HEXLOWER.encode(&Sha512::digest(git.text().as_bytes()));
            format!("{base}{GIT_SEPARATOR}{}", &hex[..GIT_DIR_HEX])
        }
    }
}

/// The commit part of a git source: `<sha40>`, with `::path:<p>` for a package of a subdirectory. It is the part of the
/// identity text after `#`, and the source JSON of a package from git holds it too (`sha`, `path`).
#[must_use]
pub fn git_commit_text(sha: &str, path: Option<&str>) -> String {
    match path {
        None => sha.to_owned(),
        Some(path) => format!("{sha}::path:{path}"),
    }
}

/// The name of the link `sources/<package>/<name>` of an installed package: `<version>` for a package from npm, and
/// `<version>_git_<first 16 hex of sha512(commit text)>` for a package from git ([`git_commit_text`]). Two commits of one
/// version have two links, so the plan of a move to another commit of the same version never moves the live link. The
/// commit text, not the identity, is hashed: the load of a package reads only its `_packages` row, and the identity needs
/// the forge kinds of the settings (the case of owner and repo); the commit is unique to the package.
#[must_use]
pub fn source_link_name(version: &str, git_commit: Option<&str>) -> String {
    match git_commit {
        None => version.to_owned(),
        Some(commit) => {
            let hex = data_encoding::HEXLOWER.encode(&Sha512::digest(commit.as_bytes()));
            format!("{version}{GIT_SEPARATOR}{}", &hex[..GIT_DIR_HEX])
        }
    }
}

/// [`source_link_name`] of the package version `version` of a root lock row whose git identity is `git`.
#[must_use]
pub fn identity_link_name(version: &str, git: Option<&GitIdentity>) -> String {
    let commit = git.map(|git| git_commit_text(git.sha(), git.path()));
    source_link_name(version, commit.as_deref())
}

/// True for a name that [`source_link_name`] gives: a package version, or one with `_git_<16 lower-case hex>`.
#[must_use]
pub fn is_source_link_name(name: &str) -> bool {
    let is_version = |text: &str| crate::version::PackageVersion::parse(text).is_ok();
    let git_form = name.rsplit_once(GIT_SEPARATOR).is_some_and(|(version, hex)| {
        hex.len() == GIT_DIR_HEX && hex.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) && is_version(version)
    });
    git_form || is_version(name)
}

/// The text of a row in a message: `<name>@<version>`, with ` from <identity>` for a git row.
pub(crate) fn row_label(name: &str, version: &str, git: Option<&GitIdentity>) -> String {
    match git {
        None => format!("{name}@{version}"),
        Some(git) => format!("{name}@{version} from {}", git.text()),
    }
}
