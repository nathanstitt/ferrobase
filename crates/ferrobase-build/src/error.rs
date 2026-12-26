//! The error of a build.
use std::path::PathBuf;

use rolldown_error::BatchedBuildDiagnostic;

use crate::diagnostic::Diagnostic;
use crate::react_compiler::ReactCompilerReport;

/// The facts of `BuildError::ServerCrossPackageImport` (boxed there: the error type stays small).
#[derive(Debug)]
pub struct CrossPackageImport {
    /// The importing file, as an error names it.
    pub importer: String,
    /// The import as written; for a file that the package reaches through another file, the file reached.
    pub import: String,
    /// The package whose server code reaches the file.
    pub package: String,
    /// The package that owns the file.
    pub other: String,
}

/// The facts of an import by npm name that the rule of spec 14.4.3 refuses (boxed in its variant).
#[derive(Debug)]
pub struct PackageImportFacts {
    /// The importing file, as an error names it.
    pub importer: String,
    /// The import as written.
    pub import: String,
    /// The importing package; `the app` for a file of the shell.
    pub package: String,
    /// The package that the import names: its package name, or its npm name when the map has no package of it.
    pub peer: String,
}

/// The facts of `BuildError::PackageExportMissing` (boxed there).
#[derive(Debug)]
pub struct ExportMissing {
    /// The importing file, as an error names it.
    pub importer: String,
    /// The import as written.
    pub import: String,
    /// The package that the import names.
    pub peer: String,
    /// The entry that the import asks for: `.` or `./…`.
    pub entry: String,
    /// The member of the entry that the importer uses and the entry does not export; `None` for a missing entry.
    pub member: Option<String>,
    /// The line and column of the use of the member, from 1; `None` for a missing entry.
    pub at: Option<(usize, usize)>,
}

/// The facts of `BuildError::PackageImportOptionalForm` (boxed there).
#[derive(Debug)]
pub struct OptionalForm {
    /// The importing file, as an error names it.
    pub importer: String,
    /// The import as written.
    pub import: String,
    /// The line of the import, from 1.
    pub line: usize,
    /// The column of the import, from 1.
    pub column: usize,
    /// The form, in words: `a named import`, `import * as`, `export *`, `import()`, ….
    pub form: String,
}

/// The facts of `BuildError::PackageImportOptionalUse` (boxed there).
#[derive(Debug)]
pub struct OptionalUse {
    /// The importing file, as an error names it.
    pub importer: String,
    /// The import as written.
    pub import: String,
    /// The default binding of the import.
    pub binding: String,
    /// The line of the use, from 1.
    pub line: usize,
    /// The column of the use, from 1.
    pub column: usize,
    /// The text of the expression that uses the binding, shortened.
    pub form: String,
}

/// Why a native module of a package is missing (`BuildError::NativeModuleMissing`, ruling 13 of plan 4e).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeModuleReason {
    /// No `dependencies`, `peerDependencies` or `devDependencies` of the app's `package.json` lists the module.
    NotListed,
    /// The app lists the module, and its `node_modules` does not have it.
    NotInstalled,
}

impl NativeModuleReason {
    /// The reason as a text: `not_listed` or `not_installed`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            NativeModuleReason::NotListed => "not_listed",
            NativeModuleReason::NotInstalled => "not_installed",
        }
    }

    /// What is wrong and what to do, after "which".
    fn text(self) -> &'static str {
        match self {
            NativeModuleReason::NotListed => {
                "the app's package.json does not list in dependencies, peerDependencies or devDependencies; add it and build the store binary again"
            }
            NativeModuleReason::NotInstalled => "the app's node_modules does not have; install it and build the store binary again",
        }
    }
}

