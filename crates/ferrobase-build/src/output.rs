//! The output of the web build as a product: the options, the manifest `build.json`, the safe write of
//! the output directory, and the reader that verifies a prebuilt directory. The native build
//! (`native::output`) uses the same safe write and reader steps with its own manifest, `native.json`;
//! a build of one kind never replaces a directory of the other.
//!
//! **Safe write.** A build never writes into the output directory. It writes into a new directory beside
//! it (`.<name>.building-<pid>-<n>`, the same parent, so that the last step is a rename on one file
//! system), writes `build.json` last, and then swaps: the old output is renamed to `.<name>.old-...`, the
//! new directory to `<name>`, and the old one is deleted. A failure before the swap deletes the new
//! directory and leaves the output as it was. A build that is killed leaves a `.building-*` or `.old-*`
//! directory; the next build removes the directories of exactly that pattern beside its output, and
//! nothing else. The output directory must be absent, empty, or a Ferrobase build, so that `--out .` or
//! `--out ~` can never delete files that are not the build's own. A directory is a Ferrobase build when
//! its `build.json` is a manifest of a format that this crate knows and every entry of the directory is
//! `build.json` or a file that the manifest lists (or a directory above one; the hashes need not match, so
//! a damaged build can be replaced, but an added file or directory cannot), or when it is exactly the
//! output of the thin slice: an `index.html` of the SPA and an `assets/` directory. An output inside the
//! `app/`, `lib/`, `packages/`, `public/` or `node_modules/` directory of the app is refused. A source map
//! directory is replaced when it is absent, empty, or holds only `.map` files beside the marker file
//! `.ferrobase-maps`, which the build writes into it.
//!
//! **Recovery.** A crash between the two renames of the swap leaves no output and one `.<name>.old-*`
//! directory: the last good output. When the output is absent, the next build renames the newest such
//! directory back (the newest by modification time, then by the greater name) before it removes the other
//! leftovers, so that a build that fails still leaves the last good output.
//!
//! **Build id.** SHA-256 over the pipeline version, the version of this crate, the options that change the
//! output (`minify`, the source map mode but not the directory), the React Compiler field (`no react compiler`,
//! or the compiler's name, version and options: an app in which the compiler changes no file still gets another
//! id when the compiler is turned on or off, or changes), the public env pairs, the sorted list of the path and
//! SHA-256 of every file of `files`, the text `server`, and the same list for the files of the server bundle
//! (`server.files`). So a change of server code alone changes the id: one id names the client code and the server
//! code that go together (spec 5.4). The id follows the content of the
//! output, which is exact by construction: a list of input files would have to name every file that a
//! build reads (a source, a lock file, a package of `node_modules`, a `.env`, a font) and one that it
//! misses would give two different builds one id. Equal outputs have equal ids; the id depends on no
//! absolute path, no time and no machine.
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
};

use sha2::{Digest, Sha256};

use crate::{
    env::BuildEnv,
    error::{BuildError, io},
    react_compiler::CompileWatch,
    server_module::STEPS_DIR,
};

/// The version of the build pipeline. It is part of the build id: a change of the pipeline that changes
/// the output for the same input must change this number.
///
/// 3: the server bundle has one entry module for each package, and the chunks of the files of one package are named for it.
/// 4: the server bundle has a standalone module for each data step with a `down` (`server/steps/`).
pub const PIPELINE_VERSION: u32 = 4;

/// The `formatVersion` that this crate writes and reads. Version 2 has the key `server` (spec 5.4) with one `entry` and its
/// `map`; version 3 has one entry module for each package, with its version, and the chunks (plan 4a-2, ruling 8); version
/// 4 adds `server.stepModules`, the stored module of each data step with a `down`, and `clientBuildId` (plan 4c); version
/// 5: `build.json` holds the build identity (`build`, G85). A build of format 1, 2, 3 or 4 is refused.
pub const FORMAT_VERSION: u32 = 5;

/// The directory of the output that holds the server bundle. The static handler serves only `files`, and no path
/// of `files` is under it.
pub(crate) const SERVER_DIR: &str = "server";

/// The size above which a `build.json` is no manifest: 16 MiB (the 300-route output has about 100 KB).
pub(crate) const MANIFEST_LIMIT: u64 = 16 * 1024 * 1024;

/// The name of the manifest, in the output root.
pub(crate) const MANIFEST_NAME: &str = "build.json";

/// A string that the `index.html` of the SPA holds (One's flag for an SPA), which marks the output of the
/// thin slice, which had no manifest.
pub(crate) const SPA_MARKER: &str = "__vxrnIsSPA";

/// The file that marks a source map directory as the build's own.
pub(crate) const MAPS_MARKER: &str = ".ferrobase-maps";

/// The directories of the app that hold its sources: an output inside one of them would delete sources or
/// be read as sources.
const SOURCE_DIRS: [&str; 5] = ["app", "lib", "packages", "public", "node_modules"];

/// Where `build_web` puts source maps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SourceMaps {
    /// No source maps, and no `sourceMappingURL` comment.
    #[default]
    None,
    /// A map for each `.js` and `.css` file, written to this directory under the same relative path as the
    /// file (`assets/entry-ab12.js.map`). The files have no `sourceMappingURL` comment. The directory is
    /// replaced as a whole, as the output is: it must be absent, empty, or hold `.map` files only, and it
    /// must be neither inside the output nor around it.
    Directory(PathBuf),
    /// The maps are in the output, beside their files, with the comment. The manifest lists them.
    Served,
}

/// A token with which a caller stops a build before the build changes the output. One token for each build.
///
/// A build has a short synchronous part at its end: the swap of the output directory. The swap asks the token
/// first, in the same section of code (`Cancel::commit`). Either the caller wins ([`Cancel::cancel`] returns
/// `true`: the swap never happens and the build ends with `BuildError::Cancelled`), or the build wins (`cancel`
/// returns `false`: the output is in place and the build is done). Nothing is both.
///
/// A step that waits on something outside the process (the Hermes compiler) also waits on
/// `Cancel::cancelled`, so a cancel stops it at once.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<CancelState>);

#[derive(Debug, Default)]
struct CancelState {
    state: AtomicU8,
    /// Wakes the steps that wait in [`Cancel::cancelled`].
    wake: tokio::sync::Notify,
}

const RUNNING: u8 = 0;
const CANCELLED: u8 = 1;
const COMMITTED: u8 = 2;

impl Cancel {
    /// A token that nobody has used.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stops the build. Returns `true` when the build can no longer change the output (it never will), and
    /// `false` when the build had already begun to swap the output in: it is done, and the caller should take its result.
    #[must_use]
    pub fn cancel(&self) -> bool {
        match self.0.state.compare_exchange(RUNNING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => {
                self.0.wake.notify_waiters();
                true
            }
            Err(state) => state == CANCELLED,
        }
    }

    /// Whether the token was cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.state.load(Ordering::SeqCst) == CANCELLED
    }

    /// Ends when the token is cancelled (at once when it already is); never for a token that is not.
    pub(crate) async fn cancelled(&self) {
        loop {
            let woken = self.0.wake.notified();
            let mut woken = std::pin::pin!(woken);
            // Registered before the check, so a cancel between the check and the wait still wakes this.
            woken.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            woken.await;
        }
    }

    /// Called by the build right before the swap: `false` when the caller has cancelled. A token that was
    /// committed already (a second build with the same token) is committed again.
    pub(crate) fn commit(&self) -> bool {
        match self.0.state.compare_exchange(RUNNING, COMMITTED, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => true,
            Err(state) => state == COMMITTED,
        }
    }
}

