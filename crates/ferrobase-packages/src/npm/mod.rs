//! The npm source of packages: names, versions, ranges and specs; the integrity of a tarball or a git tree, their safe
//! unpack and the store of unpacked tarballs and trees; the registry client; the dependency resolver and the edges of a lock row; the module tree
//! that the builds walk.

mod deps;
mod edge;
#[cfg(feature = "test-support")]
pub mod fake;
pub mod git;
mod integrity;
mod modules;
mod name;
mod packument;
#[cfg(feature = "test-support")]
pub mod rawtar;
mod registry;
pub mod row_key;
mod semver;
mod spec;
pub mod store;
mod tarball;

pub use deps::{AppPin, DepsInput, DepsRefusal, DepsRoot, Metadata, Resolved, resolve_deps};
pub use edge::{Edge, EdgeTarget, edges_json, parse_edges};
pub use integrity::{Integrity, RowIntegrity};
pub use modules::{LinkFn, MODULE_TREE_MARKER, MaterializeReport, Modules, ModulesError};
pub use name::{NpmName, parse_scope};
pub use packument::{Packument, Platform, VersionMeta};
pub use registry::{FetchError, HttpRegistry, MAX_PACKUMENT_BYTES, Registry, RegistrySettings, host_token_key};
pub use row_key::{
    RowId, RowKey, edge_id, entry_dir_name, git_commit_text, identity_link_name, is_source_link_name, row_id, source_link_name,
};
pub use semver::{NpmRange, NpmVersion};
pub use spec::{DepSpec, InstallSpec, Request};
pub use store::{Store, StoreError, TrimReport};
pub use tarball::{GitUnpack, TarballError, UnpackLimits, UnpackReport};

/// The longest piece of input that an error message holds, in characters.
const CLIP_CHARS: usize = 120;

/// A refusal of the npm layer: a public code (ruling 24) and a message with no secret and no unclipped input.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct NpmError {
    /// The public code, for example `npm_name`.
    pub code: &'static str,
    /// The text for the operator.
    pub message: String,
}

impl NpmError {
    /// An error with `code` and `message`.
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> NpmError {
        NpmError { code, message: message.into() }
    }
}

/// `text` cut at 120 characters and escaped, so an error message never holds unclipped or raw input.
pub(crate) fn clip(text: &str) -> String {
    let mut clipped: String = text.chars().take(CLIP_CHARS).flat_map(char::escape_debug).collect();
    if text.chars().nth(CLIP_CHARS).is_some() {
        clipped.push_str("...");
    }
    clipped
}