/// Why `build_web`, `build_server_bundle_with_files` or `build_schema_bundle` failed.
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
    /// Rolldown, or the build's own checks of the imports, reported errors: a syntax error, an import that
    /// does not resolve, a missing export. Each one has its code, file, line and column.
    #[error("web build failed: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Web(Vec<Diagnostic>),
    /// The web bundle failed and the server module failed too. The diagnostics are those of `web`, then those
    /// of `server`, so that one run shows the errors of the two parts.
    #[error("{web}; {server}")]
    WebAndServer {
        /// The error of the web bundle.
        web: Box<BuildError>,
        /// The error of the server module.
        server: Box<BuildError>,
    },
    /// The caller cancelled the build (`BuildOptions::cancel`) before it changed the output. The output is as it was.
    #[error("the build was cancelled; the output is as it was")]
    Cancelled,
    /// Rolldown wrote no entry chunk, so `index.html` has nothing to load.
    #[error("no entry chunk in the output")]
    NoEntryChunk,
    /// Rolldown failed or warned of an unresolved import or a missing export in the server code.
    #[error("server bundle failed: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    ServerBundle(Vec<Diagnostic>),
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
    /// A route of the shell at the mount of a package that mounts routes (ruling 6), or a package whose name a path of
    /// the core already holds (ruling 58).
    #[error("route_conflict_package: {file} {reason}")]
    RouteConflictPackage {
        /// The package.
        package: String,
        /// The route file of the shell, or the routes directory of the package (ruling 58), relative to the app.
        file: String,
        /// What is wrong with the file: the text after the file name in the message.
        reason: String,
    },
    /// A `hooks.after` call whose function the build cannot fingerprint (plan g88, ruling B and fix round 2).
    #[error("after_hook_function: {file}:{line}:{column}: {reason}")]
    AfterHookFunction {
        /// The file of the call, relative to the app.
        file: String,
        /// The line of the argument, from 1.
        line: usize,
        /// The column of the argument, from 1.
        column: usize,
        /// What is wrong, with the words of the fix.
        reason: String,
    },
    /// A package has `client.publicRoutes`, and the app's `package.json` has no `ferrobase.packageRoutes.publicDir` to
    /// mount them below (ruling 3 of plan package-mounts): a public page must not get the session layouts by accident.
    #[error(
        "route_public_dir_missing: the package {package} has client.publicRoutes, but the app's package.json has no ferrobase.packageRoutes.publicDir; add one (\"p\") or remove the public routes"
    )]
    RoutePublicDirMissing {
        /// The package.
        package: String,
    },
    /// A native module that a package needs (spec 14.3, ruling 13) is not in the app's `package.json` or is not
    /// installed.
    #[error("native_module_missing: the package {package} needs the native module {module}, which {}", reason.text())]
    NativeModuleMissing {
        /// The package that needs the module.
        package: String,
        /// The module.
        module: String,
        /// Not listed or not installed.
        reason: NativeModuleReason,
    },
    /// The app's `package.json` is not a JSON object, so the build cannot read the modules that it lists.
    #[error("package.json: {reason}")]
    AppPackageJson {
        /// What is wrong.
        reason: String,
    },
    /// `ferrobase.packageRoutes` of the app's `package.json` is not an object of route directories that the packages
    /// can mount below (ruling 4 of plan package-mounts). The load gives the same code as a `ManifestError`.
    #[error("app_package_routes: package.json: {reason}")]
    AppPackageRoutes {
        /// The JSON path of the bad value: `ferrobase.packageRoutes`, or `ferrobase.packageRoutes.<key>`.
        field: String,
        /// What is wrong: at most 40 characters of a bad part, escaped.
        reason: String,
    },
    /// The app installs a Rust package whose client parts are in a companion npm package that the app does not have
    /// (plan 4e, rulings 3 and 39).
    #[error(
        "rust_client_missing: the package {package} has client parts in the npm package {npm}, which is not installed; add it to package.json"
    )]
    RustClientMissing {
        /// The Rust package.
        package: String,
        /// The npm name of its companion.
        npm: String,
    },
    /// A client build resolved two copies of one package of which it has one copy (React and its renderers, the client,
    /// TanStack DB): two roots (an npm package that holds its own copy, for example; each copy is named by its link path
    /// relative to the app), or two or more files of one entry (a `require()` and an `import` of a dual package, or a
    /// tsconfig alias to one of its files; each file is named with its importers, all in the order of their names).
    #[error(
        "client_package_two_copies: the build has two copies of {package}: {copies} (imported by {importer}); a client build has one copy of React, the client and TanStack DB: remove the second copy"
    )]
    ClientPackageTwoCopies {
        /// The npm name.
        package: String,
        /// The copy that the build resolved first and the other copy: `<first> and <second>`; for files of one entry,
        /// `<file A> (imported by <importers of A>) and … and <last file>` (one field, so that the error type stays small).
        copies: String,
        /// The file whose import resolved to the other copy; for files of one entry, the importers of the last file (at
        /// most five, then how many more).
        importer: String,
    },
    /// The lookup of a client build finds a Rust package's companion at another place than the load of the app found it:
    /// the install changed in between. The build does not read the old place.
    #[error(
        "rust_client_moved: the npm package {npm} of the package {package} is now at another place than when the packages were read (the install changed); build again"
    )]
    RustClientMoved {
        /// The Rust package.
        package: String,
        /// The npm name of its companion.
        npm: String,
    },
    /// The directory of a Rust package's companion is the app, holds the app, or is, holds or is inside the directory of
    /// another package: a companion is a directory of its own.
    #[error(
        "rust_client_dir: the companion npm package of the package {package} leads to a directory that is or holds {other}, or is inside it; a companion must be a directory of its own"
    )]
    RustClientDir {
        /// The Rust package.
        package: String,
        /// `the app`, or the name of the other package.
        other: String,
    },
    /// The `routes`, `publicRoutes` or `help` of a Rust package's client part is not a directory inside its companion
    /// (ruling 39).
    #[error(
        "rust_client_path: the {field} directory of the package {package} is not a directory inside its companion npm package; publish the companion with it, or remove it from the decl"
    )]
    RustClientPath {
        /// The Rust package.
        package: String,
        /// `routes`, `publicRoutes` or `help`.
        field: &'static str,
    },
    /// A file under `app/` that One's router refuses, for example `+name.tsx` or `(group).tsx`.
    #[error("the route file {file} is not valid: {reason}")]
    InvalidRouteFile {
        /// The file, relative to the app.
        file: String,
        /// Why One refuses it.
        reason: String,
    },
    /// A route file with a platform suffix (`.web`, `.native`, `.ios`, `.android`) has no platform-free
    /// file beside it; One's router needs both.
    #[error("the route file {file} needs the file {fallback} beside it: One's router needs a route file without a platform extension")]
    MissingPlatformFallback {
        /// The file with the platform suffix, relative to the app.
        file: String,
        /// The file that must exist, relative to the app.
        fallback: String,
    },
    /// Bundled server code imports a Node built-in module (spec 5.3): a specifier that starts with `node:`, or a
    /// name of Node's built-in list that no package of `node_modules` has.
    #[error(
        "the server bundle imports the Node built-in module {module}{} (import chain: {}); server code runs in Ferrobase's runtime, which has no Node built-ins and no polyfills",
        package.as_ref().map_or_default(|p| format!(" in the package {p}")),
        chain.join(" > ")
    )]
    ServerNodeBuiltin {
        /// The import as written (`node:fs`, `fs`).
        module: String,
        /// The npm package of the importing module; `None` when app code imports it.
        package: Option<String>,
        /// The first import chain: from the entry file of the app to the importing module, each file as an error names it.
        chain: Vec<String>,
    },
    /// A package of the server bundle has a native addon (spec 5.3): one of the five checks found it.
    #[error(
        "the package {package} of the server bundle has a native addon (check: {check}; import chain: {}); server code runs in Ferrobase's runtime, which cannot load a native addon",
        chain.join(" > ")
    )]
    ServerNativeAddon {
        /// The npm package (`app` for app code that imports a `.node` file).
        package: String,
        /// The check that found the addon: `import`, `file`, `binding.gyp`, `prebuilds`, `gypfile` or
        /// `dependency:<name>`.
        check: &'static str,
        /// The first import chain: from the entry file of the app to the first module of the package.
        chain: Vec<String>,
    },
    /// An import that would stay in the server module as an import of another module: a URL, or any specifier but
    /// `ferrobase:server`. The runtime loads no other module and the server has no network. A `data:` URL is refused
    /// too: Rolldown would bundle its text, and the imports inside it would skip the rules of the server bundle.
    #[error(
        "the server bundle imports {import} (import chain: {}), which would stay an import of the server module; the runtime gives only ferrobase:server, so bundle the code from a file of the app or of node_modules",
        chain.join(" > ")
    )]
    ServerExternalImport {
        /// The import as written.
        import: String,
        /// The first import chain: from the entry file of the app to the importing module; the output module
        /// (`server/<file>`) when the map names no source file. Never empty.
        chain: Vec<String>,
    },
    /// A call of `require` stays in the server module outside a `try` block of its function: a computed name, or a
    /// module that Rolldown did not bundle. The runtime has no `require`, so the call always throws.
    #[error(
        "the server bundle calls {call} outside a try block (import chain: {}); the server runtime has no require, so the call always throws; import the module by a static name, or put the call in a try block if the module is optional",
        chain.join(" > ")
    )]
    ServerRequire {
        /// `require("<name>")`, or `require() of a computed value`.
        call: String,
        /// The import chain to the module with the call, from the source map; empty when the map names no source.
        chain: Vec<String>,
    },
    /// A module of the server bundle imports a value from a schema module (`@ferrobase/client/schema` or a
    /// `packages/<package>/schema.ts`). Only the form `import type { … }` is removed before the check: an inline
    /// `import { type X }` keeps a bare import of the module (`only_remove_type_imports`), so it is refused too.
    #[error(
        "{importer} imports {import}: server code cannot import a value from a schema module; import the filter builders from @ferrobase/client/filter, and import the types of a schema with `import type {{ … }} from`, not with `import {{ type … }}`"
    )]
    ServerImportsSchema {
        /// The importing file, as an error names it.
        importer: String,
        /// The import as written.
        import: String,
    },
    /// The default export of a data step of a migration (`packages/<package>/migrations/NNNN_<name>.data.ts`) is not an
    /// object with a function `up`.
    #[error("{file}: {reason}; the default export of a data step is an object with a function `up` and, optionally, a function `down`")]
    MigrationStepShape {
        /// The data step file, relative to the app.
        file: String,
        /// What is wrong with the default export.
        reason: String,
    },
    /// The default export of the seed of a package (`packages/<package>/seed.ts`) is not a function.
    #[error("{file}: {reason}; the default export of a seed is a function of the seed context, or `defineSeed(<function>)`")]
    SeedShape {
        /// The seed file, relative to the app.
        file: String,
        /// What is wrong with the default export.
        reason: String,
    },
    /// Server code imports `packages/<package>/server/ferrobase-fields.ts`, and the file is not the text that
    /// `ferrobase types` writes for the schemas of that package (spec 6.9): the module is code of the bundle.
    #[error(
        "{file} {}: server code imports it, and it must be the text that `ferrobase types` writes for the schemas of the package. Run `ferrobase types --app {}` and build again",
        fields_state(reason),
        crate::text::shell_word(app)
    )]
    ServerFieldsStale {
        /// `absent` (no file) or `differs` (another text).
        reason: &'static str,
        /// The `--app` text of the command, as the user gave it (see `build_server_bundle_with_files`).
        app: String,
        /// The module, relative to the app: `packages/<package>/server/ferrobase-fields.ts`.
        file: String,
    },
    /// A file of one package imports a file of another package, by a path, by a link, or through a file that belongs to
    /// no package. A package may import a published pure module of a peer by its npm name (spec 14.4), and packages
    /// also meet through collections and registries.
    #[error(
        "server_cross_package_import: {} (package {}) imports {}, a file of the package {}; import a published pure module of a peer by its npm name (an entry of the exports of its package.json, spec 14.4), or meet it through collections and registries",
        .0.importer, .0.package, .0.import, .0.other
    )]
    ServerCrossPackageImport(Box<CrossPackageImport>),
    /// A client file of one package imports a file of another package, or a file of the app outside `packages/`
    /// (`other` is `the app` then). The schema of a required peer, and the exports of a required peer by its npm name
    /// (spec 14.4), are what a package may read of another package.
    #[error(
        "client_cross_package_import: {} (package {}) imports {}, a file of {}; a client file of a package may import its own files, npm modules, the schema of a required peer, or the exports of a peer by its npm name",
        .0.importer, .0.package, .0.import, .0.other
    )]
    ClientCrossPackageImport(Box<CrossPackageImport>),
    /// A file of a package imports, by its npm name, a package that is not its peer (spec 14.4.3).
    #[error(
        "package_not_a_peer: {} (package {}) imports {}, and {} is not a peer of {}; name it in peerVersions to import its exports",
        .0.importer, .0.package, .0.import, .0.peer, .0.package
    )]
    PackageNotAPeer(Box<PackageImportFacts>),
    /// A file of a package imports an optional peer with no `?optional` (spec 14.4.3).
    #[error(
        "package_import_optional: {} (package {}) imports {}, and {} is an optional peer of {}; import it with ?optional (import x from '{}?optional')",
        .0.importer, .0.package, .0.import, .0.peer, .0.package, .0.import
    )]
    PackageImportOptional(Box<PackageImportFacts>),
    /// A `?optional` import names an npm name that is no optional peer with a `peerSources` entry of the package (in the
    /// shell: no entry of `ferrobase.optionalPackages`), also when the package is installed (spec 14.4.2).
    #[error(
        "package_import_unknown: {} ({}) imports {}, and {} is not an optional peer that peerSources names (for the shell: a package of ferrobase.optionalPackages)",
        .0.importer, .0.package, .0.import, .0.peer
    )]
    PackageImportUnknown(Box<PackageImportFacts>),
    /// An import by npm name asks for an entry that the `exports` of the package's `package.json` does not give, or a
    /// member that the entry does not export (spec 14.4.1).
    #[error(
        "package_export_missing: {} imports {}, and {} does not export {}{}; the exports of its package.json give its public entries",
        .0.importer, .0.import, .0.peer, .0.entry, member_words(.0.member.as_deref())
    )]
    PackageExportMissing(Box<ExportMissing>),
    /// A `?optional` import that is not one default import: a named import, `import * as`, a re-export or `import()`
    /// (spec 14.4.4).
    #[error(
        "package_import_optional_form: {}:{}:{}: {} is {}; a ?optional import is only a default import (import x from '{}')",
        .0.importer, .0.line, .0.column, .0.import, .0.form, .0.import
    )]
    PackageImportOptionalForm(Box<OptionalForm>),
    /// A use of the binding of a `?optional` import that is neither a member with a fixed name nor a presence test
    /// (spec 14.4.4).
    #[error(
        "package_import_optional_use: {}:{}:{}: `{}` uses {}, the binding of {}; use only a member with a fixed name ({b}.name, {b}?.name, <{b}.Name />) or a presence test ({b} ? … : …, if ({b}), !{b}, {b} && …, {b} === undefined, {b} != null)",
        .0.importer, .0.line, .0.column, .0.form, .0.binding, .0.import, b = .0.binding
    )]
    PackageImportOptionalUse(Box<OptionalUse>),
    /// Two installed packages have one npm name, or the shell's `ferrobase.optionalPackages` gives an installed package
    /// another npm name than it has (spec 14.4.2, 14.4.5).
    #[error("package_npm_name_taken: {npm}: {first}, and {second}; one npm name names one package, and a package has one npm name")]
    PackageNpmNameTaken {
        /// The npm name.
        npm: String,
        /// The first claim of it.
        first: String,
        /// The second claim of it.
        second: String,
    },
    /// A server file imports an entry of another package whose import closure reaches `ferrobase:server` (spec 14.4.3):
    /// the code of that package would run with its instance for a call of the importer.
    #[error(
        "package_import_not_pure: the server import {entry} reaches ferrobase:server ({}); a server file imports only pure modules of another package, whose imports never reach ferrobase:server",
        path.join(" -> ")
    )]
    PackageImportNotPure {
        /// The import as written.
        entry: String,
        /// The files from the file of the entry to the module that imports `ferrobase:server`, as errors name them.
        path: Vec<String>,
    },
    /// A file that is no file of a package (an npm module, or a file of the app outside `packages/`) imports
    /// `ferrobase:server`: the module is the instance of one package.
    #[error(
        "server_import_outside_package: {importer} imports ferrobase:server, but it is not a file of a package; only files of packages/<name>/ can"
    )]
    ServerImportOutsidePackage {
        /// The importing file, as an error names it.
        importer: String,
    },
    /// The app has the directory `server/`: the server code of an app is in its packages.
    #[error("server_dir_removed: the app has the directory server/; move its code to packages/<name>/server/")]
    ServerDirRemoved,
    /// Web code imports a file under `packages/<p>/server/` or the `ferrobase:server` module.
    #[error(
        "{importer} imports {import}: server code cannot be imported by the app (it runs on the server only){}{}",
        chain_text(chain),
        hint.as_deref().map_or_else(String::new, |hint| format!("; hint: {hint}"))
    )]
    ServerCodeImported {
        /// The importing file, relative to the app.
        importer: String,
        /// The import as written.
        import: String,
        /// The import chain: from the route or client file at the start of the graph to the importer, then the server
        /// file or `ferrobase:server`, each as an error names it. Empty when the importer is no module of the graph (the
        /// entry, or the `load` hook, which knows no importer).
        chain: Vec<String>,
        /// How to fix it, when the build knows: a file that server code reaches only by an inline type import is fixed
        /// by `import type` in that server file, and one that it reaches only by an inline type re-export by
        /// `export type`.
        hint: Option<Box<str>>,
    },
    /// Server code imports client code (G77 of plan wrong-side-imports): a fixed client module (`react-native`, `one`,
    /// `react-dom` but its `server` and `static` forms, `ferrobase:packages`), or a file in a client-only folder. The
    /// build judges the import before the target loads, so this error comes before an error of the target's text.
    #[error("{importer} imports {import}: client code cannot be imported by server code ({why}){}", chain_text(chain))]
    ClientCodeImported {
        /// The importing file, as an error names it.
        importer: String,
        /// The import as written, escaped.
        import: String,
        /// Why the target is client code: `react-native is a client module`, or the client-only folder. A `Box<str>`
        /// keeps the variant smaller than `FileRefused`, so that `BuildError` keeps its size.
        why: Box<str>,
        /// The import chain: from the first file of the entry to the importer, then the target (a file as an error
        /// names it, else the import as written).
        chain: Vec<String>,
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
    /// A TypeScript module declares one name twice where Metro (Babel) refuses it: a value import and a local value
    /// declaration, or two function declarations in one scope of a module (`crate::duplicates`). Oxc does not
    /// report these pairs in TypeScript.
    #[error(
        "{file}:{line}:{column}: the name {name} is declared twice in this module (first at line {first_line}, column {first_column}); Metro refuses such a module (Babel: Identifier '{name}' has already been declared)"
    )]
    DuplicateDeclaration {
        /// The module, relative to the app (or the package path for a file outside it).
        file: String,
        /// The line of the second declaration, from 1.
        line: usize,
        /// The column of the second declaration, from 1, in characters.
        column: usize,
        /// The name declared twice.
        name: String,
        /// The line of the first declaration, from 1.
        first_line: usize,
        /// The column of the first declaration, from 1, in characters.
        first_column: usize,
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
    /// The output directory holds a build that an older version of Ferrobase wrote, in a format that this version
    /// cannot read. The build does not know the files of that format, so it does not replace the directory.
    #[error(
        "the output directory {} holds a build of an older format ({manifest} has formatVersion {found}; this version writes {current}); delete the directory and build again, or choose another directory",
        path.display()
    )]
    OutputOlderFormat {
        /// The output directory.
        path: PathBuf,
        /// The name of the manifest: `build.json` or `native.json`.
        manifest: &'static str,
        /// The `formatVersion` of the manifest in the directory.
        found: u64,
        /// The `formatVersion` that this version writes.
        current: u32,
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
    /// The React Compiler cache directory cannot be used: it is a file, it is inside or around a directory that the
    /// build replaces (the output, the source maps), or it is inside a source directory of the app.
    #[error("cannot use {} as the React Compiler cache: {reason}", path.display())]
    CacheDir {
        /// The cache directory, as the caller gave it.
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
    /// `manifest_import`: a manifest imports a module that is not `@ferrobase/client/manifest` or a file of its package.
    #[error("manifest_import: {file} imports \"{import}\"; a manifest can import only @ferrobase/client/manifest and files of its package")]
    ManifestImport {
        /// The file that has the import, relative to the app directory.
        file: String,
        /// The text of the import.
        import: String,
    },
    /// `package_file_outside`: a file that a package's `manifest.ts` or `schema.ts` reads is a link to a file outside the
    /// package directory.
    #[error("package_file_outside: packages/{package}/{file} is a link to a file outside the package")]
    PackageFileOutside {
        /// The package directory name.
        package: String,
        /// The path of the file in the package, with `/`.
        file: String,
    },
    /// A help file of a package that the build refuses: a wrong id, front matter that is not valid (the reason names the
    /// line), a file over 256 KiB, or a link out of the package (ruling 11).
    #[error("help_topic_invalid: {file}: {reason}")]
    HelpTopic {
        /// The help file, relative to the app.
        file: String,
        /// What is wrong with it: the text after the file name in the message.
        reason: String,
    },
    /// A `help://<package>:<topic>` link of a topic that names no topic of the set (ruling 22).
    #[error("help_link_unknown: {file} links to {link}, which is no help topic of the packages of this app")]
    HelpLink {
        /// The topic file, relative to the app.
        file: String,
        /// The link as written.
        link: String,
    },
    /// A relative image link of a topic that climbs out of the help directory or names no image file (ruling 24).
    #[error("help_image_invalid: {file}: the image {image} is not an image file below the help directory of its package")]
    HelpImage {
        /// The topic file (or the image file, when the file is refused by the read rule), relative to the app.
        file: String,
        /// The image as written.
        image: String,
    },
    /// A `{{token}}` of a topic that is not `server-host` and that no package of the set declares (ruling 23).
    #[error("help_token_unknown: {file} uses the token {{{{{token}}}}}, which is not server-host and which no package declares")]
    HelpToken {
        /// The topic file, relative to the app.
        file: String,
        /// The token name.
        token: String,
    },
    /// Two packages of the set declare one help token (ruling 23).
    #[error("help_token_taken: the help token {token} is declared by the packages {}; a token belongs to one package", .packages.join(", "))]
    HelpTokenTaken {
        /// The token name.
        token: String,
        /// The packages that declare it, sorted.
        packages: Vec<String>,
    },
    /// A `hiddenWhen` of a topic that is no `bool` setting of the package of the topic (rulings 29 and 34).
    #[error("help_condition_unknown: {file} has hiddenWhen {setting}, which is no bool setting of its own package")]
    HelpCondition {
        /// The topic file, relative to the app.
        file: String,
        /// The `hiddenWhen` as written.
        setting: String,
    },
    /// The `component` of a settings screen resolves to no file of its package (ruling 10).
    #[error(
        "settings_component_missing: the settings screen {id} of the package {package} names the component {component}, which resolves to no file of the package"
    )]
    SettingsComponentMissing {
        /// The package name.
        package: String,
        /// The id of the settings screen.
        id: String,
        /// The component as the manifest gives it, relative to the package directory.
        component: String,
        /// The file of the app that declares the screen: `packages/<package>/manifest.ts`, or the `package.json` of the
        /// companion of a Rust package (`node_modules/<npm>/package.json`), whose decl is in the binary. A `Box<str>`
        /// keeps the variant smaller than `FileRefused`, so that `BuildError` keeps its size.
        file: Box<str>,
    },
    /// The `module` of a slot entry resolves to no file of its package (spec 14.5).
    #[error(
        "slot_entry_missing: the package {package} gives the module {module} to the slot {slot} in {file}, which resolves to no file of the package"
    )]
    SlotEntryMissing {
        /// The package that gives the entry.
        package: String,
        /// The slot, `<definer>.<name>`.
        slot: String,
        /// The module as the manifest gives it, relative to the package directory.
        module: String,
        /// The file of the app that declares the entry, as for `SettingsComponentMissing`.
        file: Box<str>,
    },
    /// A package gives an entry to a slot of a package that is neither itself nor one of its peers (spec 14.5).
    #[error(
        "slot_not_a_peer: the package {package} gives an entry to the slot {slot}, but {definer} is not the package itself or one of its peers"
    )]
    SlotNotAPeer {
        /// The package that gives the entry.
        package: String,
        /// The slot, `<definer>.<name>`.
        slot: String,
        /// The package that the slot names.
        definer: String,
    },
    /// A package gives an entry to a slot that no installed package declares (spec 14.5).
    #[error("slot_unknown: the package {package} gives an entry to the slot {slot}, which no installed package declares")]
    SlotUnknown {
        /// The package that gives the entry.
        package: String,
        /// The slot, `<definer>.<name>`.
        slot: String,
    },
    /// A package's `manifest.ts` does not exist, does not parse, or imports a name or a file that is not there.
    #[error("the manifest {file} cannot be built: {}", reasons.join("; "))]
    ManifestBundle {
        /// The manifest file, relative to the app directory.
        file: String,
        /// One line for each problem, with the file and the import that it names.
        reasons: Vec<String>,
    },
    /// Rolldown, or the build's own checks of the imports, reported errors in a native bundle: a syntax
    /// error, an import that does not resolve, a missing export. Each one has its code, file, line and column.
    #[error("native build failed: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Native(Vec<Diagnostic>),
    /// An SWC pass of the native build cannot read a file: the view-config codegen, the Flow strip or the
    /// worklets transform of a module, or the lowering of block scoping in the final chunk.
    #[error("{file}: the native step {step} failed: {reason}")]
    NativeTransform {
        /// The step: `codegen`, `flow-strip`, `class-fields`, `worklets` or `block-scoping`.
        step: &'static str,
        /// The file as the app shows it (relative to the app, or from its `node_modules` part), or
        /// `bundle.js` for the final chunk.
        file: String,
        /// What is wrong, with the line and column when SWC gives them.
        reason: String,
    },
    /// An SWC pass of the web build cannot read a module: the `'worklet'` directives before React Compiler or the
    /// worklets transform, or a module of Reanimated or worklets in an app with no `react-native-worklets`.
    #[error("{file}: the web step {step} failed: {reason}")]
    WebTransform {
        /// The step: `worklet-directives` or `worklets`.
        step: &'static str,
        /// The file as the app shows it (relative to the app, or from its `node_modules` part).
        file: String,
        /// What is wrong, with the line and column when SWC gives them.
        reason: String,
    },
    /// A file that one of One's dependency patches must change (`depfix.rs`) no longer holds the text
    /// that the patch replaces: the package changed, so the patch must be reviewed for its new version.
    #[error(
        "{file}: One's {patch} patch no longer applies: the file does not hold the text that the patch replaces; check the package version, and review the patch in depfix.rs"
    )]
    StalePatch {
        /// The package of the patch, as One's patch list names it.
        patch: &'static str,
        /// The file, from its `node_modules` part.
        file: String,
    },
    /// An asset of the native build that cannot be registered or written: an image whose size cannot be
    /// read, an import of one scale of an image (`logo@2x.png`), or two assets with one file name in the
    /// output (two equal Android resource names).
    #[error("{file}: {reason}")]
    NativeAsset {
        /// The file, as the app shows it (relative to the app, or from its `node_modules` part).
        file: String,
        /// What is wrong.
        reason: String,
    },
    /// The Hermes step of the native build failed: the compiler did not start, failed (its stderr is in
    /// the reason), wrote no file, or wrote another bytecode version.
    #[error("the Hermes bytecode step failed: {reason}")]
    Hermes {
        /// What is wrong.
        reason: String,
    },
    /// The runtime fingerprint cannot be computed: the app's `package.json` cannot be read or its
    /// `ferrobase.nativeFiles` has another form, a listed native file does not exist, React Native or One's
    /// list of native packages cannot be read, or a native file cannot be read.
    #[error("cannot compute the fingerprint: {reason}")]
    Fingerprint {
        /// What is wrong; a file is named relative to the app or from its `node_modules` part.
        reason: String,
    },
    /// The app's `package.json` has a `ferrobase.nativeAppName` that is not a text of one or more characters,
    /// or a `ferrobase` value that is not an object.
    #[error("package.json: {reason}")]
    NativeAppName {
        /// What is wrong.
        reason: String,
    },
    /// The `package.json` of a package that one of One's dependency patches applies to only from a
    /// version on cannot be found or read, or has no valid `version`.
    #[error("{file}: cannot read the package version that One's patch needs: {reason}")]
    PatchPackage {
        /// The package file, from its `node_modules` part.
        file: String,
        /// What is wrong.
        reason: String,
    },
    /// The setting of React Compiler cannot be read: the app's `package.json` is not JSON, its `ferrobase` is not
    /// an object, or `ferrobase.reactCompiler` is not `true` or `false`; or the `package.json` of the app's
    /// `react` has no valid `version`.
    #[error("{reason}")]
    ReactCompilerConfig {
        /// What is wrong, with the file first (`package.json: …`).
        reason: String,
    },
    /// React Compiler is on and the app's React cannot run its output: React older than 19, or a React with no
    /// `react/compiler-runtime` that exports `c`.
    #[error(
        "React Compiler needs React 19 or later, with the module react/compiler-runtime and its export `c`; the app has React {version}, which {problem}. Use React 19, or turn the compiler off: \"ferrobase\": {{ \"reactCompiler\": false }} in package.json, or --no-react-compiler"
    )]
    ReactCompilerReact {
        /// The `version` of the app's `react` package.
        version: String,
        /// What is wrong with it, as the end of a sentence (`is older than 19`).
        problem: String,
    },
    /// React Compiler compiled a file whose directory finds another `react` package than the app's: the file's
    /// import of `react/compiler-runtime` resolves from that directory.
    #[error(
        "React Compiler compiled {file}, which imports react/compiler-runtime from its own directory, where react is {other}; the app's react is {app_react}. A build has one copy of React: let the package use the app's react (make react a peer dependency of the package and install again), or turn the compiler off: \"ferrobase\": {{ \"reactCompiler\": false }} in package.json, or --no-react-compiler"
    )]
    ReactCompilerOtherReact {
        /// The compiled file, as the report names it.
        file: String,
        /// The `react` package of the file's directory: `React <version> at <path from the app>`, or
        /// `not installed`.
        other: String,
        /// The app's `react` package, in the same form.
        app_react: String,
    },
    /// An iOS update uses a One feature group or an SDK framework that the binary's link-set record does not hold
    /// (`native::link_set::check_linked`).
    #[error(
        "the iOS update uses {uses}, which the binary does not link (its link-set record holds {linked}). The update would call native code that is not in the binary. Build a new binary (`one prebuild --platform ios`, then the binary build)"
    )]
    IosGroupNotLinked {
        /// The groups and frameworks that the record does not hold: `the groups media` and `the frameworks AVKit`.
        uses: String,
        /// The record: its groups and frameworks.
        linked: String,
    },
    /// The app's `ios/one-link-set.json`, a link-set record, or One's catalog of groups (`ios-link-set.json`) or SDK
    /// manifest cannot be read or has another form.
    #[error("{file} {reason}")]
    IosLinkSetInvalid {
        /// The file, as the app shows it.
        file: String,
        /// What is wrong.
        reason: String,
    },
    /// The iOS fingerprint of a release binary needs the app's `ios/one-link-set.json` (the groups that One's pod links
    /// in a release build), and the app has none.
    #[error(
        "the app has no ios/one-link-set.json, so the iOS fingerprint of its release binary is not known. Run `one prebuild --platform ios`: it writes the file from the APIs that the production bundle uses, and the pod links those groups"
    )]
    IosLinkSetMissing,
    /// `build-native --fingerprint <value>` for iOS: the value is not the fingerprint of the app's native tree with the
    /// link set of this bundle. The bundle is no update of a binary of that value.
    #[error(
        "the fingerprint {given} is not the iOS fingerprint of this app with the link set of this bundle ({link_set}), which is {computed}. A binary of {given} does not link what this bundle uses, or its native code is not this app's: build a new binary"
    )]
    FingerprintMismatch {
        /// The value that the build got.
        given: String,
        /// The value of the app's native tree with the bundle's link set.
        computed: String,
        /// The bundle's link set, as the fingerprint line writes it.
        link_set: String,
    },
    /// A native build with a fingerprint is an update, and its fingerprint or a path breaks the grammar of the update id
    /// (spec section 6). The build stops before it replaces the output.
    #[error("the bundle cannot be an update: {0}")]
    Update(crate::native::UpdateError),
    /// The process environment has a `FERROBASE_BUILD_COMMIT` that is not 40 or 64 lower-case hex characters. The
    /// message does not hold the value.
    #[error("the environment variable FERROBASE_BUILD_COMMIT must be 40 or 64 lower-case hex characters")]
    InvalidBuildCommit,
    /// The process environment has a `SOURCE_DATE_EPOCH` that is not whole seconds from 0 to 253402300799. The
    /// message does not hold the value.
    #[error("the environment variable SOURCE_DATE_EPOCH must be whole seconds since 1970, from 0 to 253402300799")]
    InvalidSourceDateEpoch,
}