/// The options of `build_web`.
///
/// There is no time or memory limit here: the caller stops a build by dropping the future of `build_web`, and
/// the temporary directory is then deleted (`ferrobase build` does this for `--time-limit` and `--max-memory`).
/// The one cache is the React Compiler cache ([`BuildOptions::cache`]); Rolldown has no module cache here.
#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    /// Minify the JavaScript and the CSS.
    pub minify: bool,
    /// Where the source maps go.
    pub source_maps: SourceMaps,
    /// The environment of the build: the process environment (`process_environment`), or a map made for a
    /// test. Only the names that start with `FERROBASE_PUBLIC_` reach the output.
    pub env: BuildEnv,
    /// Stops the build before it changes the output (see [`Cancel`]). The default token is never cancelled.
    pub cancel: Cancel,
    /// The text that `server/ferrobase-fields.ts` of each package must have when its server code imports it, by package
    /// name (see [`crate::ServerPackageInput`]): the text differs by package, as the schemas that a package can address
    /// differ. A package with no entry is not checked.
    pub server_fields_modules: BTreeMap<String, String>,
    /// The `--app` text of the command as the user gave it, for the message of `server_fields_stale`.
    pub app_argument: String,
    /// The server build of the app when the caller built it already (with the same `server_fields_modules` and
    /// `app_argument`): the build writes it as it is and does not build it again. `None`: the build builds the packages
    /// that `packages/` holds as directories.
    pub server_bundle: Option<crate::ServerBundle>,
    /// Whether the build runs React Compiler on app and package source.
    pub react_compiler: ReactCompiler,
    /// The directory of the React Compiler cache, or none (no cache). The build reads the compiler's result of a
    /// file from it, and writes each new result into `<cache>/react-compiler/`; the output is the same with and
    /// without it. It must not be the output or the source map directory, inside or around one, or inside a source
    /// directory of the app; the build checks it before it writes, and does not create it before it writes an
    /// entry. A file in it that cannot be read is compiled again; a file that cannot be written is one warning
    /// `react_compiler_cache`. Nothing removes old entries. The directory is an input of the build: protect it as
    /// source.
    pub cache: Option<PathBuf>,
    /// The React Compiler compiles that run now ([`CompileWatch::running`]): the caller keeps a clone, to name the
    /// files when it stops the build. A compile that runs longer than the watch's threshold gives one log line at
    /// `warn`. The default watch has the threshold [`crate::SLOW_COMPILE`].
    pub watch: CompileWatch,
    /// The schema version of the server that the build is made for (the binary computes it from the compiled schemas and
    /// the migration files). The build defines the global `__FERROBASE_SCHEMA_VERSION__` as this text for the client code,
    /// and the build ids cover it. `None`: no define, and the client sends no schema version.
    pub schema_version: Option<String>,
    /// The inputs of the build that the caller records in `build.json` ([`BuildManifest::inputs`]): for `ferrobase build
    /// --data`, the package set and the schema inputs of the data directory. The build ids do not cover it: the ids name
    /// the output. `None`: no field.
    pub inputs: Option<serde_json::Value>,
}

/// Whether the build runs React Compiler.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReactCompiler {
    /// On, unless the app's `package.json` has `"ferrobase": { "reactCompiler": false }`, or the app has no
    /// `react` package.
    #[default]
    FromApp,
    /// Off.
    Off,
}

/// The size and the SHA-256 of one file of the output.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    /// The size in bytes.
    pub bytes: u64,
    /// The SHA-256 of the content, as 64 lower-case hex characters.
    pub sha256: String,
}

/// The entry module of one package in the output (plan 4a-2, ruling 8).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerPackageFile {
    /// The module, relative to the output: `server/<package>.js`.
    pub entry: String,
    /// The source map of the module, relative to the output: `server/<package>.js.map`.
    pub map: String,
    /// The package.
    pub name: String,
    /// The version of the package that the code was built from: `serve` loads a build only for the version that the app has.
    pub version: String,
}

/// A chunk of the server bundle that is no entry, in the output.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerModuleFile {
    /// The chunk, relative to the output: `server/chunk-<hash>.js` for a chunk that packages share, and
    /// `server/<package>_<hash>.js` for a chunk of the files of one package (a lazy `import()`).
    pub file: String,
    /// The source map of the chunk, relative to the output.
    pub map: String,
}

/// The stored module of one data step with a `down`, in the output (plan 4c, ruling 11). It has no source map.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerStepFile {
    /// The module, relative to the output: `server/steps/<package>/<stem>.js`.
    pub file: String,
    /// `<package>/<file stem>`: the key of the step.
    pub key: String,
    /// The package of the step.
    pub package: String,
}

/// The server bundle of an output directory (spec 5.4, plan 4a-2): the entry module of each package, the chunks that
/// they share, and their source maps, under `server/`. These files are never served: the static handler serves only
/// [`BuildManifest::files`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ServerFiles {
    /// Every file under `server/`, by relative path with `/`: the modules and their maps.
    pub files: BTreeMap<String, FileEntry>,
    /// The chunks that the packages share, in the order of their names.
    pub modules: Vec<ServerModuleFile>,
    /// The entry module of each package, in dependency order: the load order.
    pub packages: Vec<ServerPackageFile>,
    /// The stored module of each data step that has a `down`, in the order of the bundle.
    pub step_modules: Vec<ServerStepFile>,
}

impl ServerFiles {
    /// The path of the source map of the module `file`.
    fn map_of(file: &str) -> String {
        format!("{file}.map")
    }

    /// The listed packages and chunks of `bundle`, with no file digest yet.
    ///
    /// # Errors
    /// A step module that has no file name in `server/steps/` (`server_bundle_failed`).
    pub(crate) fn of_bundle(bundle: &crate::ServerBundle) -> Result<ServerFiles, BuildError> {
        let entries: Vec<&str> = bundle.packages.iter().map(|package| package.entry.as_str()).collect();
        let mut step_modules = Vec::new();
        for module in &bundle.step_modules {
            let Some(file) = module.file() else {
                return Err(BuildError::ServerBundle(vec![crate::Diagnostic::new(
                    "server_bundle_failed",
                    format!("the data step {:?} of the package {:?} has no file name in server/steps/", module.key, module.package),
                )]));
            };
            step_modules.push(ServerStepFile { file, key: module.key.clone(), package: module.package.clone() });
        }
        Ok(ServerFiles {
            files: BTreeMap::new(),
            modules: bundle
                .modules
                .iter()
                .filter(|module| !entries.contains(&module.file.as_str()))
                .map(|module| ServerModuleFile { file: module.file.clone(), map: Self::map_of(&module.file) })
                .collect(),
            packages: bundle
                .packages
                .iter()
                .map(|package| ServerPackageFile {
                    entry: package.entry.clone(),
                    map: Self::map_of(&package.entry),
                    name: package.name.clone(),
                    version: package.version.clone(),
                })
                .collect(),
            step_modules,
        })
    }

    /// Each file that the entries, the chunks and the step modules name, with the map of each entry and chunk: the files
    /// that `files` must list, in order.
    pub(crate) fn listed(&self) -> Vec<&str> {
        let mut all: Vec<&str> = self.packages.iter().flat_map(|p| [p.entry.as_str(), p.map.as_str()]).collect();
        all.extend(self.modules.iter().flat_map(|m| [m.file.as_str(), m.map.as_str()]));
        all.extend(self.step_modules.iter().map(|step| step.file.as_str()));
        all.sort_unstable();
        all
    }
}

/// The manifest of an output directory: `build.json`. The fields are in the order of the file, which is
/// the order of their names.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BuildManifest {
    /// The build identity (G85): the commit and build time of the app, the version and commit of each package, and the
    /// version of the server binary. The build id covers it; the client build id covers it only through the client files.
    pub build: ferrobase_data::BuildIdentity,
    /// A hash of the build pipeline, the options and the content of the output, the server bundle included.
    pub build_id: String,
    /// A hash of the client files, the public env and the schema version, with no part of the server bundle: a change of
    /// server code only keeps it. A web client reads it from the page (`<meta name="ferrobase-build">`) and sends it in
    /// `hello`, so a server-only swap does not close a web client.
    pub client_build_id: String,
    /// The entry chunk, relative to the output.
    pub entry: String,
    /// Every file of the output that a client can get, by relative path with `/`: all files except
    /// `build.json` and the server bundle.
    pub files: BTreeMap<String, FileEntry>,
    /// The version of this format: [`FORMAT_VERSION`].
    pub format_version: u32,
    /// The inputs that the caller of the build recorded ([`BuildOptions::inputs`]); the build ids do not cover them.
    /// Absent when the caller gave none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<serde_json::Value>,
    /// One's route key (`/(tabs)/home`, `/notes/[id]`) to the chunk of the route, layouts included.
    pub routes: BTreeMap<String, String>,
    /// The server bundle, which is never served.
    pub server: ServerFiles,
    /// The stylesheets in link order.
    pub styles: Vec<String>,
}

