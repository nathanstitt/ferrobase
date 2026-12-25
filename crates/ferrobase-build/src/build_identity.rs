//! The build identity of an app ([`BuildIdentity`]): the app's commit and build time, the version and commit of each
//! package of the built set, and the version of the server binary. The values come from two env names of the process
//! (a parameter, [`IdentityEnv`]) and from the files of `.git` ([`git_head`]); never from the wall clock, so the build
//! stays deterministic.
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use ferrobase_data::{AppBuild, BuildIdentity, PackageBuild, ServerBuild};

use crate::BuildError;

mod git;

pub use git::git_head;

/// The env name of the app's commit; it wins over the commit of the app's repository.
pub const BUILD_COMMIT_ENV: &str = "FERROBASE_BUILD_COMMIT";

/// The env name of the build time, in whole seconds since 1970.
pub const SOURCE_DATE_EPOCH_ENV: &str = "SOURCE_DATE_EPOCH";

/// The most bytes of `HEAD`, a `.git` file, `commondir` or a loose ref that the reader reads.
pub const GIT_SMALL_CAP: u64 = 64 * 1024;

/// The most bytes of `packed-refs` that the reader reads.
pub const PACKED_REFS_CAP: u64 = 16 << 20;

/// The largest `SOURCE_DATE_EPOCH`: 9999-12-31T23:59:59Z. Its value in milliseconds is below 2^53.
const MAX_SOURCE_DATE_EPOCH: u64 = 253_402_300_799;

/// The most digits of a `SOURCE_DATE_EPOCH`.
const MAX_EPOCH_DIGITS: usize = 12;

/// Where the commit of a package comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitSource {
    /// A local package (of the app or of the operator): the HEAD of the git repository that holds this directory.
    Repository(PathBuf),
    /// An npm package: the `gitHead` field of the `package.json` in this directory.
    PackageJson(PathBuf),
    /// A package with no commit (a Rust package of the binary).
    None,
}

/// One package of the built set, as the identity needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityPackage {
    /// The name of the package.
    pub name: String,
    /// The version of the package in the built set.
    pub version: String,
    /// Where its commit comes from.
    pub commit: CommitSource,
}

/// The values of the two env names of the identity, from the process environment ([`BUILD_COMMIT_ENV`],
/// [`SOURCE_DATE_EPOCH_ENV`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityEnv {
    /// The value of [`BUILD_COMMIT_ENV`], when set.
    pub build_commit: Option<OsString>,
    /// The value of [`SOURCE_DATE_EPOCH_ENV`], when set.
    pub source_date_epoch: Option<OsString>,
}

/// The identity of a build of the app at `app` with `packages`, the env values `env` and the server version
/// `server_version`.
///
/// # Errors
///
/// [`BuildError::InvalidBuildCommit`] for a set [`BUILD_COMMIT_ENV`] that is not 40 or 64 lower-case hex characters,
/// and [`BuildError::InvalidSourceDateEpoch`] for a set [`SOURCE_DATE_EPOCH_ENV`] that is not 1 to 12 digits with a
/// value of at most 253402300799. A commit that cannot be read is `None`, never an error.
pub fn read_build_identity(
    app: &Path,
    packages: &[IdentityPackage],
    env: &IdentityEnv,
    server_version: &str,
) -> Result<BuildIdentity, BuildError> {
    let env_commit = env.build_commit.as_deref().map(commit_of_env).transpose()?;
    let built_at = env.source_date_epoch.as_deref().map(built_at_of_env).transpose()?;
    let commit = env_commit.or_else(|| git_head(app));
    let packages: BTreeMap<String, PackageBuild> = packages
        .iter()
        .map(|package| (package.name.clone(), PackageBuild { commit: package_commit(&package.commit), version: package.version.clone() }))
        .collect();
    Ok(BuildIdentity { app: AppBuild { built_at, commit }, packages, server: ServerBuild { version: server_version.to_string() } })
}

/// Whether `text` is a commit: exactly 40 or 64 bytes of `[0-9a-f]`.
pub(crate) fn is_commit_hex(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The commit of a value of [`BUILD_COMMIT_ENV`].
fn commit_of_env(value: &OsStr) -> Result<String, BuildError> {
    value.to_str().filter(|text| is_commit_hex(text)).map(str::to_string).ok_or(BuildError::InvalidBuildCommit)
}

/// The build time in milliseconds of a value of [`SOURCE_DATE_EPOCH_ENV`].
fn built_at_of_env(value: &OsStr) -> Result<u64, BuildError> {
    value
        .to_str()
        .filter(|text| (1..=MAX_EPOCH_DIGITS).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse::<u64>().ok())
        .filter(|seconds| *seconds <= MAX_SOURCE_DATE_EPOCH)
        .and_then(|seconds| seconds.checked_mul(1000))
        .ok_or(BuildError::InvalidSourceDateEpoch)
}

/// The commit of a package from `source`; `None` when it cannot be read.
fn package_commit(source: &CommitSource) -> Option<String> {
    match source {
        CommitSource::Repository(dir) => git_head(dir),
        CommitSource::PackageJson(dir) => {
            let text = git::read_capped(&dir.join("package.json"), crate::resolve::PACKAGE_JSON_CAP)?;
            let value: serde_json::Value = ferrobase_json::from_str(&text).ok()?;
            value.get("gitHead")?.as_str().filter(|text| is_commit_hex(text)).map(str::to_string)
        }
        CommitSource::None => None,
    }
}