impl BuildError {
    /// The stable name of this kind of error, in `snake_case`. A program can match on it. The match has no
    /// catch-all arm, so a new variant does not compile until it has a code. A `Web` error has the code
    /// `web_build_failed`; each of its diagnostics has a finer code of its own (see
    /// [`BuildError::diagnostics`]).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            BuildError::AppDir { .. } => "app_dir_unreadable",
            BuildError::Io { .. } => "io_error",
            BuildError::Bundler(_) => "bundler_setup_failed",
            BuildError::Web(_) => "web_build_failed",
            BuildError::WebAndServer { .. } => "web_and_server_failed",
            BuildError::NoEntryChunk => "no_entry_chunk",
            BuildError::Cancelled => "cancelled",
            BuildError::ServerBundle(_) => "server_bundle_failed",
            BuildError::ServerNodeBuiltin { .. } => "server_node_builtin",
            BuildError::ServerNativeAddon { .. } => "server_native_addon",
            BuildError::ServerImportsSchema { .. } => "server_imports_schema",
            BuildError::MigrationStepShape { .. } => "migration_step_shape",
            BuildError::SeedShape { .. } => "seed_shape",
            BuildError::ServerFieldsStale { .. } => "server_fields_stale",
            BuildError::ServerCrossPackageImport(_) => "server_cross_package_import",
            BuildError::ClientCrossPackageImport(_) => "client_cross_package_import",
            BuildError::PackageNotAPeer(_) => "package_not_a_peer",
            BuildError::PackageImportOptional(_) => "package_import_optional",
            BuildError::PackageImportUnknown(_) => "package_import_unknown",
            BuildError::PackageExportMissing(_) => "package_export_missing",
            BuildError::PackageImportOptionalForm(_) => "package_import_optional_form",
            BuildError::PackageImportOptionalUse(_) => "package_import_optional_use",
            BuildError::PackageNpmNameTaken { .. } => "package_npm_name_taken",
            BuildError::PackageImportNotPure { .. } => "package_import_not_pure",
            BuildError::ServerImportOutsidePackage { .. } => "server_import_outside_package",
            BuildError::ServerDirRemoved => "server_dir_removed",
            BuildError::ServerExternalImport { .. } => "server_external_import",
            BuildError::ServerRequire { .. } => "server_require",
            BuildError::RouteConflict { .. } => "route_conflict",
            BuildError::RouteConflictPackage { .. } => "route_conflict_package",
            BuildError::RoutePublicDirMissing { .. } => "route_public_dir_missing",
            BuildError::NativeModuleMissing { .. } => "native_module_missing",
            BuildError::AppPackageJson { .. } => "package_json_invalid",
            BuildError::AppPackageRoutes { .. } => "app_package_routes",
            BuildError::RustClientMissing { .. } => "rust_client_missing",
            BuildError::RustClientMoved { .. } => "rust_client_moved",
            BuildError::ClientPackageTwoCopies { .. } => "client_package_two_copies",
            BuildError::RustClientPath { .. } => "rust_client_path",
            BuildError::RustClientDir { .. } => "rust_client_dir",
            BuildError::InvalidRouteFile { .. } => "invalid_route_file",
            BuildError::MissingPlatformFallback { .. } => "missing_platform_fallback",
            BuildError::ServerCodeImported { .. } => "server_code_imported",
            BuildError::ClientCodeImported { .. } => "client_code_imported",
            BuildError::EnvObject { .. } => "env_object",
            BuildError::AfterHookFunction { .. } => "after_hook_function",
            BuildError::EnvFile { .. } => "env_file_invalid",
            BuildError::Tsconfig { .. } => "tsconfig_unreadable",
            BuildError::TsconfigOutsideApp { .. } => "tsconfig_outside_app",
            BuildError::Css { .. } => "css_error",
            BuildError::DuplicateDeclaration { .. } => "duplicate_declaration",
            BuildError::UnsupportedImport { .. } => "unsupported_import",
            BuildError::FileRefused { .. } => "file_refused",
            BuildError::PackageMissing { .. } => "package_missing",
            BuildError::UnsupportedVersion { .. } => "unsupported_version",
            BuildError::Tailwind { .. } => "tailwind_error",
            BuildError::Uniwind { .. } => "uniwind_error",
            BuildError::BuildScript { .. } => "build_script_failed",
            BuildError::Public { .. } => "public_file_error",
            BuildError::OutputNotABuild { .. } => "output_not_a_build",
            BuildError::OutputOlderFormat { .. } => "output_older_format",
            BuildError::OutputDir { .. } => "output_dir_invalid",
            BuildError::SourceMapsDir { .. } => "source_maps_dir_invalid",
            BuildError::CacheDir { .. } => "cache_dir_invalid",
            BuildError::Random { .. } => "random_source_failed",
            BuildError::RouteChunk { .. } => "route_chunk_missing",
            BuildError::SchemaBundle { .. } => "schema_bundle_failed",
            BuildError::ManifestImport { .. } => "manifest_import",
            BuildError::ManifestBundle { .. } => "manifest_bundle_failed",
            BuildError::PackageFileOutside { .. } => "package_file_outside",
            BuildError::HelpTopic { .. } => "help_topic_invalid",
            BuildError::HelpLink { .. } => "help_link_unknown",
            BuildError::HelpImage { .. } => "help_image_invalid",
            BuildError::HelpToken { .. } => "help_token_unknown",
            BuildError::HelpTokenTaken { .. } => "help_token_taken",
            BuildError::HelpCondition { .. } => "help_condition_unknown",
            BuildError::SettingsComponentMissing { .. } => "settings_component_missing",
            BuildError::SlotEntryMissing { .. } => "slot_entry_missing",
            BuildError::SlotNotAPeer { .. } => "slot_not_a_peer",
            BuildError::SlotUnknown { .. } => "slot_unknown",
            BuildError::Native(_) => "native_build_failed",
            BuildError::NativeTransform { .. } => "native_transform",
            BuildError::WebTransform { .. } => "web_transform",
            BuildError::StalePatch { .. } => "stale_patch",
            BuildError::PatchPackage { .. } => "patch_package",
            BuildError::NativeAsset { .. } => "native_asset",
            BuildError::Hermes { .. } => "hermes",
            BuildError::Fingerprint { .. } => "fingerprint",
            BuildError::NativeAppName { .. } => "native_app_name",
            BuildError::ReactCompilerConfig { .. } => "react_compiler_config",
            BuildError::ReactCompilerReact { .. } => "react_compiler_react_version",
            BuildError::ReactCompilerOtherReact { .. } => "react_compiler_other_react",
            BuildError::IosGroupNotLinked { .. } => "ios_group_not_linked",
            BuildError::IosLinkSetInvalid { .. } => "ios_link_set_invalid",
            BuildError::IosLinkSetMissing => "ios_link_set_missing",
            BuildError::FingerprintMismatch { .. } => "fingerprint_mismatch",
            BuildError::Update(_) => "ota_bundle_invalid",
            BuildError::InvalidBuildCommit => "invalid_build_commit",
            BuildError::InvalidSourceDateEpoch => "invalid_source_date_epoch",
        }
    }

    /// The errors as diagnostics: one for most variants, one for each Rolldown error of `Web`. The place
    /// is the file, line and column that the error names, when it names them; the file is relative to the
    /// app. The message has the causes of the error after it.
    #[must_use]
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let whole = |file: Option<&str>| {
            let mut message = self.to_string();
            let mut cause = std::error::Error::source(self);
            while let Some(error) = cause {
                message.push_str(&format!(": {error}"));
                cause = error.source();
            }
            let found = Diagnostic::new(self.code(), message);
            match file {
                Some(file) => found.in_file(file),
                None => found,
            }
        };
        match self {
            // A failed web build always names at least one message; an empty list still gives the error's code.
            BuildError::Web(all) | BuildError::ServerBundle(all) | BuildError::Native(all) if !all.is_empty() => all.clone(),
            BuildError::WebAndServer { web, server } => web.diagnostics().into_iter().chain(server.diagnostics()).collect(),
            BuildError::Css { file, line, column, message } => {
                vec![Diagnostic::new(self.code(), message.clone()).in_file(file.clone()).at(*line, *column)]
            }
            BuildError::DuplicateDeclaration { file, line, column, .. } => {
                let text = self.to_string();
                let message = text.strip_prefix(&format!("{file}:{line}:{column}: ")).unwrap_or(&text);
                vec![Diagnostic::new(self.code(), message).in_file(file.clone()).at(*line, *column)]
            }
            BuildError::EnvObject { file, line, column, .. } | BuildError::AfterHookFunction { file, line, column, .. } => {
                let text = self.to_string();
                let message = text.strip_prefix(&format!("{file}:{line}:{column}: ")).unwrap_or(&text);
                vec![Diagnostic::new(self.code(), message).in_file(file.clone()).at(*line, *column)]
            }
            BuildError::EnvFile { file, line, reason } => {
                vec![Diagnostic::new(self.code(), reason.clone()).in_file(file.clone()).at(*line, 1)]
            }
            BuildError::RouteConflict { first, .. } => vec![whole(Some(first))],
            BuildError::InvalidRouteFile { file, .. }
            | BuildError::RouteConflictPackage { file, .. }
            | BuildError::MigrationStepShape { file, .. }
            | BuildError::SeedShape { file, .. }
            | BuildError::MissingPlatformFallback { file, .. }
            | BuildError::Tsconfig { file, .. }
            | BuildError::TsconfigOutsideApp { file, .. }
            | BuildError::Tailwind { file, .. }
            | BuildError::SchemaBundle { file, .. }
            | BuildError::ManifestImport { file, .. }
            | BuildError::ManifestBundle { file, .. }
            | BuildError::NativeTransform { file, .. }
            | BuildError::WebTransform { file, .. }
            | BuildError::StalePatch { file, .. }
            | BuildError::PatchPackage { file, .. }
            | BuildError::NativeAsset { file, .. }
            | BuildError::ReactCompilerOtherReact { file, .. }
            | BuildError::ClientPackageTwoCopies { importer: file, .. }
            | BuildError::HelpTopic { file, .. }
            | BuildError::HelpLink { file, .. }
            | BuildError::HelpImage { file, .. }
            | BuildError::HelpToken { file, .. }
            | BuildError::HelpCondition { file, .. }
            | BuildError::IosLinkSetInvalid { file, .. } => vec![whole(Some(file))],
            BuildError::PackageFileOutside { package, file } => vec![whole(Some(&format!("packages/{package}/{file}")))],
            // The component names no file: the diagnostic names the file that declares the screen.
            BuildError::SettingsComponentMissing { file, .. } | BuildError::SlotEntryMissing { file, .. } => {
                vec![whole(Some(file.as_ref()))]
            }
            // Only the manifest of a JS package gives slot entries (a Rust companion has no slot fields).
            BuildError::SlotNotAPeer { package, .. } | BuildError::SlotUnknown { package, .. } => {
                vec![whole(Some(&format!("packages/{package}/manifest.ts")))]
            }
            BuildError::RustClientMissing { .. }
            | BuildError::RustClientMoved { .. }
            | BuildError::AppPackageJson { .. }
            | BuildError::AppPackageRoutes { .. }
            | BuildError::RoutePublicDirMissing { .. } => {
                vec![whole(Some("package.json"))]
            }
            BuildError::ServerNodeBuiltin { chain, .. }
            | BuildError::ServerNativeAddon { chain, .. }
            | BuildError::ServerExternalImport { chain, .. }
            | BuildError::ServerRequire { chain, .. }
            | BuildError::PackageImportNotPure { path: chain, .. } => {
                vec![whole(chain.first().map(String::as_str))]
            }
            BuildError::ServerCodeImported { importer, .. }
            | BuildError::ClientCodeImported { importer, .. }
            | BuildError::ServerImportsSchema { importer, .. }
            | BuildError::ServerImportOutsidePackage { importer }
            | BuildError::UnsupportedImport { importer, .. }
            | BuildError::FileRefused { importer, .. } => vec![whole(Some(importer))],
            BuildError::ServerCrossPackageImport(found) | BuildError::ClientCrossPackageImport(found) => vec![whole(Some(&found.importer))],
            BuildError::PackageNotAPeer(found) | BuildError::PackageImportOptional(found) | BuildError::PackageImportUnknown(found) => {
                vec![whole(Some(&found.importer))]
            }
            BuildError::PackageExportMissing(found) => match found.at {
                Some((line, column)) => vec![whole(Some(&found.importer)).at(line, column)],
                None => vec![whole(Some(&found.importer))],
            },
            BuildError::PackageImportOptionalForm(found) => vec![whole(Some(&found.importer)).at(found.line, found.column)],
            BuildError::PackageImportOptionalUse(found) => vec![whole(Some(&found.importer)).at(found.line, found.column)],
            BuildError::Public { path, .. } => vec![whole(Some(&format!("public/{path}")))],
            BuildError::ServerFieldsStale { file, .. } => vec![whole(Some(file))],
            BuildError::ServerDirRemoved => vec![whole(Some("server"))],
            BuildError::AppDir { .. }
            | BuildError::Io { .. }
            | BuildError::Bundler(_)
            | BuildError::NoEntryChunk
            | BuildError::Cancelled
            | BuildError::PackageMissing { .. }
            | BuildError::PackageNpmNameTaken { .. }
            | BuildError::NativeModuleMissing { .. }
            // The decl of a Rust package is in the binary: no file of the app names the path.
            | BuildError::RustClientPath { .. }
            | BuildError::RustClientDir { .. }
            | BuildError::UnsupportedVersion { .. }
            | BuildError::Uniwind { .. }
            | BuildError::Hermes { .. }
            | BuildError::Fingerprint { .. }
            | BuildError::NativeAppName { .. }
            | BuildError::ReactCompilerConfig { .. }
            | BuildError::ReactCompilerReact { .. }
            | BuildError::IosGroupNotLinked { .. }
            | BuildError::IosLinkSetMissing
            | BuildError::FingerprintMismatch { .. }
            | BuildError::Update(_)
            | BuildError::InvalidBuildCommit
            | BuildError::InvalidSourceDateEpoch
            | BuildError::HelpTokenTaken { .. }
            | BuildError::BuildScript { .. }
            | BuildError::OutputNotABuild { .. }
            | BuildError::OutputOlderFormat { .. }
            | BuildError::OutputDir { .. }
            | BuildError::SourceMapsDir { .. }
            | BuildError::CacheDir { .. }
            | BuildError::Random { .. }
            | BuildError::Web(_)
            | BuildError::ServerBundle(_)
            | BuildError::Native(_)
            | BuildError::RouteChunk { .. } => vec![whole(None)],
        }
    }
}