/// Whether `path` (relative, with `/`) is under the server directory, in any letter case (see [`fold_case`]): on a
/// file system that ignores case, `Server/x` and `ſerver/x` (U+017F, long s) are files of `server/`.
pub(crate) fn is_server_path(path: &str) -> bool {
    path.split_once('/').is_some_and(|(first, _)| fold_case(first) == SERVER_DIR)
}

/// `name` with its letter case removed, as a case-insensitive file system compares names: each character to its
/// upper case, then that to its lower case (`char::to_uppercase`, `char::to_lowercase`; Unicode's full mappings).
/// Thus `S`, `s` and `ſ` (U+017F) all give `s`, `K` (U+212A, Kelvin) gives `k`, and `ß` gives `ss`.
///
/// The limit: this is close to Unicode case folding, not equal to it for every character, and it does no Unicode
/// normalization (a letter with a combining mark stays two characters). APFS and NTFS also compare case only, by
/// their own tables, so a name that this function keeps apart can still be one name on such a system. A name
/// that it folds together is one name on both.
pub(crate) fn fold_case(name: &str) -> String {
    name.chars().flat_map(char::to_uppercase).flat_map(char::to_lowercase).collect()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The size and hash of the file at `path`, read in blocks.
pub(crate) fn digest_file(path: &Path) -> std::io::Result<FileEntry> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut bytes = 0u64;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        bytes += n as u64;
    }
    Ok(FileEntry { bytes, sha256: hex(&hasher.finalize()) })
}

/// Adds one field to a hash, with its length first, so that no two lists of fields give one input.
pub(crate) fn put(hasher: &mut Sha256, field: &str) {
    hasher.update((field.len() as u64).to_be_bytes());
    hasher.update(field.as_bytes());
}

/// Starts a hash with everything that the client part of a build depends on: the pipeline, the options, the public env,
/// the schema version and the client files. The two ids of a build start with it, under their own tag.
fn client_hasher(tag: &str, parts: &ManifestParts<'_>, files: &BTreeMap<String, FileEntry>) -> Sha256 {
    let ManifestParts { options, public_env, react_compiler, schema_version, .. } = *parts;
    let mut hasher = Sha256::new();
    put(&mut hasher, tag);
    put(&mut hasher, &PIPELINE_VERSION.to_string());
    put(&mut hasher, env!("CARGO_PKG_VERSION"));
    put(&mut hasher, if options.minify { "minify" } else { "no minify" });
    put(
        &mut hasher,
        match options.source_maps {
            SourceMaps::None => "no maps",
            SourceMaps::Directory(_) => "maps in a directory",
            SourceMaps::Served => "maps served",
        },
    );
    put(&mut hasher, react_compiler);
    put(&mut hasher, &public_env.len().to_string());
    for (name, value) in public_env {
        put(&mut hasher, name);
        put(&mut hasher, value);
    }
    // The schema version is a define of the client code, so the files hold it; it is also a field of its own, so that the
    // ids name it also where a build leaves no trace of it in the files.
    match schema_version {
        Some(version) => {
            put(&mut hasher, "schema version");
            put(&mut hasher, version);
        }
        None => put(&mut hasher, "no schema version"),
    }
    put(&mut hasher, &files.len().to_string());
    for (path, entry) in files {
        put(&mut hasher, path);
        put(&mut hasher, &entry.sha256);
    }
    hasher
}

/// The client build id: the client files and the public env, and no part of the server bundle. A web client reads it
/// from the page and sends it in `hello`; a change of server code only keeps it.
fn client_build_id(parts: &ManifestParts<'_>, files: &BTreeMap<String, FileEntry>) -> String {
    hex(&client_hasher("ferrobase client build id", parts, files).finalize())
}

/// The build id: see the module documentation. The files of `files` come first, then the text `server`, then the
/// files of `server`: one id names the client code and the server code that go together.
fn build_id(parts: &ManifestParts<'_>, files: &BTreeMap<String, FileEntry>, server: &BTreeMap<String, FileEntry>) -> String {
    let mut hasher = client_hasher("ferrobase build id", parts, files);
    put(&mut hasher, SERVER_DIR);
    put(&mut hasher, &server.len().to_string());
    for (path, entry) in server {
        put(&mut hasher, path);
        put(&mut hasher, &entry.sha256);
    }
    // The load order of the packages is code too: two builds with the same files and another order are not one build.
    put(&mut hasher, &parts.server.packages.len().to_string());
    for package in &parts.server.packages {
        put(&mut hasher, &package.name);
        put(&mut hasher, &package.version);
        put(&mut hasher, &package.entry);
    }
    // The identity is in the client files only where client code imports `ferrobase:packages`. As a field of its own, the
    // build id names it also when no code imports it, so `build.json` never differs under one build id. The client build
    // id covers it only through the client files: an install of a server package or a new commit that leaves the client
    // bytes as they are keeps each client current.
    put(&mut hasher, "build identity");
    put(&mut hasher, &parts.build.to_json());
    hex(&hasher.finalize())
}

/// What `write_manifest` needs from the build besides the files.
pub(crate) struct ManifestParts<'a> {
    pub(crate) options: &'a BuildOptions,
    /// The build identity that the client code was built with (`BuildInputs::build`).
    pub(crate) build: &'a ferrobase_data::BuildIdentity,
    pub(crate) public_env: &'a [(String, String)],
    pub(crate) entry: String,
    pub(crate) styles: Vec<String>,
    pub(crate) routes: BTreeMap<String, String>,
    /// The server bundle that the output holds: its packages and chunks (`ServerFiles::of_bundle`).
    pub(crate) server: ServerFiles,
    /// The React Compiler field of the id (`ReactCompilerReport::id_text`).
    pub(crate) react_compiler: &'a str,
    /// The schema version that the client code was defined with (`BuildOptions::schema_version`).
    pub(crate) schema_version: Option<&'a str>,
}

/// Hashes every file under `dir`, makes the manifest and writes `build.json` into `dir`, last. The files under
/// `server/` go to `server.files`, and every other file to `files`.
pub(crate) fn write_manifest(dir: &Path, parts: ManifestParts<'_>) -> Result<BuildManifest, BuildError> {
    let (server, files): (BTreeMap<_, _>, BTreeMap<_, _>) = digest_tree(dir)?.into_iter().partition(|(path, _)| is_server_path(path));
    let manifest = BuildManifest {
        build: parts.build.clone(),
        build_id: build_id(&parts, &files, &server),
        client_build_id: client_build_id(&parts, &files),
        entry: parts.entry,
        files,
        format_version: FORMAT_VERSION,
        inputs: parts.options.inputs.clone(),
        routes: parts.routes,
        server: ServerFiles { files: server, ..parts.server },
        styles: parts.styles,
    };
    write_json(&dir.join(MANIFEST_NAME), &manifest)?;
    Ok(manifest)
}

/// Writes `value` to `path` as pretty JSON with a final newline.
pub(crate) fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<(), BuildError> {
    let text = serde_json::to_string_pretty(value).map_err(|e| io("write", path)(std::io::Error::other(e)))? + "\n";
    std::fs::write(path, text).map_err(io("write", path))
}

