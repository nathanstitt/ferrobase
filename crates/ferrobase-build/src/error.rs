//! The error of a build.
use std::path::PathBuf;

use rolldown_error::BatchedBuildDiagnostic;

/// Why `build_web`, `build_server_bundle` or `build_schema_bundle` failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    /// The app directory does not exist or cannot be read.
    #[error("cannot read the app directory {}", path.display())]
    AppDir {
        /// The app directory as given.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A file or directory operation on the output or a temporary directory failed.
    #[error("cannot {action} {}", path.display())]
    Io {
        /// What the build tried: `read`, `write`, `create` or `clear`.
        action: &'static str,
        /// The file or directory.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// Rolldown refused the options.
    #[error("cannot set up the bundler")]
    Bundler(#[source] BatchedBuildDiagnostic),
    /// Rolldown reported errors; each line names the file and the place.
    #[error("web build failed: {}", .0.join("; "))]
    Web(Vec<String>),
    /// Rolldown wrote no entry chunk, so `index.html` has nothing to load.
    #[error("no entry chunk in the output")]
    NoEntryChunk,
    /// Rolldown failed or warned of an unresolved import or a missing export.
    #[error("server bundle failed: {0}")]
    ServerBundle(String),
    /// A package's `schema.ts` does not exist, does not parse, imports what a schema may not import,
    /// or imports a name or a file that is not there.
    #[error("the schema {file} cannot be built: {}", reasons.join("; "))]
    SchemaBundle {
        /// The schema file, relative to the app directory.
        file: String,
        /// One line for each problem, with the file and the import that it names.
        reasons: Vec<String>,
    },
}

/// A closure for `map_err` that makes a `BuildError::Io`.
pub(crate) fn io(action: &'static str, path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> BuildError {
    let path = path.into();
    move |source| BuildError::Io { action, path, source }
}