/// The words of the message of `BuildError::ServerCodeImported` for its import chain: none for an empty chain.
fn chain_text(chain: &[String]) -> String {
    if chain.is_empty() { String::new() } else { format!("; import chain: {}", chain.join(" > ")) }
}

/// The words of the message of `BuildError::PackageExportMissing` for a missing member.
fn member_words(member: Option<&str>) -> String {
    member.map_or_else(String::new, |member| format!(" with a member {member}"))
}

/// The words of the message of `BuildError::ServerFieldsStale` for its reason.
fn fields_state(reason: &str) -> &'static str {
    if reason == "absent" { "is absent" } else { "differs from the text that `ferrobase types` writes" }
}

/// A build that failed, with what the build had found before the error: the warnings, and the report of React
/// Compiler when the compiler's bundle run had ended. The result of `build_web_with_report` and
/// `build_native_with_report`.
#[derive(Debug)]
pub struct FailedBuild {
    /// Why the build stopped.
    pub error: BuildError,
    /// The warnings until the error, also those of React Compiler.
    pub warnings: Vec<Diagnostic>,
    /// What React Compiler did in the last bundle run; none when the build stopped before a bundle run ended (for
    /// example on a setting of the compiler that cannot be read).
    pub react_compiler: Option<ReactCompilerReport>,
}