/// The size and SHA-256 of every file under `dir`, by relative path with `/`. Anything that is not a
/// regular file or a directory is an error.
pub(crate) fn digest_tree(dir: &Path) -> Result<BTreeMap<String, FileEntry>, BuildError> {
    let mut files = BTreeMap::new();
    for entry in walkdir::WalkDir::new(dir).follow_links(false).sort_by_file_name() {
        let entry = entry.map_err(|e| {
            let path = e.path().map_or_else(|| dir.to_path_buf(), Path::to_path_buf);
            io("read", path)(e.into_io_error().unwrap_or_else(|| std::io::Error::other("cannot walk the directory")))
        })?;
        if entry.file_type().is_dir() {
            continue;
        }
        let relative = entry.path().strip_prefix(dir).unwrap_or(entry.path());
        let name = relative.to_str().ok_or_else(|| io("read", entry.path())(std::io::Error::other("the name is not valid UTF-8")))?;
        if !entry.file_type().is_file() {
            return Err(io("read", entry.path())(std::io::Error::other("not a regular file")));
        }
        files.insert(name.replace('\\', "/"), digest_file(entry.path()).map_err(io("read", entry.path()))?);
    }
    Ok(files)
}

// The safe write.

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A directory that is being built beside its destination. It is deleted when it is dropped, unless it was
/// moved into place.
#[derive(Debug)]
pub(crate) struct Staging {
    path: PathBuf,
    armed: bool,
}

impl Staging {
    /// The path of the directory.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.armed
            && let Err(error) = std::fs::remove_dir_all(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.path.display(), %error, "cannot delete the temporary directory of a failed build");
        }
    }
}

/// A directory that a build replaces as a whole: the output, or the directory of the source maps.
#[derive(Debug)]
pub(crate) struct Destination {
    path: PathBuf,
    parent: PathBuf,
    name: String,
}

/// `path` as an absolute path with `.` and `..` removed and the symlinks of its parent directories
/// resolved. The last component is not resolved and need not exist; the parent directories need not exist.
fn resolve(path: &Path) -> Result<PathBuf, BuildError> {
    let absolute = std::path::absolute(path).map_err(io("read", path))?;
    let mut normal = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other.as_os_str()),
        }
    }
    let Some(name) = normal.file_name().map(std::ffi::OsStr::to_os_string) else {
        return Err(BuildError::OutputDir { path: path.to_path_buf(), reason: "it has no name (it is the root of a file system)".into() });
    };
    let mut existing = normal.parent().map_or_default(Path::to_path_buf);
    let mut missing = Vec::new();
    while std::fs::symlink_metadata(&existing).is_err() {
        match existing.file_name().map(std::ffi::OsStr::to_os_string) {
            Some(part) => missing.push(part),
            None => break,
        }
        existing.pop();
    }
    let mut parent = existing.canonicalize().map_err(io("read", &existing))?;
    parent.extend(missing.iter().rev());
    Ok(parent.join(name))
}

/// Whether `path` exists (a symlink counts, whatever it points to).
fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn is_leftover(name: &str, of: &str) -> bool {
    [".building-", ".old-"].iter().any(|kind| {
        name.strip_prefix(&format!(".{of}{kind}"))
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    })
}

impl Destination {
    /// The output directory `path` for an app at `app` (canonical).
    ///
    /// # Errors
    ///
    /// A file, a symlink, a directory around the app, or a directory that is not empty and holds no
    /// Ferrobase build.
    pub(crate) fn output(path: &Path, app: &Path) -> Result<Self, BuildError> {
        Self::output_of(path, app, OutputKind::Web)
    }

    /// The output directory `path` of a native build for an app at `app` (canonical): as
    /// [`Destination::output`], with `native.json` as the manifest that makes a directory a build.
    ///
    /// # Errors
    ///
    /// As [`Destination::output`].
    pub(crate) fn native_output(path: &Path, app: &Path) -> Result<Self, BuildError> {
        Self::output_of(path, app, OutputKind::Native)
    }

    fn output_of(path: &Path, app: &Path, kind: OutputKind) -> Result<Self, BuildError> {
        let destination = Self::at(path)?;
        let refuse = |reason: &str| BuildError::OutputDir { path: destination.path.clone(), reason: reason.into() };
        if let Some(dir) = SOURCE_DIRS.iter().find(|dir| destination.path.starts_with(app.join(dir))) {
            return Err(refuse(&format!("it is inside the {dir}/ directory of the app, which holds sources")));
        }
        if exists(&destination.path) {
            let meta = std::fs::symlink_metadata(&destination.path).map_err(io("read", &destination.path))?;
            if meta.file_type().is_symlink() {
                return Err(refuse("it is a symlink; the build replaces the directory, so it does not follow one"));
            }
            if !meta.is_dir() {
                return Err(refuse("it is a file, not a directory"));
            }
            if app.starts_with(&destination.path) {
                return Err(refuse(
                    "it holds the app directory (or is it); the build replaces the whole output directory and would delete the app",
                ));
            }
            if let Some(unexpected) = first_unexpected(&destination.path, kind)? {
                if let Some(found) = kind.older_format(&destination.path) {
                    return Err(BuildError::OutputOlderFormat {
                        path: destination.path.clone(),
                        manifest: kind.manifest_name(),
                        found,
                        current: kind.format_version(),
                    });
                }
                return Err(BuildError::OutputNotABuild { path: destination.path.clone(), unexpected });
            }
        } else if app.starts_with(&destination.path) {
            return Err(refuse("it holds the app directory"));
        }
        destination.recover();
        destination.remove_leftovers();
        Ok(destination)
    }

