//! The error of a build.
use std::path::PathBuf;

use rolldown_error::BatchedBuildDiagnostic;

/// Why `build_web` or `build_server_bundle` failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    #[error("cannot read the app directory {}", path.display())]
    AppDir { path: PathBuf, source: std::io::Error },
    /// A file or directory operation on the output or a temporary directory failed.
    #[error("cannot {action} {}", path.display())]
    Io { action: &'static str, path: PathBuf, source: std::io::Error },
    #[error("cannot set up the bundler")]
    Bundler(#[source] BatchedBuildDiagnostic),
    /// Rolldown reported errors; each line names the file and the place.
    #[error("web build failed: {}", .0.join("; "))]
    Web(Vec<String>),
    #[error("no entry chunk in the output")]
    NoEntryChunk,
    /// Rolldown failed or warned of an unresolved import or a missing export.
    #[error("server bundle failed: {0}")]
    ServerBundle(String),
}

/// A closure for `map_err` that makes a `BuildError::Io`.
pub(crate) fn io(action: &'static str, path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> BuildError {
    let path = path.into();
    move |source| BuildError::Io { action, path, source }
}