/// What a build has found while it runs, so that a failure can give it ([`FailedBuild`]).
#[derive(Debug, Default)]
pub(crate) struct Collected {
    /// The warnings of the build until now.
    pub warnings: Vec<Diagnostic>,
    /// The report of React Compiler of the last bundle run.
    pub react_compiler: Option<ReactCompilerReport>,
    /// The warnings of React Compiler of the last bundle run, which the build adds to `warnings` when it keeps
    /// the run's output. A second bundle run replaces them.
    pub pending: Vec<Diagnostic>,
}

impl Collected {
    /// Keeps the report and the warnings of a bundle run that ended, in place of those of an earlier run.
    pub(crate) fn bundle_run(&mut self, report: ReactCompilerReport, warnings: Vec<Diagnostic>) {
        self.react_compiler = Some(report);
        self.pending = warnings;
    }

    /// Adds the warnings of React Compiler of the last bundle run to the warnings of the build.
    pub(crate) fn keep_pending(&mut self) {
        self.warnings.append(&mut self.pending);
    }

    /// The failure with `error` and all that was found (boxed: the error of a `Result` stays small).
    pub(crate) fn fail(mut self, error: BuildError) -> Box<FailedBuild> {
        self.keep_pending();
        Box::new(FailedBuild { error, warnings: self.warnings, react_compiler: self.react_compiler })
    }
}