    /// The directory `path` for source maps; `output` is the output directory.
    ///
    /// # Errors
    ///
    /// A directory inside the output or around it, a file or a symlink, or one that holds files that are
    /// no source maps.
    pub(crate) fn maps(path: &Path, output: &Self) -> Result<Self, BuildError> {
        let destination = Self::at(path)?;
        let refuse = |reason: &str| BuildError::SourceMapsDir { path: destination.path.clone(), reason: reason.into() };
        if destination.path.starts_with(&output.path) || output.path.starts_with(&destination.path) {
            return Err(refuse("it is inside the output directory or around it; the maps must be outside, as the build replaces both"));
        }
        if exists(&destination.path) {
            let meta = std::fs::symlink_metadata(&destination.path).map_err(io("read", &destination.path))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(refuse("it is a symlink or a file, not a directory"));
            }
            let marked = std::fs::symlink_metadata(destination.path.join(MAPS_MARKER)).is_ok_and(|m| m.is_file());
            let mut first = None;
            for entry in walkdir::WalkDir::new(&destination.path).follow_links(false).sort_by_file_name().min_depth(1) {
                let entry = entry.map_err(|e| {
                    let at = e.path().map_or_else(|| destination.path.clone(), Path::to_path_buf);
                    io("read", at)(e.into_io_error().unwrap_or_else(|| std::io::Error::other("cannot walk the directory")))
                })?;
                let relative = entry.path().strip_prefix(&destination.path).unwrap_or(entry.path()).to_path_buf();
                let own = entry.file_type().is_dir()
                    || (entry.file_type().is_file()
                        && (relative == Path::new(MAPS_MARKER) || entry.path().extension().is_some_and(|e| e == "map")));
                first.get_or_insert_with(|| relative.clone());
                if !own {
                    return Err(refuse(&format!(
                        "it holds {}, which is no source map; the build replaces the whole directory, so use an empty one or one of an earlier build",
                        relative.display()
                    )));
                }
            }
            if let (Some(first), false) = (first, marked) {
                return Err(refuse(&format!(
                    "it holds {} and has no {MAPS_MARKER} file, which the build writes into the directory that it makes; the build replaces the whole directory, so use an empty one or one of an earlier build",
                    first.display()
                )));
            }
        }
        destination.recover();
        destination.remove_leftovers();
        Ok(destination)
    }

    fn at(path: &Path) -> Result<Self, BuildError> {
        let path = resolve(path)?;
        let parent = path.parent().map_or_default(Path::to_path_buf);
        let name = path.file_name().map_or_default(|n| n.to_string_lossy().into_owned());
        Ok(Self { path, parent, name })
    }

    /// A crash between the two renames of a swap leaves no destination and the last good one as a
    /// `.<name>.old-*` directory. When the destination is absent, the newest such directory (by modification
    /// time, then by the greater name) is renamed back. The others are for `remove_leftovers`.
    fn recover(&self) {
        if exists(&self.path) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&self.parent) else { return };
        let newest = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|entry| {
                is_leftover(&entry.file_name().to_string_lossy(), &self.name) && entry.file_name().to_string_lossy().contains(".old-")
            })
            .map(|entry| (entry.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), entry.file_name(), entry.path()))
            .max();
        if let Some((_, _, old)) = newest {
            match std::fs::rename(&old, &self.path) {
                Ok(()) => {
                    tracing::warn!(path = %self.path.display(), "a build was killed while it replaced the output; the last good output is back");
                }
                Err(error) => tracing::warn!(path = %old.display(), %error, "cannot put the last good output back"),
            }
        }
    }

    /// Removes the directories of a killed build: exactly `.<name>.building-*` and `.<name>.old-*` in the
    /// parent of the destination (letters, digits and `-` after the dash), and nothing else.
    fn remove_leftovers(&self) {
        let Ok(entries) = std::fs::read_dir(&self.parent) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_leftover(&name, &self.name) && entry.file_type().is_ok_and(|t| t.is_dir()) {
                tracing::info!(path = %entry.path().display(), "removing the directory of a build that did not finish");
                if let Err(error) = std::fs::remove_dir_all(entry.path()) {
                    tracing::warn!(path = %entry.path().display(), %error, "cannot remove it");
                }
            }
        }
    }

    fn sibling(&self, kind: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        self.parent.join(format!(".{}.{kind}-{}-{n}", self.name, std::process::id()))
    }

    /// A new, empty directory beside the destination, to build in.
    ///
    /// # Errors
    ///
    /// The parent cannot be created or written.
    pub(crate) fn stage(&self) -> Result<Staging, BuildError> {
        std::fs::create_dir_all(&self.parent).map_err(io("create", &self.parent))?;
        let path = self.sibling("building");
        std::fs::create_dir(&path).map_err(io("create", &path))?;
        Ok(Staging { path, armed: true })
    }

    /// Moves `stage` into place: the old directory (when there is one) is renamed away, `stage` takes its
    /// name, and the old directory is deleted. A failure puts the old directory back.
    ///
    /// # Errors
    ///
    /// A rename fails; the destination is then as it was.
    pub(crate) fn replace(&self, mut stage: Staging) -> Result<(), BuildError> {
        if exists(&self.path) {
            let old = self.sibling("old");
            std::fs::rename(&self.path, &old).map_err(io("replace", &self.path))?;
            if let Err(error) = std::fs::rename(&stage.path, &self.path) {
                // Put the old directory back; the staging directory goes with the guard.
                if let Err(restore) = std::fs::rename(&old, &self.path) {
                    tracing::error!(old = %old.display(), %restore, "cannot put the old output back; it is in the old directory");
                }
                return Err(io("replace", &self.path)(error));
            }
            stage.armed = false;
            if let Err(error) = std::fs::remove_dir_all(&old) {
                tracing::warn!(path = %old.display(), %error, "cannot delete the old output; the next build removes it");
            }
        } else {
            std::fs::rename(&stage.path, &self.path).map_err(io("replace", &self.path))?;
            stage.armed = false;
        }
        Ok(())
    }
}

/// The manifest of `dir` when it has a `build.json` that parses as a manifest of the format that this crate
/// reads. A `build.json` of another tool (Cordova has one) is not one.
fn known_manifest(dir: &Path) -> Option<BuildManifest> {
    let path = dir.join(MANIFEST_NAME);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MANIFEST_LIMIT {
        return None;
    }
    let value: serde_json::Value = ferrobase_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
    if value.get("formatVersion") != Some(&serde_json::json!(FORMAT_VERSION)) {
        return None;
    }
    ferrobase_json::from_value(value).ok()
}

/// The kind of output directory that a build replaces: each kind has its own manifest, and a build of
/// one kind never replaces a directory of the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputKind {
    /// `build.json`; the output of the thin slice counts too.
    Web,
    /// `native.json`.
    Native,
}

impl OutputKind {
    fn manifest_name(self) -> &'static str {
        match self {
            OutputKind::Web => MANIFEST_NAME,
            OutputKind::Native => crate::native::output::NATIVE_MANIFEST_NAME,
        }
    }

    /// The `formatVersion` that this crate writes into the manifest of this kind.
    fn format_version(self) -> u32 {
        match self {
            OutputKind::Web => FORMAT_VERSION,
            OutputKind::Native => crate::native::output::NATIVE_FORMAT_VERSION,
        }
    }

    /// The `formatVersion` of the manifest of `dir`, when the manifest is one of an older Ferrobase: it has a
    /// `buildId` and a whole `formatVersion` from 1 to below the one that this crate writes. A manifest of another
    /// tool, with no such fields, is not one.
    fn older_format(self, dir: &Path) -> Option<u64> {
        let path = dir.join(self.manifest_name());
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MANIFEST_LIMIT {
            return None;
        }
        let value: serde_json::Value = ferrobase_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
        value.get("buildId")?.as_str()?;
        let found = value.get("formatVersion")?.as_u64()?;
        (1..u64::from(self.format_version())).contains(&found).then_some(found)
    }

    /// The files that the manifest of `dir` lists, when `dir` has a manifest of this kind that this crate reads.
    fn listed_files(self, dir: &Path) -> Option<Vec<String>> {
        match self {
            OutputKind::Web => known_manifest(dir).map(|m| m.files.into_keys().chain(m.server.files.into_keys()).collect()),
            OutputKind::Native => crate::native::output::known_native_manifest(dir).map(|m| m.files.into_keys().collect()),
        }
    }
}

/// `None` when the build may replace `dir`: it is empty, a build of this format with nothing in it that the
/// manifest does not list, or (for the web) the output of the thin slice. Else the first path that is not
/// the build's own (relative, with `/`; for a directory with no known manifest, its first entry by name).
fn first_unexpected(dir: &Path, kind: OutputKind) -> Result<Option<String>, BuildError> {
    let walk = |dir: &Path| walkdir::WalkDir::new(dir).follow_links(false).sort_by_file_name().min_depth(1).into_iter();
    let relative = |entry: &walkdir::DirEntry| entry.path().strip_prefix(dir).unwrap_or(entry.path()).to_string_lossy().replace('\\', "/");
    let read_error = |e: walkdir::Error| {
        let at = e.path().map_or_else(|| dir.to_path_buf(), Path::to_path_buf);
        io("read", at)(e.into_io_error().unwrap_or_else(|| std::io::Error::other("cannot walk the directory")))
    };
    let mut top = Vec::new();
    for entry in walk(dir).filter(|e| e.as_ref().map_or(true, |e| e.depth() == 1)) {
        top.push(entry.map_err(read_error)?);
    }
    let Some(first) = top.first() else { return Ok(None) };
    if let Some(listed) = kind.listed_files(dir) {
        let listed: std::collections::BTreeSet<String> = listed.into_iter().collect();
        let mut parents = std::collections::BTreeSet::new();
        for file in &listed {
            for (at, _) in file.match_indices('/') {
                parents.insert(file[..at].to_string());
            }
        }
        for entry in walk(dir) {
            let entry = entry.map_err(read_error)?;
            let name = relative(&entry);
            let own = if entry.file_type().is_dir() {
                parents.contains(&name)
            } else {
                entry.file_type().is_file() && (name == kind.manifest_name() || listed.contains(&name))
            };
            if !own {
                return Ok(Some(name));
            }
        }
        return Ok(None);
    }
    if kind == OutputKind::Native {
        return Ok(Some(first.file_name().to_string_lossy().into_owned()));
    }
    let index = dir.join("index.html");
    let names: Vec<String> = top.iter().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let assets = std::fs::symlink_metadata(dir.join("assets")).is_ok_and(|m| m.is_dir());
    let spa = std::fs::symlink_metadata(&index).is_ok_and(|m| m.is_file())
        && std::fs::File::open(&index).is_ok_and(|file| {
            let mut head = String::new();
            file.take(64 * 1024).read_to_string(&mut head).is_ok() && head.contains(SPA_MARKER)
        });
    if assets && spa && names == ["assets", "index.html"] {
        return Ok(None);
    }
    // Not the thin slice either: name the first entry that it would not have.
    let stray = names.iter().find(|name| !matches!(name.as_str(), "index.html" | "assets"));
    Ok(Some(stray.cloned().unwrap_or_else(|| first.file_name().to_string_lossy().into_owned())))
}

