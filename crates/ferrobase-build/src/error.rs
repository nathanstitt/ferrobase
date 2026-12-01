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
    /// Two route files give the same URL pattern, for example `app/notes.tsx` and `app/notes/index.tsx`,
    /// or `app/(a)/x.tsx` and `app/(b)/x.tsx`, or two layouts of one directory.
    #[error("the route files {first} and {second} are both the route {pattern}; remove or rename one of them")]
    RouteConflict {
        /// The pattern of both files.
        pattern: String,
        /// The first file, relative to the app.
        first: String,
        /// The second file, relative to the app.
        second: String,
    },
    /// Two route files differ only in the names of their dynamic segments, for example
    /// `app/notes/[id].tsx` and `app/notes/[slug].tsx`: no URL can choose between them.
    #[error("the route files {first} and {second} match the same URLs ({pattern}); use one name for the dynamic segment")]
    DynamicRouteConflict {
        /// The pattern of the first file.
        pattern: String,
        /// The first file, relative to the app.
        first: String,
        /// The second file, relative to the app.
        second: String,
    },
    /// A file under `app/` that One's router refuses, for example `+name.tsx` or `(group).tsx`.
    #[error("the route file {file} is not valid: {reason}")]
    InvalidRouteFile {
        /// The file, relative to the app.
        file: String,
        /// Why One refuses it.
        reason: String,
    },
    /// A `.web` route file has no platform-free file beside it; One's router needs both.
    #[error("the route file {file} needs the file {fallback} beside it: One's router needs a route file without a platform extension")]
    MissingPlatformFallback {
        /// The `.web` file, relative to the app.
        file: String,
        /// The file that must exist, relative to the app.
        fallback: String,
    },
    /// A route file exports no component: no default export and no export whose name starts with
    /// a capital letter (One's rule, `one/src/utils/getPageExport.ts`).
    #[error(
        "the route file {file} exports no component: every .ts and .tsx file under app/ is a route; give it a default export, or move it out of app/"
    )]
    RouteWithoutComponent {
        /// The file, relative to the app.
        file: String,
    },
    /// Web code imports a package's `server.ts` or the `ferrobase:server` module.
    #[error("{importer} imports {import}: server code cannot be imported by the app (it runs on the server only)")]
    ServerCodeImported {
        /// The importing file, relative to the app.
        importer: String,
        /// The import as written.
        import: String,
    },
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