/// A closure for `map_err` that makes a `BuildError::Io`.
pub(crate) fn io(action: &'static str, path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> BuildError {
    let path = path.into();
    move |source| BuildError::Io { action, path, source }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One value of each variant. The match inside has no catch-all arm: a new variant does not compile
    /// until it is listed here, and `every_variant_has_its_own_code_in_snake_case` then checks its code.
    fn one_of_each() -> Vec<BuildError> {
        let text = || "x".to_string();
        let io = || std::io::Error::other("cause");
        let facts = || PackageImportFacts { importer: text(), import: text(), package: text(), peer: text() };
        let all = vec![
            BuildError::AppDir { path: "a".into(), source: io() },
            BuildError::Io { action: "read", path: "a".into(), source: io() },
            BuildError::Bundler(BatchedBuildDiagnostic::new(vec![])),
            BuildError::Web(vec![]),
            BuildError::WebAndServer { web: Box::new(BuildError::Web(vec![])), server: Box::new(BuildError::ServerBundle(vec![])) },
            BuildError::NoEntryChunk,
            BuildError::Cancelled,
            BuildError::ServerBundle(vec![]),
            BuildError::ServerNodeBuiltin { module: text(), package: None, chain: vec![text()] },
            BuildError::ServerNativeAddon { package: text(), check: "file", chain: vec![] },
            BuildError::ServerImportsSchema { importer: text(), import: text() },
            BuildError::MigrationStepShape { file: text(), reason: text() },
            BuildError::SeedShape { file: text(), reason: text() },
            BuildError::ServerFieldsStale { reason: "absent", app: text(), file: text() },
            BuildError::ServerCrossPackageImport(Box::new(CrossPackageImport {
                importer: text(),
                import: text(),
                package: text(),
                other: text(),
            })),
            BuildError::ClientCrossPackageImport(Box::new(CrossPackageImport {
                importer: text(),
                import: text(),
                package: text(),
                other: text(),
            })),
            BuildError::PackageNotAPeer(Box::new(facts())),
            BuildError::PackageImportOptional(Box::new(facts())),
            BuildError::PackageImportUnknown(Box::new(facts())),
            BuildError::PackageExportMissing(Box::new(ExportMissing {
                importer: text(),
                import: text(),
                peer: text(),
                entry: text(),
                member: None,
                at: None,
            })),
            BuildError::PackageNpmNameTaken { npm: text(), first: text(), second: text() },
            BuildError::PackageImportNotPure { entry: text(), path: vec![text()] },
            BuildError::PackageImportOptionalForm(Box::new(OptionalForm {
                importer: text(),
                import: text(),
                line: 1,
                column: 1,
                form: text(),
            })),
            BuildError::PackageImportOptionalUse(Box::new(OptionalUse {
                importer: text(),
                import: text(),
                binding: text(),
                line: 1,
                column: 1,
                form: text(),
            })),
            BuildError::ServerImportOutsidePackage { importer: text() },
            BuildError::ServerDirRemoved,
            BuildError::ServerExternalImport { import: text(), chain: vec![] },
            BuildError::ServerRequire { call: text(), chain: vec![] },
            BuildError::RouteConflict { pattern: text(), first: text(), second: text() },
            BuildError::RouteConflictPackage { package: text(), file: text(), reason: text() },
            BuildError::RoutePublicDirMissing { package: text() },
            BuildError::NativeModuleMissing { package: text(), module: text(), reason: NativeModuleReason::NotListed },
            BuildError::AppPackageJson { reason: text() },
            BuildError::AppPackageRoutes { field: text(), reason: text() },
            BuildError::RustClientMissing { package: text(), npm: text() },
            BuildError::RustClientMoved { package: text(), npm: text() },
            BuildError::ClientPackageTwoCopies { package: text(), copies: text(), importer: text() },
            BuildError::RustClientPath { package: text(), field: "routes" },
            BuildError::RustClientDir { package: text(), other: text() },
            BuildError::InvalidRouteFile { file: text(), reason: text() },
            BuildError::MissingPlatformFallback { file: text(), fallback: text() },
            BuildError::ServerCodeImported { importer: text(), import: text(), chain: vec![text()], hint: None },
            BuildError::ClientCodeImported { importer: text(), import: text(), why: "x".into(), chain: vec![text()] },
            BuildError::EnvObject { file: text(), line: 1, column: 1, object: "process.env" },
            BuildError::AfterHookFunction { file: text(), line: 1, column: 1, reason: text() },
            BuildError::EnvFile { file: text(), line: 1, reason: text() },
            BuildError::Tsconfig { file: text(), reason: text() },
            BuildError::TsconfigOutsideApp { file: text(), alias: text(), target: text() },
            BuildError::Css { file: text(), line: 1, column: 1, message: text() },
            BuildError::DuplicateDeclaration { file: text(), line: 1, column: 1, name: text(), first_line: 1, first_column: 1 },
            BuildError::UnsupportedImport { importer: text(), import: text(), reason: text() },
            BuildError::FileRefused { importer: text(), import: text(), path: text(), reason: text() },
            BuildError::PackageMissing { package: text() },
            BuildError::UnsupportedVersion { package: text(), installed: text(), supported: text() },
            BuildError::Tailwind { file: text(), reason: text() },
            BuildError::Uniwind { reason: text() },
            BuildError::BuildScript { step: "x", source: crate::ScriptError::Thrown(text()) },
            BuildError::Public { path: text(), reason: text() },
            BuildError::OutputNotABuild { path: "a".into(), unexpected: text() },
            BuildError::OutputOlderFormat { path: "a".into(), manifest: "build.json", found: 1, current: 2 },
            BuildError::OutputDir { path: "a".into(), reason: text() },
            BuildError::SourceMapsDir { path: "a".into(), reason: text() },
            BuildError::CacheDir { path: "a".into(), reason: text() },
            BuildError::Random { source: getrandom::Error::UNSUPPORTED },
            BuildError::RouteChunk { route: text() },
            BuildError::SchemaBundle { file: text(), reasons: vec![] },
            BuildError::ManifestImport { file: text(), import: text() },
            BuildError::ManifestBundle { file: text(), reasons: vec![] },
            BuildError::PackageFileOutside { package: text(), file: text() },
            BuildError::HelpTopic { file: text(), reason: text() },
            BuildError::HelpLink { file: text(), link: text() },
            BuildError::HelpImage { file: text(), image: text() },
            BuildError::HelpToken { file: text(), token: text() },
            BuildError::HelpTokenTaken { token: text(), packages: vec![] },
            BuildError::HelpCondition { file: text(), setting: text() },
            BuildError::SettingsComponentMissing { package: text(), id: text(), component: text(), file: text().into() },
            BuildError::SlotEntryMissing { package: text(), slot: text(), module: text(), file: text().into() },
            BuildError::SlotNotAPeer { package: text(), slot: text(), definer: text() },
            BuildError::SlotUnknown { package: text(), slot: text() },
            BuildError::Native(vec![]),
            BuildError::NativeTransform { step: "flow-strip", file: text(), reason: text() },
            BuildError::WebTransform { step: "worklets", file: text(), reason: text() },
            BuildError::StalePatch { patch: "x", file: text() },
            BuildError::PatchPackage { file: text(), reason: text() },
            BuildError::NativeAsset { file: text(), reason: text() },
            BuildError::Hermes { reason: text() },
            BuildError::Fingerprint { reason: text() },
            BuildError::NativeAppName { reason: text() },
            BuildError::ReactCompilerConfig { reason: text() },
            BuildError::ReactCompilerReact { version: text(), problem: text() },
            BuildError::ReactCompilerOtherReact { file: text(), other: text(), app_react: text() },
            BuildError::IosGroupNotLinked { uses: text(), linked: text() },
            BuildError::IosLinkSetInvalid { file: text(), reason: text() },
            BuildError::IosLinkSetMissing,
            BuildError::FingerprintMismatch { given: text(), computed: text(), link_set: text() },
            BuildError::Update(crate::native::UpdateError::NoFingerprint),
            BuildError::InvalidBuildCommit,
            BuildError::InvalidSourceDateEpoch,
        ];
        // Compile-time check that the list is complete: this match names every variant.
        for error in &all {
            match error {
                BuildError::AppDir { .. }
                | BuildError::Io { .. }
                | BuildError::Bundler(_)
                | BuildError::Web(_)
                | BuildError::WebAndServer { .. }
                | BuildError::NoEntryChunk
                | BuildError::Cancelled
                | BuildError::ServerBundle(_)
                | BuildError::ServerNodeBuiltin { .. }
                | BuildError::ServerNativeAddon { .. }
                | BuildError::ServerImportsSchema { .. }
                | BuildError::MigrationStepShape { .. }
                | BuildError::SeedShape { .. }
                | BuildError::ServerFieldsStale { .. }
                | BuildError::ServerCrossPackageImport(_)
                | BuildError::ClientCrossPackageImport(_)
                | BuildError::PackageNotAPeer(_)
                | BuildError::PackageImportOptional(_)
                | BuildError::PackageImportUnknown(_)
                | BuildError::PackageExportMissing(_)
                | BuildError::PackageImportOptionalForm(_)
                | BuildError::PackageImportOptionalUse(_)
                | BuildError::PackageNpmNameTaken { .. }
                | BuildError::PackageImportNotPure { .. }
                | BuildError::ServerImportOutsidePackage { .. }
                | BuildError::ServerDirRemoved
                | BuildError::ServerExternalImport { .. }
                | BuildError::ServerRequire { .. }
                | BuildError::RouteConflict { .. }
                | BuildError::RouteConflictPackage { .. }
                | BuildError::RoutePublicDirMissing { .. }
                | BuildError::NativeModuleMissing { .. }
                | BuildError::AppPackageJson { .. }
                | BuildError::AppPackageRoutes { .. }
                | BuildError::RustClientMissing { .. }
                | BuildError::RustClientMoved { .. }
                | BuildError::ClientPackageTwoCopies { .. }
                | BuildError::RustClientPath { .. }
                | BuildError::RustClientDir { .. }
                | BuildError::InvalidRouteFile { .. }
                | BuildError::MissingPlatformFallback { .. }
                | BuildError::ServerCodeImported { .. }
                | BuildError::ClientCodeImported { .. }
                | BuildError::EnvObject { .. }
                | BuildError::AfterHookFunction { .. }
                | BuildError::EnvFile { .. }
                | BuildError::Tsconfig { .. }
                | BuildError::TsconfigOutsideApp { .. }
                | BuildError::Css { .. }
                | BuildError::DuplicateDeclaration { .. }
                | BuildError::UnsupportedImport { .. }
                | BuildError::FileRefused { .. }
                | BuildError::PackageMissing { .. }
                | BuildError::UnsupportedVersion { .. }
                | BuildError::Tailwind { .. }
                | BuildError::Uniwind { .. }
                | BuildError::BuildScript { .. }
                | BuildError::Public { .. }
                | BuildError::OutputNotABuild { .. }
                | BuildError::OutputOlderFormat { .. }
                | BuildError::OutputDir { .. }
                | BuildError::SourceMapsDir { .. }
                | BuildError::CacheDir { .. }
                | BuildError::Random { .. }
                | BuildError::RouteChunk { .. }
                | BuildError::SchemaBundle { .. }
                | BuildError::ManifestImport { .. }
                | BuildError::ManifestBundle { .. }
                | BuildError::PackageFileOutside { .. }
                | BuildError::HelpTopic { .. }
                | BuildError::HelpLink { .. }
                | BuildError::HelpImage { .. }
                | BuildError::HelpToken { .. }
                | BuildError::HelpTokenTaken { .. }
                | BuildError::HelpCondition { .. }
                | BuildError::SettingsComponentMissing { .. }
                | BuildError::SlotEntryMissing { .. }
                | BuildError::SlotNotAPeer { .. }
                | BuildError::SlotUnknown { .. }
                | BuildError::Native(_)
                | BuildError::NativeTransform { .. }
                | BuildError::WebTransform { .. }
                | BuildError::StalePatch { .. }
                | BuildError::PatchPackage { .. }
                | BuildError::NativeAsset { .. }
                | BuildError::Hermes { .. }
                | BuildError::Fingerprint { .. }
                | BuildError::NativeAppName { .. }
                | BuildError::ReactCompilerConfig { .. }
                | BuildError::ReactCompilerReact { .. }
                | BuildError::ReactCompilerOtherReact { .. }
                | BuildError::IosGroupNotLinked { .. }
                | BuildError::IosLinkSetInvalid { .. }
                | BuildError::IosLinkSetMissing
                | BuildError::FingerprintMismatch { .. }
                | BuildError::Update(_)
                | BuildError::InvalidBuildCommit
                | BuildError::InvalidSourceDateEpoch => {}
            }
        }
        all
    }

    #[test]
    fn every_variant_has_its_own_code_in_snake_case() {
        let errors = one_of_each();
        let mut codes: Vec<&str> = errors.iter().map(BuildError::code).collect();
        for code in &codes {
            assert!(
                !code.is_empty()
                    && code.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                    && !code.starts_with('_')
                    && !code.ends_with('_'),
                "{code} is not snake_case"
            );
        }
        let count = codes.len();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), count, "two variants share a code");
    }

    #[test]
    fn a_duplicate_declaration_is_one_diagnostic_with_its_place() {
        let error = BuildError::DuplicateDeclaration {
            file: "lib/dup.ts".into(),
            line: 2,
            column: 7,
            name: "a".into(),
            first_line: 1,
            first_column: 10,
        };
        let diagnostics = error.diagnostics();
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        let found = &diagnostics[0];
        assert_eq!(
            (found.code.as_str(), found.file.as_deref(), found.line, found.column),
            ("duplicate_declaration", Some("lib/dup.ts"), Some(2), Some(7))
        );
        assert!(found.message.contains("the name a is declared twice"), "{}", found.message);
        assert!(found.message.contains("line 1, column 10"), "{}", found.message);
        assert!(!found.message.starts_with("lib/dup.ts"), "{}", found.message);
    }

    #[test]
    fn the_diagnostics_of_an_error_carry_its_code_and_a_relative_file() {
        for error in one_of_each() {
            for diagnostic in error.diagnostics() {
                if !matches!(error, BuildError::Web(_) | BuildError::Native(_) | BuildError::WebAndServer { .. }) {
                    assert_eq!(diagnostic.code, error.code());
                }
                assert!(!diagnostic.file.as_deref().is_some_and(|f| f.starts_with('/')), "{diagnostic:?}");
            }
        }
        let css = BuildError::Css { file: "a.css".into(), line: 2, column: 5, message: "bad".into() };
        assert_eq!(css.diagnostics(), vec![Diagnostic::new("css_error", "bad").in_file("a.css").at(2, 5)]);
        let conflict = BuildError::RouteConflict { pattern: "/a".into(), first: "app/a.ts".into(), second: "app/a.tsx".into() };
        assert_eq!(conflict.diagnostics()[0].file.as_deref(), Some("app/a.ts"));
        assert!(conflict.diagnostics()[0].message.contains("app/a.tsx"));
        let both = BuildError::WebAndServer { web: Box::new(css), server: Box::new(BuildError::ServerBundle(vec![])) };
        let codes: Vec<String> = both.diagnostics().into_iter().map(|d| d.code).collect();
        assert_eq!(codes, ["css_error", "server_bundle_failed"]);
    }
}