// The reader.

/// Why `read_manifest` (or `read_native_manifest`) refused a directory. Each variant names the file;
/// `manifest` is the manifest's name, `build.json` or `native.json`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ManifestError {
    /// A file cannot be read (the manifest first of all).
    #[error("cannot read {file}: {source}")]
    Read {
        /// The file, relative to the directory.
        file: String,
        /// The cause.
        source: std::io::Error,
    },
    /// The manifest is no valid manifest: no JSON, an unknown or missing key, a wrong type or value.
    #[error("{manifest} is not a valid manifest: {reason}")]
    Invalid {
        /// The manifest.
        manifest: &'static str,
        /// Why.
        reason: String,
    },
    /// The manifest has a `formatVersion` that this version does not know.
    #[error("{manifest} has formatVersion {found}; this version supports formatVersion {supported} only")]
    UnsupportedVersion {
        /// The manifest.
        manifest: &'static str,
        /// The value found, as JSON text.
        found: String,
        /// The version that this crate reads.
        supported: u32,
    },
    /// A path in the manifest that could leave the directory or is not a clean relative path.
    #[error("{manifest} lists the path {path:?}: {reason}")]
    BadPath {
        /// The manifest.
        manifest: &'static str,
        /// The path as written.
        path: String,
        /// Why.
        reason: String,
    },
    /// A path that the manifest names in a role (the entry, a style, a route, the index, the launch
    /// file, the server entry, the server map) is not in its list of files (`files`, or `server.files` for the
    /// server bundle).
    #[error("{manifest} names {path} as {role}, but does not list it under files")]
    NotListed {
        /// The manifest.
        manifest: &'static str,
        /// The path.
        path: String,
        /// `the entry`, `a style`, `a route`, `the index`, `the launch file`, `the server entry` or `the server map`.
        role: String,
    },
    /// A listed file does not exist.
    #[error("{file} is listed in {manifest} but does not exist")]
    Missing {
        /// The manifest.
        manifest: &'static str,
        /// The file.
        file: String,
    },
    /// A listed file, or something in its place, is not a regular file (a symlink, a directory), or a
    /// directory above it is a symlink.
    #[error("{file} is not a regular file")]
    NotAFile {
        /// The file.
        file: String,
    },
    /// A listed file has another size or hash than the manifest says.
    #[error("{file} does not match {manifest}: {reason}")]
    Mismatch {
        /// The manifest.
        manifest: &'static str,
        /// The file.
        file: String,
        /// The listed and the real size or hash.
        reason: String,
    },
    /// A file in the directory that the manifest does not list.
    #[error("{file} is in the output directory but {manifest} does not list it")]
    Unlisted {
        /// The manifest.
        manifest: &'static str,
        /// The file.
        file: String,
    },
}

/// Parses `text` as JSON only to find an object with a key twice (`serde_json` would keep the last one,
/// and another reader might keep the first).
///
/// # Errors
///
/// The text is no JSON, or an object has a key twice.
pub fn no_duplicate_keys(text: &str) -> Result<(), serde_json::Error> {
    use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};

    struct Check;

    impl<'de> DeserializeSeed<'de> for Check {
        type Value = ();

        fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
            deserializer.deserialize_any(self)
        }
    }

    impl<'de> Visitor<'de> for Check {
        type Value = ();

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("JSON")
        }

        fn visit_bool<E: Error>(self, _: bool) -> Result<(), E> {
            Ok(())
        }

        fn visit_i64<E: Error>(self, _: i64) -> Result<(), E> {
            Ok(())
        }

        fn visit_u64<E: Error>(self, _: u64) -> Result<(), E> {
            Ok(())
        }

        fn visit_f64<E: Error>(self, _: f64) -> Result<(), E> {
            Ok(())
        }

        fn visit_str<E: Error>(self, _: &str) -> Result<(), E> {
            Ok(())
        }

        fn visit_unit<E: Error>(self) -> Result<(), E> {
            Ok(())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            while seq.next_element_seed(Check)?.is_some() {}
            Ok(())
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let mut seen = std::collections::BTreeSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !seen.insert(key.clone()) {
                    return Err(A::Error::custom(format!("the key {key:?} is in the same object twice (duplicate key)")));
                }
                map.next_value_seed(Check)?;
            }
            Ok(())
        }
    }

    let mut deserializer = serde_json::Deserializer::from_str(text);
    Check.deserialize(&mut deserializer)?;
    deserializer.end()
}

/// Checks that `path` is a clean relative path: forward slashes, no empty, `.` or `..` part, no
/// drive letter, no NUL byte, and not the manifest itself.
fn check_path(manifest: &'static str, path: &str) -> Result<(), ManifestError> {
    let bad = |reason: &str| Err(ManifestError::BadPath { manifest, path: path.to_string(), reason: reason.into() });
    if path.is_empty() {
        return bad("the path is empty");
    }
    if path.contains('\0') || path.contains('\\') {
        return bad("the path has a NUL byte or a backslash; paths use /");
    }
    if path.starts_with('/') {
        return bad("the path is absolute; it must be relative to the output directory");
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return bad("the path starts with a drive letter");
    }
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return bad("the path has an empty, `.` or `..` part; it must be a clean path below the output directory");
        }
    }
    if path == manifest {
        return bad("the manifest does not list itself");
    }
    Ok(())
}

fn read_error<'a>(manifest: &'static str, file: &'a str) -> impl FnOnce(std::io::Error) -> ManifestError + 'a {
    move |source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            ManifestError::Missing { manifest, file: file.to_string() }
        } else {
            ManifestError::Read { file: file.to_string(), source }
        }
    }
}

/// Reads `<dir>/build.json` and verifies the directory against it.
///
/// The checks: the manifest has the keys of [`BuildManifest`] and no other, and a `formatVersion` that
/// this version reads (a manifest of version 1 has no server bundle and is refused); every path is a clean
/// relative path below the directory (no `..`, no leading `/`, no backslash); no path of `files` is under
/// `server/` (in any letter case), and every path of `server.files` is; `entry`, each style and each route are
/// listed files, `index.html` is listed, and the entry and the map of each package, and the file and the map of each
/// chunk, are listed server files, which no other server file is; every
/// listed file (of `files` and of `server.files`) exists, is a regular file with no symlink above it, and has
/// the listed size and SHA-256; and no other file is in the directory (a directory of the build is replaced as
/// a whole, so a file that the build did not write was added after it). Every error names the file.
///
/// The cost is one read and one SHA-256 of every file of the output.
///
/// # Errors
///
/// See [`ManifestError`].
pub fn read_manifest(dir: &Path) -> Result<BuildManifest, ManifestError> {
    let reader = ManifestReader { dir, name: MANIFEST_NAME };
    let manifest: BuildManifest = reader.parse(FORMAT_VERSION)?;
    // The id goes into the HTML of each page and into the `hello` of each web client (at most 128 printable ASCII): the
    // build writes a SHA-256, and a manifest of another form is not one that a build wrote.
    if manifest.client_build_id.len() != 64 || !manifest.client_build_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(ManifestError::Invalid {
            manifest: MANIFEST_NAME,
            reason: "clientBuildId is not 64 lowercase hexadecimal characters".into(),
        });
    }
    let all: BTreeMap<String, FileEntry> =
        manifest.files.iter().chain(&manifest.server.files).map(|(p, e)| (p.clone(), e.clone())).collect();
    reader.check_files(&all)?;
    let bad = |path: &str, reason: &str| ManifestError::BadPath { manifest: MANIFEST_NAME, path: path.to_string(), reason: reason.into() };
    if let Some(path) = manifest.files.keys().find(|path| is_server_path(path)) {
        return Err(bad(path, "it is under server/, which holds the server bundle; a file under server/ is never served"));
    }
    if let Some(path) = manifest.server.files.keys().find(|path| !path.starts_with("server/")) {
        return Err(bad(path, "it is listed as a file of the server bundle, but it is not under server/"));
    }
    reader.listed(&manifest.files, &manifest.entry, "the entry")?;
    for style in &manifest.styles {
        reader.listed(&manifest.files, style, "a style")?;
    }
    for chunk in manifest.routes.values() {
        reader.listed(&manifest.files, chunk, "a route")?;
    }
    if !manifest.files.contains_key("index.html") {
        return Err(ManifestError::NotListed { manifest: MANIFEST_NAME, path: "index.html".into(), role: "the index".into() });
    }
    check_server_listing(&reader, &manifest.server)?;
    reader.verify(&all, &[])?;
    Ok(manifest)
}

