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
    /// Two route files that One's router cannot hold together: one route with other extensions or
    /// render-mode suffixes (`app/x.ts` and `app/x.tsx`, `app/about.tsx` and `app/about+ssg.tsx`, two
    /// layouts of one directory; One's development mode refuses them), or a page beside a directory
    /// of the same name with an index page or a layout (`app/notes.tsx` and `app/notes/index.tsx` or
    /// `app/notes/_layout.tsx`; One's router throws on every page at run time).
    #[error("the route files {first} and {second} are both the route {pattern}; remove or rename one of them")]
    RouteConflict {
        /// The pattern of both files.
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
    /// Web code imports a package's `server.ts` or the `ferrobase:server` module.
    #[error("{importer} imports {import}: server code cannot be imported by the app (it runs on the server only)")]
    ServerCodeImported {
        /// The importing file, relative to the app.
        importer: String,
        /// The import as written.
        import: String,
    },
    /// App code reads `process.env` or `import.meta.env` as a whole object, which the web build cannot define safely.
    #[error(
        "{file}:{line}:{column}: {object} cannot be read as a whole in the web build; name the FERROBASE_PUBLIC_ values that the browser needs, or read the rest in a server hook"
    )]
    EnvObject {
        /// The file, relative to the app.
        file: String,
        /// The line, from 1.
        line: usize,
        /// The column, from 1.
        column: usize,
        /// `process.env` or `import.meta.env`.
        object: &'static str,
    },
    /// A line of `.env`, `.env.production` that is not `NAME=value`.
    #[error("{file}:{line}: {reason}")]
    EnvFile {
        /// The file, relative to the app.
        file: String,
        /// The line, from 1.
        line: usize,
        /// What is wrong. It never holds a value.
        reason: String,
    },
    /// The app's `tsconfig.json`, or a file that it extends, cannot be read or parsed.
    #[error("cannot read the tsconfig {file}: {reason}")]
    Tsconfig {
        /// The file, relative to the app when it is inside the app.
        file: String,
        /// Why, with the line and column of a syntax error.
        reason: String,
    },
    /// A `paths` target or the `baseUrl` of the tsconfig is outside the app directory. A package that
    /// the app links through `node_modules` is not a `paths` alias: it is a normal package.
    #[error(
        "the tsconfig {file} maps {alias} to {target}, which is outside the app directory; set baseUrl and paths in the app's own tsconfig, inside the app (a tsconfig that the app extends or references cannot map outside it), and use a package in node_modules for code outside the app"
    )]
    TsconfigOutsideApp {
        /// The tsconfig file that defines the mapping, relative to the app (`../tsconfig.base.json` for an extended file outside it).
        file: String,
        /// The alias pattern, or `baseUrl`.
        alias: String,
        /// The target, relative to the app (`../shared/*`).
        target: String,
    },
    /// A CSS file has a syntax error, an `@import` that does not resolve, or a `url()` that names a
    /// file that is missing, outside the app or of a type that the build does not copy.
    #[error("{file}:{line}:{column}: {message}")]
    Css {
        /// The CSS file, relative to the app (or the package path for a file outside it).
        file: String,
        /// The line, from 1.
        line: usize,
        /// The column, from 1.
        column: usize,
        /// What is wrong.
        message: String,
    },
    /// An import that this version of the build does not support: a CSS module, a Sass, Less or Stylus
    /// file, the `?inline` or `?raw` form of a CSS file or an asset, or a file type that is no code and no asset.
    #[error("{importer} imports {import}: {reason}")]
    UnsupportedImport {
        /// The importing file, relative to the app when inside it.
        importer: String,
        /// The import as written.
        import: String,
        /// Why the build refuses it.
        reason: String,
    },
    /// An import names a file that the importer may not read (see the rule in `sources.rs`): app code
    /// that reads a file outside the app or under `node_modules` by path, or a package that reads a file
    /// outside its own root by path.
    #[error("{importer} imports {import}: the file {path} {reason}")]
    FileRefused {
        /// The importing file, relative to the app (or from its `node_modules` part).
        importer: String,
        /// The import as written; an absolute path is shown relative to the app.
        import: String,
        /// The refused file, relative to the app (or from its `node_modules` part), never absolute.
        path: String,
        /// Why.
        reason: String,
    },
    /// The app uses Tailwind or uniwind, and a package that it needs is not in its `node_modules`.
    #[error("the package {package} is not installed in the app's node_modules; install it (the build reads its files)")]
    PackageMissing {
        /// The package name.
        package: String,
    },
    /// The installed version of uniwind or tailwindcss is not the one that the build supports: the
    /// adapter depends on that version's files.
    #[error("{package} {installed} is installed, but this build supports {package} {supported} only; install {package}@{supported}")]
    UnsupportedVersion {
        /// The package name.
        package: String,
        /// The installed version (empty when its `package.json` has none).
        installed: String,
        /// The supported version.
        supported: String,
    },
    /// A Tailwind entry (a CSS file with `@import "tailwindcss"`) cannot be compiled.
    #[error("{file}: Tailwind: {reason}")]
    Tailwind {
        /// The CSS entry, relative to the app.
        file: String,
        /// What is wrong.
        reason: String,
    },
    /// The uniwind setup of the app is not valid, or uniwind's build code asked for what it does not get.
    #[error("uniwind: {reason}")]
    Uniwind {
        /// What is wrong.
        reason: String,
    },
    /// Build code in QuickJS (uniwind's) failed.
    #[error("uniwind's build code failed in step \"{step}\"")]
    BuildScript {
        /// The step that ran.
        step: &'static str,
        /// The failure.
        #[source]
        source: crate::ScriptError,
    },
    /// A file under `public/` that the build cannot copy as it is.
    #[error("public/{path}: {reason}")]
    Public {
        /// The path relative to `public/`.
        path: String,
        /// Why, and for a collision, the file on the other side.
        reason: String,
    },
    /// The output directory is not empty and holds no Ferrobase build (or a build with a file that is not its
    /// own), so the build would delete files that are not its own.
    #[error("the output directory {} is not empty and is not a Ferrobase build: {unexpected} is not one of its files; choose another directory", path.display())]
    OutputNotABuild {
        /// The output directory.
        path: PathBuf,
        /// The first path (relative to the directory) that is not part of a Ferrobase build.
        unexpected: String,
    },
    /// The output directory cannot be used: a file, a symlink, or a directory that holds or is the app.
    #[error("cannot use {} as the output directory: {reason}", path.display())]
    OutputDir {
        /// The output directory.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// The source map directory cannot be used: it is inside the output or holds it, or it holds files that
    /// are no source maps.
    #[error("cannot use {} for the source maps: {reason}", path.display())]
    SourceMapsDir {
        /// The source map directory.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// The operating system gave no random bytes for the mark of one build.
    #[error("cannot read random bytes from the operating system")]
    Random {
        /// The cause.
        source: getrandom::Error,
    },
    /// A route file has no chunk of its own in the bundle, so the manifest has no chunk for its route.
    #[error("the route {route} has no chunk of its own in the output")]
    RouteChunk {
        /// One's key of the route.
        route: String,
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