/// The packages and chunks of `server` are listed server files, each package has its entry `server/<name>.js` and each map
/// is the file with `.map`, and no file of `server.files` is left out of the packages and the chunks.
fn check_server_listing(reader: &ManifestReader<'_>, server: &ServerFiles) -> Result<(), ManifestError> {
    let bad = |path: &str, reason: &str| ManifestError::BadPath { manifest: MANIFEST_NAME, path: path.to_string(), reason: reason.into() };
    for package in &server.packages {
        reader.listed(&server.files, &package.entry, "a server entry")?;
        reader.listed(&server.files, &package.map, "a server map")?;
        if package.entry != format!("{SERVER_DIR}/{}.js", package.name) || package.map != format!("{}.map", package.entry) {
            return Err(bad(
                &package.entry,
                "it is not the entry of its package: the entry is server/<package>.js and its map the file with .map",
            ));
        }
    }
    for chunk in &server.modules {
        reader.listed(&server.files, &chunk.file, "a server chunk")?;
        reader.listed(&server.files, &chunk.map, "a server chunk map")?;
        if chunk.map != format!("{}.map", chunk.file) {
            return Err(bad(&chunk.file, "the map of a chunk is the file with .map"));
        }
    }
    for step in &server.step_modules {
        reader.listed(&server.files, &step.file, "a server step module")?;
        if step.file != format!("{STEPS_DIR}/{}/{}.js", step.package, step.key.strip_prefix(&format!("{}/", step.package)).unwrap_or("")) {
            return Err(bad(&step.file, "it is not the module of its step: the file is server/steps/<package>/<stem>.js"));
        }
    }
    let listed = server.listed();
    if let Some(path) = server.files.keys().find(|path| !listed.contains(&path.as_str())) {
        return Err(bad(path, "it is a file of the server bundle that no package and no chunk names"));
    }
    if listed.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(bad("server", "a package or a chunk names a file twice"));
    }
    Ok(())
}

/// The steps of a manifest reader that the web and the native manifest share: `name` is the manifest
/// file in `dir`.
pub(crate) struct ManifestReader<'a> {
    pub(crate) dir: &'a Path,
    pub(crate) name: &'static str,
}

impl ManifestReader<'_> {
    /// Reads the manifest: a regular file of at most 16 MiB, JSON with no key twice, the `formatVersion`
    /// `version`, and the keys of `T` and no other.
    pub(crate) fn parse<T: serde::de::DeserializeOwned>(&self, version: u32) -> Result<T, ManifestError> {
        let name = self.name;
        let manifest_path = self.dir.join(name);
        let read = |source| ManifestError::Read { file: name.into(), source };
        let invalid = |reason: String| ManifestError::Invalid { manifest: name, reason };
        match std::fs::symlink_metadata(&manifest_path) {
            Ok(meta) if !meta.is_file() => return Err(ManifestError::NotAFile { file: name.into() }),
            Ok(_) => {}
            Err(source) => return Err(read(source)),
        }
        let size = std::fs::metadata(&manifest_path).map_err(read)?.len();
        if size > MANIFEST_LIMIT {
            return Err(invalid(format!("the file has {size} bytes; the limit is 16 MiB")));
        }
        let text = std::fs::read_to_string(&manifest_path).map_err(read)?;
        no_duplicate_keys(&text).map_err(|e| invalid(e.to_string()))?;
        let value: serde_json::Value = ferrobase_json::from_str(&text).map_err(|e| invalid(e.to_string()))?;
        match value.get("formatVersion") {
            Some(found) if *found == serde_json::json!(version) => {}
            Some(found) => return Err(ManifestError::UnsupportedVersion { manifest: name, found: found.to_string(), supported: version }),
            None => return Err(invalid("missing field `formatVersion`".into())),
        }
        ferrobase_json::from_value(value).map_err(|e| invalid(e.to_string()))
    }

    /// Checks the list of files: clean paths, no two that differ only by letter case ([`fold_case`]), hashes of 64
    /// lower-case hex characters.
    pub(crate) fn check_files(&self, files: &BTreeMap<String, FileEntry>) -> Result<(), ManifestError> {
        let mut lower: BTreeMap<String, &str> = BTreeMap::new();
        for path in files.keys() {
            if let Some(other) = lower.insert(fold_case(path), path) {
                return Err(ManifestError::BadPath {
                    manifest: self.name,
                    path: path.clone(),
                    reason: format!(
                        "it differs from {other:?} only by letter case; both would be one file on a case-insensitive file system"
                    ),
                });
            }
        }
        for (path, entry) in files {
            check_path(self.name, path)?;
            if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                return Err(ManifestError::Invalid {
                    manifest: self.name,
                    reason: format!("the sha256 of {path:?} is not 64 lower-case hex characters"),
                });
            }
        }
        Ok(())
    }

    /// Checks that `path`, which the manifest names as `role`, is a clean path that `files` lists.
    pub(crate) fn listed(&self, files: &BTreeMap<String, FileEntry>, path: &str, role: &str) -> Result<(), ManifestError> {
        check_path(self.name, path)?;
        if files.contains_key(path) {
            Ok(())
        } else {
            Err(ManifestError::NotListed { manifest: self.name, path: path.to_string(), role: role.to_string() })
        }
    }

    /// Checks every listed file against the disk, and that the directory holds no other file than
    /// these, the manifest, and the regular files `extra` (names directly in the directory), and no directory that
    /// holds no listed file (an empty one too).
    pub(crate) fn verify(&self, files: &BTreeMap<String, FileEntry>, extra: &[&str]) -> Result<(), ManifestError> {
        let dir = self.dir;
        for (path, entry) in files {
            verify_file(self.name, dir, path, entry)?;
        }
        // The directories that a listed file is in.
        let listed_dirs: std::collections::BTreeSet<&str> =
            files.keys().flat_map(|path| path.match_indices('/').map(move |(at, _)| &path[..at])).collect();
        for found in walkdir::WalkDir::new(dir).follow_links(false).sort_by_file_name().min_depth(1) {
            let found = found.map_err(|e| {
                let file = e.path().and_then(|p| p.strip_prefix(dir).ok()).map_or_else(String::new, |p| p.to_string_lossy().into_owned());
                ManifestError::Read {
                    file,
                    source: e.into_io_error().unwrap_or_else(|| std::io::Error::other("cannot walk the directory")),
                }
            })?;
            let raw = found.path().strip_prefix(dir).unwrap_or(found.path()).to_string_lossy();
            // A name with a backslash would read as a path of two parts below.
            if found.file_name().to_string_lossy().contains('\\') {
                return Err(ManifestError::Unlisted { manifest: self.name, file: raw.into_owned() });
            }
            let relative = raw.replace('\\', "/");
            if relative == self.name {
                continue;
            }
            // A directory of an extra name is no file: it is refused below. A directory with no listed file in it is
            // no part of the output: the walk names what is in it, or the directory itself when it is empty.
            if found.file_type().is_dir() && !extra.contains(&relative.as_str()) {
                let empty = std::fs::read_dir(found.path())
                    .map_err(|source| ManifestError::Read { file: relative.clone(), source })?
                    .next()
                    .is_none();
                if listed_dirs.contains(relative.as_str()) || !empty {
                    continue;
                }
                return Err(ManifestError::Unlisted { manifest: self.name, file: format!("{relative}/") });
            }
            if !found.file_type().is_file() {
                return Err(ManifestError::NotAFile { file: relative });
            }
            if !files.contains_key(&relative) && !extra.contains(&relative.as_str()) {
                return Err(ManifestError::Unlisted { manifest: self.name, file: relative });
            }
        }
        Ok(())
    }
}

/// Checks that `path` (clean, relative) is a regular file with `entry`'s size and hash. No component
/// above it may be a symlink: a link could lead out of the directory.
fn verify_file(manifest: &'static str, dir: &Path, path: &str, entry: &FileEntry) -> Result<(), ManifestError> {
    let mismatch = |reason: String| ManifestError::Mismatch { manifest, file: path.to_string(), reason };
    let mut current = dir.to_path_buf();
    let parts: Vec<&str> = path.split('/').collect();
    for (index, part) in parts.iter().enumerate() {
        current.push(part);
        let meta = std::fs::symlink_metadata(&current).map_err(read_error(manifest, path))?;
        let last = index + 1 == parts.len();
        if meta.file_type().is_symlink() || (last && !meta.is_file()) || (!last && !meta.is_dir()) {
            return Err(ManifestError::NotAFile { file: path.to_string() });
        }
        if last && meta.len() != entry.bytes {
            return Err(mismatch(format!("its size is {} bytes, and {manifest} says {}", meta.len(), entry.bytes)));
        }
    }
    let actual = digest_file(&current).map_err(read_error(manifest, path))?;
    if actual.bytes != entry.bytes {
        return Err(mismatch(format!("its size is {} bytes, and {manifest} says {}", actual.bytes, entry.bytes)));
    }
    if actual.sha256 != entry.sha256 {
        return Err(mismatch(format!("its sha256 is {}, and {manifest} says {}", actual.sha256, entry.sha256)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step_listing(file: &str) -> ServerFiles {
        let entry = FileEntry { sha256: "0".repeat(64), bytes: 1 };
        ServerFiles {
            files: BTreeMap::from([(file.to_string(), entry)]),
            step_modules: vec![ServerStepFile { file: file.to_string(), key: "notes/0002_titles".into(), package: "notes".into() }],
            ..Default::default()
        }
    }

    /// A step module with no file name is an error of the listing, not a step module that is left out.
    #[test]
    fn a_step_module_with_no_file_name_is_refused_by_the_listing() {
        let step = |key: &str| crate::ServerBundle {
            packages: Vec::new(),
            modules: Vec::new(),
            step_modules: vec![crate::StepModule { key: key.into(), package: "notes".into(), code: String::new() }],
            warnings: Vec::new(),
        };
        let ok = ServerFiles::of_bundle(&step("notes/0002_titles")).unwrap();
        assert_eq!(ok.step_modules.len(), 1);
        for key in ["other/0002_titles", "notes/", "notes/a.b", "notes"] {
            assert!(ServerFiles::of_bundle(&step(key)).is_err(), "{key}");
        }
    }

    /// The listing of a step module must be the module of its step: a file elsewhere under `server/` is refused.
    #[test]
    fn a_step_module_listed_at_another_path_is_refused() {
        let dir = ferrobase_testlog::private_tempdir();
        let reader = ManifestReader { dir: dir.path(), name: MANIFEST_NAME };
        check_server_listing(&reader, &step_listing("server/steps/notes/0002_titles.js")).unwrap();
        for file in
            ["server/steps/notes/0003_other.js", "server/steps/other/0002_titles.js", "server/notes.js", "server/steps/0002_titles.js"]
        {
            let error = check_server_listing(&reader, &step_listing(file)).unwrap_err();
            assert!(matches!(error, ManifestError::BadPath { .. }), "{file}: {error}");
        }
    }

    #[test]
    fn fold_case_removes_ascii_and_unicode_case_and_nothing_else() {
        for (name, folded) in [
            ("Server", "server"),
            ("SERVER", "server"),
            ("\u{17f}erver", "server"),
            ("\u{212a}ey", "key"),
            ("Stra\u{df}e", "strasse"),
            ("\u{c9}t\u{e9}", "\u{e9}t\u{e9}"),
            ("\u{ff53}erver", "\u{ff53}erver"),
        ] {
            assert_eq!(fold_case(name), folded, "{name}");
        }
        assert!(is_server_path("\u{17f}ERVER/index.js"));
        assert!(!is_server_path("\u{ff53}erver/index.js"));
        assert!(!is_server_path("servers/index.js"));
    }

    #[test]
    fn a_token_is_won_by_one_side_only() {
        // The caller first: the build cannot commit.
        let cancel = Cancel::new();
        assert!(cancel.cancel() && cancel.is_cancelled());
        assert!(!cancel.commit());
        assert!(cancel.cancel(), "a second cancel stays cancelled");
        // The build first: the caller learns that it lost, and the token is not cancelled.
        let cancel = Cancel::new();
        assert!(cancel.commit());
        assert!(!cancel.cancel());
        assert!(!cancel.is_cancelled());
        // A second build with the same token commits again.
        assert!(cancel.commit());
    }

    #[test]
    fn leftover_names_are_exactly_the_pattern_beside_the_output() {
        assert!(is_leftover(".site.building-12-0", "site"));
        assert!(is_leftover(".site.old-x-9", "site"));
        for name in
            [".site.building", ".site.building-", ".site.keep", ".sitex.building-1", "site.building-1", ".site.building-1/x", ".site.old-é"]
        {
            assert!(!is_leftover(name, "site"), "{name}");
        }
        assert!(!is_leftover(".site.building-1", "sit"));
    }

    #[test]
    fn a_swap_that_fails_puts_the_old_directory_back() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("site")).unwrap();
        std::fs::write(root.join("site/build.json"), "old").unwrap();
        let destination = Destination::at(&root.join("site")).unwrap();
        // A staging directory that is gone: the second rename fails.
        let stage = Staging { path: root.join(".site.building-gone"), armed: true };
        assert!(destination.replace(stage).is_err());
        assert_eq!(std::fs::read_to_string(root.join("site/build.json")).unwrap(), "old");
        let mut names: Vec<String> =
            std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["site"]);
    }

    #[test]
    fn a_dropped_staging_directory_is_deleted_and_a_moved_one_is_not() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let destination = Destination::at(&root.join("site")).unwrap();
        let stage = destination.stage().unwrap();
        let path = stage.path().to_path_buf();
        assert!(path.is_dir());
        drop(stage);
        assert!(!path.exists());
        let stage = destination.stage().unwrap();
        std::fs::write(stage.path().join("build.json"), "new").unwrap();
        destination.replace(stage).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("site/build.json")).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    }

    #[test]
    fn paths_of_a_manifest_are_clean_relative_paths() {
        for ok in ["index.html", "assets/a.js", ".well-known/x", "a b/c.txt"] {
            assert!(check_path(MANIFEST_NAME, ok).is_ok(), "{ok}");
        }
        for bad in ["", "/a", "a/", "a//b", "./a", "a/./b", "../a", "a/../b", "a\\b", "c:/x", "a\0b", "build.json"] {
            assert!(check_path(MANIFEST_NAME, bad).is_err(), "{bad:?}");
        }
    }
}
