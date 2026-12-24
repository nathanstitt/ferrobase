//! Module resolution of the web build: the platform extensions and package conditions that One's web
//! build uses, and the app's `tsconfig.json` (`baseUrl`, `paths`, `extends`).
//!
//! Rolldown's resolver (`oxc_resolver`) does the resolving: extensions, `exports` conditions, `main`
//! fields and tsconfig `paths` are options of it. This module sets the options, reads the tsconfig
//! once to check it (a parse error, a target outside the app), and explains an import that did not
//! resolve (the importer, the alias that matched and the paths that it tried, a native-only file).
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use oxc_resolver::{
    ExtendsField, ResolveError, ResolveOptions as OxcOptions, Resolver, TsConfig, TsconfigDiscovery, TsconfigOptions, TsconfigReferences,
};
use rolldown::ResolveOptions;

use crate::error::BuildError;
use crate::sources::{normalize, path_from};

/// One's web order (`vxrn/src/constants.ts`, `webExtensions`): `.web.*` files first, then Vite's
/// defaults, with `.jsx` added. One drops `.jsx`, but Metro's web resolver (`metro-resolver` `resolveSourceFile`,
/// default `sourceExts` `js jsx json ts tsx`) tries `.web.jsx` and `.jsx`, and a package in `node_modules` can ship
/// `.jsx` (gluestack's `withStyleContext/index.jsx`). `.web.jsx` is the last web file and `.jsx` comes after `.tsx`,
/// so no import changes the file it picked before (`x.tsx` still wins over `x.jsx`, as in the native list's
/// `.tsx .ts .jsx .js`), and every `.web.*` file still wins over every plain file.
/// No `.native`, `.ios` or `.android` file is ever in the list.
pub(crate) const WEB_EXTENSIONS: &[&str] =
    &[".web.tsx", ".web.ts", ".web.mjs", ".web.js", ".web.jsx", ".mjs", ".js", ".ts", ".tsx", ".jsx", ".json"];

/// The conditions of a package `exports` map on the web: `vxrn-web` (`vxrn/src/config/getBaseVitePlugins.ts`,
/// the client environment), Vite's client conditions `module`, `browser` and `production`, and `default`.
/// The order in an `exports` map decides, not this list. `react-native` is not in it.
/// `import` and `require` are not in the list: the resolver adds `import` for an import statement or an `import()`,
/// and `require` for a `require()`, as Vite and Metro do. If `import` were in the list, a `require()` of a CommonJS
/// file would also get the ES module file (`@babel/runtime`'s helpers, G79).
pub(crate) const WEB_CONDITIONS: &[&str] = &["vxrn-web", "browser", "module", "production", "default"];

/// `main` fields: Vite's client order, with `main` as the last.
pub(crate) const WEB_MAIN_FIELDS: &[&str] = &["browser", "module", "main"];

/// The platform suffixes that the web build never resolves.
const NATIVE_SUFFIXES: &[&str] = &["native", "ios", "android"];
const SOURCE_EXTENSIONS: &[&str] = &["tsx", "ts", "jsx", "js", "mjs"];

/// Whether `path` is a source file of a native platform: `<name>.native.<ext>`, `<name>.ios.<ext>` or
/// `<name>.android.<ext>` with a source extension. The web build resolves no such file for an import with no suffix.
pub(crate) fn is_native_source(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return false };
    let mut parts = name.rsplit('.');
    let (Some(ext), Some(suffix), Some(_)) = (parts.next(), parts.next(), parts.next()) else { return false };
    SOURCE_EXTENSIONS.contains(&ext) && NATIVE_SUFFIXES.contains(&suffix)
}

/// The resolve options of the web build: One's extensions, conditions and main fields, the
/// `react-native` alias, and the `browser` field of packages.
pub(crate) fn web_resolve_options() -> ResolveOptions {
    ResolveOptions {
        extensions: Some(WEB_EXTENSIONS.iter().map(ToString::to_string).collect()),
        condition_names: Some(WEB_CONDITIONS.iter().map(ToString::to_string).collect()),
        main_fields: Some(WEB_MAIN_FIELDS.iter().map(ToString::to_string).collect()),
        alias_fields: Some(vec![vec!["browser".to_string()]]),
        alias: Some(vec![("react-native".to_string(), vec![Some("react-native-web".to_string())])]),
        ..Default::default()
    }
}

/// The app's `tsconfig.json`, after `extends`, read once.
#[derive(Debug, Clone)]
pub(crate) struct Tsconfig {
    app: PathBuf,
    file: PathBuf,
    config: Arc<TsConfig>,
}

/// `file` relative to `app` with `/`, as errors name files; a file outside the app keeps its path.
pub(crate) fn relative(app: &Path, file: &Path) -> String {
    file.strip_prefix(app).unwrap_or(file).to_string_lossy().replace('\\', "/")
}

/// The innermost failing file of a tsconfig error, and why it failed.
fn tsconfig_failure(app: &Path, mut file: PathBuf, mut error: ResolveError) -> BuildError {
    while let ResolveError::TsconfigLoadFailed { path, source } = error {
        file = path;
        error = *source;
    }
    // A JSON error already holds the line and column of the syntax error in its message.
    let reason = match &error {
        ResolveError::Json(json) => format!("{} (line {}, column {})", json.message, json.line, json.column),
        other => other.to_string(),
    };
    BuildError::Tsconfig { file: relative(app, &file), reason }
}

/// The files of a tsconfig's `extends` chain as parsed, each before it is merged: the file first, then
/// what it extends, the last `extends` entry first (it wins). A file that cannot be read or found is
/// skipped: the resolver loaded the chain already, and a package config is judged by what is found.
fn collect_chain(file: &Path, chain: &mut Vec<TsConfig>, depth: usize) {
    const MAX_DEPTH: usize = 16;
    let Ok(text) = std::fs::read_to_string(file) else { return };
    let Ok(config) = TsConfig::parse(true, file, file, text) else { return };
    let dir = file.parent().unwrap_or(Path::new("/")).to_path_buf();
    let extends: Vec<String> = match &config.extends {
        Some(ExtendsField::Single(one)) => vec![one.clone()],
        Some(ExtendsField::Multiple(many)) => many.clone(),
        None => Vec::new(),
    };
    chain.push(config);
    if depth >= MAX_DEPTH {
        return;
    }
    for specifier in extends.iter().rev() {
        if let Some(next) = find_extended(&dir, specifier) {
            collect_chain(&next, chain, depth + 1);
        }
    }
}

/// The file that an `extends` specifier names: a relative or absolute path (with `.json` added when
/// the name is not a file), or a package found in the `node_modules` of `dir` or its parents.
fn find_extended(dir: &Path, specifier: &str) -> Option<PathBuf> {
    let with_json = |base: PathBuf| {
        let mut json = base.clone().into_os_string();
        json.push(".json");
        [base.clone(), PathBuf::from(json), base.join("tsconfig.json")].into_iter().find(|c| c.is_file())
    };
    if specifier.starts_with('.') || Path::new(specifier).is_absolute() {
        return with_json(normalize(&dir.join(specifier)));
    }
    dir.ancestors().find_map(|ancestor| with_json(ancestor.join("node_modules").join(specifier)))
}

impl Tsconfig {
    /// Reads `<app>/tsconfig.json` with its `extends` chain (a file of the app, or a package from the
    /// app's `node_modules`); `None` when the app has no `tsconfig.json`. Project `references` are read too:
    /// Rolldown's resolver always loads them (the pinned version has no option to turn it off), so
    /// the checks here cover them as well.
    ///
    /// # Errors
    ///
    /// A file that cannot be read or parsed (`BuildError::Tsconfig`, with the line and column), and a
    /// `paths` target or a `baseUrl` outside the app directory (`BuildError::TsconfigOutsideApp`).
    pub(crate) fn load(app: &Path) -> Result<Option<Self>, BuildError> {
        let file = app.join("tsconfig.json");
        if !file.is_file() {
            return Ok(None);
        }
        let resolver = Resolver::new(OxcOptions {
            tsconfig: Some(TsconfigDiscovery::Manual(TsconfigOptions { config_file: file.clone(), references: TsconfigReferences::Auto })),
            ..Default::default()
        });
        let config = resolver.resolve_tsconfig(&file).map_err(|error| tsconfig_failure(app, file.clone(), error))?;
        let tsconfig = Self { app: app.to_path_buf(), file, config };
        tsconfig.check_inside_app(&tsconfig.config)?;
        Ok(Some(tsconfig))
    }

    /// The tsconfig file for Rolldown's resolver, which applies `baseUrl` and `paths` to the app's files.
    pub(crate) fn file(&self) -> &Path {
        &self.file
    }

    /// Each `paths` target and the `baseUrl` that apply must be inside the app directory. A package that the
    /// app links is reached through `node_modules` (a target in it is inside the app, whatever the link
    /// points to). The check reads the `extends` chain of each file itself, so that the error names the
    /// file that defines the mapping, and so that a `baseUrl` of an extended file is judged.
    fn check_inside_app(&self, config: &TsConfig) -> Result<(), BuildError> {
        self.check_chain(config.path())?;
        config.references_resolved.iter().try_for_each(|reference| self.check_inside_app(reference))
    }

    /// The effective `baseUrl` and `paths` of the tsconfig `file`: the nearest file of its `extends`
    /// chain that sets each (a file's own settings win; of several `extends`, the last wins).
    fn check_chain(&self, file: &Path) -> Result<(), BuildError> {
        let mut chain = Vec::new();
        collect_chain(file, &mut chain, 0);
        let outside = |defined_in: &Path, alias: &str, target: &Path| BuildError::TsconfigOutsideApp {
            file: path_from(&self.app, defined_in),
            alias: alias.to_string(),
            target: path_from(&self.app, target),
        };
        let config_dir = self.app.to_string_lossy().into_owned();
        let absolute = |dir: &Path, path: &Path| normalize(&dir.join(path.to_string_lossy().replace("${configDir}", &config_dir)));
        let base = chain.iter().find_map(|c| c.compiler_options.base_url.as_ref().map(|b| (c, absolute(c.directory(), b))));
        if let Some((defined_in, base)) = &base
            && !base.starts_with(&self.app)
        {
            return Err(outside(defined_in.path(), "baseUrl", base));
        }
        if let Some((defined_in, paths)) = chain.iter().find_map(|c| c.compiler_options.paths.as_ref().map(|p| (c, p))) {
            // TypeScript: the targets are relative to `baseUrl` when there is one, else to the file that sets `paths`.
            let root = base.as_ref().map_or_else(|| defined_in.directory().to_path_buf(), |(_, base)| base.clone());
            for (alias, targets) in paths {
                for target in targets {
                    // The directory part before a wildcard: `../shared/*` is judged as `../shared/`.
                    let text = target.to_string_lossy();
                    let fixed = text.split('*').next().unwrap_or_default();
                    let resolved = absolute(&root, Path::new(fixed));
                    if !resolved.starts_with(&self.app) {
                        return Err(outside(defined_in.path(), alias, &resolved));
                    }
                }
            }
        }
        Ok(())
    }

    /// The alias pattern that `specifier` matches (TypeScript's rule: an exact key, else the wildcard
    /// key with the longest prefix) and the app-relative paths that it maps to, in the order tried.
    fn matched_alias(&self, specifier: &str) -> Option<(String, Vec<String>)> {
        let paths = self.config.compiler_options.paths.as_ref()?;
        let matches = |key: &str| match key.split_once('*') {
            None => key == specifier,
            Some((prefix, suffix)) => {
                specifier.len() >= prefix.len() + suffix.len() && specifier.starts_with(prefix) && specifier.ends_with(suffix)
            }
        };
        let key =
            paths.keys().filter(|key| matches(key)).max_by_key(|key| (!key.contains('*'), key.split('*').next().map_or(0, str::len)))?;
        let tried = self.config.resolve_path_alias_or_base_url(specifier).iter().map(|p| relative(&self.app, p)).collect();
        Some((key.clone(), tried))
    }

    /// Whether `specifier` matches a `paths` alias of the tsconfig. The targets of the aliases are checked at load
    /// to be inside the app, so an alias import from app code needs no other check of its target's place.
    pub(crate) fn has_alias(&self, specifier: &str) -> bool {
        self.matched_alias(specifier).is_some()
    }

    /// The paths that `baseUrl` maps a bare `specifier` to, when there is a `baseUrl`.
    fn base_url_candidate(&self, specifier: &str) -> Option<String> {
        self.config.compiler_options.base_url.as_ref().map(|base| relative(&self.app, &base.join(specifier)))
    }

    /// The absolute paths that the tsconfig maps `specifier` to (a `paths` alias, else `baseUrl`), in the order tried.
    pub(crate) fn alias_targets(&self, specifier: &str) -> Vec<PathBuf> {
        self.config.resolve_path_alias_or_base_url(specifier)
    }
}

/// The file of `paths` that `ferrobase types` writes for a package and for the shell (spec 14.4.6).
pub const GENERATED_TSCONFIG: &str = "tsconfig.ferrobase.json";

/// The text that each [`GENERATED_TSCONFIG`] of `ferrobase types` holds (in its `"//"` note): a file with it is ours.
pub const GENERATED_MARK: &str = "Generated by ferrobase types.";

/// Whether `file` is a [`GENERATED_TSCONFIG`] that `ferrobase types` wrote: the name, and [`GENERATED_MARK`] in its text.
/// A file that cannot be read is not (`collect_chain` read it a moment before).
fn is_generated_tsconfig(file: &Path) -> bool {
    file.file_name().is_some_and(|name| name == GENERATED_TSCONFIG)
        && std::fs::read_to_string(file).is_ok_and(|text| text.contains(GENERATED_MARK))
}

/// The `paths` of the app's `tsconfig.json` after `extends` (the nearest file of the chain that sets them), in the order of
/// that file, each target an absolute lexical path: relative to the `baseUrl` that applies, else to the file that sets
/// `paths` (TypeScript's rule). `ferrobase types` writes them again beside the paths of the peer entries, because
/// TypeScript replaces `paths` on `extends` (spec 14.4.6). Empty with no `tsconfig.json` or no `paths`.
///
/// A file of the chain named [`GENERATED_TSCONFIG`] that holds [`GENERATED_MARK`] is left out: its paths are the output
/// of `ferrobase types` (the app's own paths and the peer entries), never the app's own paths. Else the root of an app
/// that loads it for the shell would give the peer entries back as app paths, and a removed peer would stay. A file of
/// that name with no mark is a file of the user and stays.
///
/// # Errors
///
/// As `Tsconfig::load`: a file that cannot be read or parsed, or a target outside the app.
pub fn app_tsconfig_paths(app: &Path) -> Result<Vec<(String, Vec<PathBuf>)>, BuildError> {
    let Some(tsconfig) = Tsconfig::load(app)? else { return Ok(Vec::new()) };
    let mut chain = Vec::new();
    collect_chain(tsconfig.file(), &mut chain, 0);
    chain.retain(|config| !is_generated_tsconfig(config.path()));
    // The same rule as `Tsconfig::check_chain`, which checked these targets at the load.
    let config_dir = app.to_string_lossy().into_owned();
    let absolute = |dir: &Path, path: &Path| normalize(&dir.join(path.to_string_lossy().replace("${configDir}", &config_dir)));
    let base = chain.iter().find_map(|c| c.compiler_options.base_url.as_ref().map(|b| absolute(c.directory(), b)));
    let Some((defined_in, paths)) = chain.iter().find_map(|c| c.compiler_options.paths.as_ref().map(|p| (c, p))) else {
        return Ok(Vec::new());
    };
    let root = base.unwrap_or_else(|| defined_in.directory().to_path_buf());
    Ok(paths.iter().map(|(alias, targets)| (alias.clone(), targets.iter().map(|target| absolute(&root, target)).collect())).collect())
}

/// The package entry of a tsconfig alias to a package directory (G47).
///
/// Rolldown resolves a directory through the main fields of its `package.json` and reads `exports` only when they fail,
/// while a bare import of the same package reads `exports`. A dual package (`@tanstack/db`: `main` is CommonJS, the
/// `import` condition is ESM) then gives two files of one entry, two copies of the package in one bundle. Vite reads
/// `exports["."]` of a directory with a `package.json` first (`resolvePackageEntry`); Metro reads the main fields, as
/// Rolldown does. The build follows Vite: an alias whose target is a directory inside a package with `exports` resolves
/// as the bare import of that package (`<name>[/<path in the package>]`) from the package itself (Node's
/// self-reference), with the build's options and the import's kind, so that both imports get one file.
pub(crate) struct AliasEntries {
    app: PathBuf,
    resolver: rolldown_resolver::Resolver,
}

impl std::fmt::Debug for AliasEntries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AliasEntries").field("app", &self.app).finish_non_exhaustive()
    }
}

impl AliasEntries {
    /// The resolver of the build of `app` for `platform` with `options`, with no tsconfig: the self-reference of a
    /// package never meets the alias again.
    pub(crate) fn new(app: &Path, platform: rolldown_common::Platform, options: ResolveOptions) -> Self {
        use oxc_resolver::FileSystem as _;
        let resolver = rolldown_resolver::Resolver::new(
            rolldown_fs::OsFileSystem::new(false),
            app.to_path_buf(),
            platform,
            &rolldown_common::TsConfig::Auto(false),
            options,
        );
        Self { app: app.to_path_buf(), resolver }
    }

    /// The bare specifier and the file of `specifier` of the module `importer`, resolved from `origin`, when a tsconfig
    /// alias maps it to a directory of a package with `exports` (see [`AliasEntries`]); `None` when the alias result
    /// stands.
    ///
    /// # Errors
    /// `BuildError::UnsupportedImport` (naming `importer`) when the package's `exports` give a file outside the package.
    pub(crate) fn package_entry(
        &self,
        tsconfig: &Tsconfig,
        origin: &Path,
        importer: &str,
        specifier: &str,
        kind: rolldown_common::ImportKind,
    ) -> Result<Option<(String, PathBuf)>, BuildError> {
        // oxc applies the tsconfig only to an importer outside `node_modules`.
        if origin.components().any(|part| part.as_os_str() == "node_modules") {
            return Ok(None);
        }
        for target in tsconfig.alias_targets(specifier) {
            let Some(target_text) = target.to_str() else { continue };
            let Ok(found) = self.resolver.resolve(Some(origin), target_text, kind, false) else { continue };
            let target = normalize(&target);
            if !target.is_dir() || is_file_of(&target, Path::new(found.path.as_str())) {
                return Ok(None);
            }
            return self.exports_entry(importer, specifier, &target, kind);
        }
        Ok(None)
    }

    /// Drops what the resolver has cached (files, directories, `package.json` files, misses). The plugins call it at the
    /// start of each build (`build_start`) and on each changed file of a dev session (`watch_change`; an HMR task runs no
    /// `build_start`), so that a dev session sees the packages as they are now. That covers each event on which
    /// rolldown_dev clears Rolldown's own resolver (a created or deleted file, a `package.json` change, a full build, the
    /// task after a failed one); this resolver serves only alias imports, so clearing it more often costs little.
    pub(crate) fn clear_cache(&self) {
        self.resolver.clear_cache();
    }

    /// The `exports` file of the directory `target` (lexical) of a package, by the package's bare specifier.
    fn exports_entry(
        &self,
        importer: &str,
        specifier: &str,
        target: &Path,
        kind: rolldown_common::ImportKind,
    ) -> Result<Option<(String, PathBuf)>, BuildError> {
        let Some((lexical, package)) = alias_package(&self.app, target) else { return Ok(None) };
        // The guards of a read in a resolve hook (no link, no FIFO, a size cap), with the package as the only root.
        let Some(json) = read_package_json(&package.join("package.json"), std::slice::from_ref(&package))
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        else {
            return Ok(None);
        };
        let Some(name) = json.get("name").and_then(serde_json::Value::as_str).filter(|name| !name.is_empty()) else { return Ok(None) };
        // `"exports": null` is no `exports`, as in Node (PACKAGE_SELF_RESOLVE, PACKAGE_EXPORTS_RESOLVE).
        if json.get("exports").is_none_or(serde_json::Value::is_null) {
            return Ok(None);
        }
        let Ok(rest) = target.strip_prefix(&lexical) else { return Ok(None) };
        let rest = rest.to_string_lossy().replace('\\', "/");
        let bare = if rest.is_empty() { name.to_string() } else { format!("{name}/{rest}") };
        // Node's self-reference: the package's own name, from a file of the package.
        let Ok(found) = self.resolver.resolve(Some(&package.join("package.json")), &bare, kind, false) else {
            return Ok(None);
        };
        let file = PathBuf::from(found.path.as_str());
        let inside = file.canonicalize().ok().filter(|canonical| crate::sources::in_package_source(&package, canonical));
        let Some(canonical) = inside else {
            let label = crate::sources::import_label(&self.app, found.path.as_str());
            return Err(BuildError::UnsupportedImport {
                importer: crate::sources::import_label(&self.app, importer),
                import: specifier.to_string(),
                reason: format!(
                    "the tsconfig alias names a directory of the package {name}, which resolves through its `exports` to {label}, a file outside the package"
                ),
            });
        };
        Ok(Some((bare, canonical)))
    }
}

/// Whether `found` (canonical), which the resolver gave for the path `target` (lexical, a directory), is a file named
/// `<target>.<ext>` next to it: the resolver tries a file before a directory, so the alias then names that file. Any
/// other result is the directory's, also a `main` that points out of the directory (`sub/package.json` with
/// `"main": "../dist/sub.cjs"`).
fn is_file_of(target: &Path, found: &Path) -> bool {
    let (Some(name), Some(found_name)) = (target.file_name(), found.file_name()) else { return false };
    let prefix = format!("{}.", name.to_string_lossy());
    found_name.to_string_lossy().starts_with(&prefix) && target.with_file_name(found_name).canonicalize().is_ok_and(|file| file == found)
}

/// The package of an alias target (lexical, absolute) inside the app, by its lexical root and its canonical root. Below
/// `<app>/node_modules` it is the directory that the path names (`node_modules/<name>`, `node_modules/@scope/<name>`);
/// else the nearest directory with a `package.json` between the target and the app. No file above the app is read, and
/// the app itself is no package here.
fn alias_package(app: &Path, target: &Path) -> Option<(PathBuf, PathBuf)> {
    let rest = target.strip_prefix(app).ok()?;
    let parts: Vec<std::path::Component<'_>> = rest.components().collect();
    let lexical = if let Some(at) = parts.iter().rposition(|part| part.as_os_str() == "node_modules") {
        let scoped = parts.get(at + 1).is_some_and(|part| part.as_os_str().to_string_lossy().starts_with('@'));
        let end = at + if scoped { 3 } else { 2 };
        if end > parts.len() {
            return None;
        }
        app.join(parts[..end].iter().collect::<PathBuf>())
    } else {
        target
            .ancestors()
            .take_while(|dir| *dir != app && dir.starts_with(app))
            .find(|dir| dir.join("package.json").is_file())?
            .to_path_buf()
    };
    let package = lexical.canonicalize().ok()?;
    let app_root = app.canonicalize().ok()?;
    (package != app_root).then_some((lexical, package))
}

/// The native-only files that an import names: `<name>.native.tsx`, `<name>.ios.ts`,
/// `<name>/index.android.js`, ... for each base path (without extension handling: an extension in the
/// import is cut when it is a source extension). Sorted, relative to the app.
fn native_files(app: &Path, bases: &[PathBuf]) -> Vec<String> {
    let mut found = Vec::new();
    for base in bases {
        let base = normalize(base);
        let stem = match base.extension().and_then(|e| e.to_str()) {
            Some(ext) if SOURCE_EXTENSIONS.contains(&ext) || ext == "json" => base.with_extension(""),
            _ => base.clone(),
        };
        for stem in [stem.clone(), stem.join("index")] {
            for suffix in NATIVE_SUFFIXES {
                for ext in SOURCE_EXTENSIONS {
                    let mut name = stem.clone().into_os_string();
                    name.push(format!(".{suffix}.{ext}"));
                    let candidate = PathBuf::from(name);
                    if candidate.is_file() {
                        found.push(relative(app, &candidate));
                    }
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// The text for an import of app code that did not resolve: the specifier and, when they apply, the
/// tsconfig alias that matched with the paths that it tried, and the native files that exist for it (the web build never uses them).
pub(crate) fn explain_unresolved(app: &Path, tsconfig: Option<&Tsconfig>, importer: &Path, specifier: &str) -> String {
    let mut line = format!("cannot resolve \"{specifier}\"");
    let mut bases = Vec::new();
    if specifier.starts_with('.') {
        bases.push(importer.parent().unwrap_or(app).join(specifier));
    } else {
        let (alias, alias_bases) = alias_bases(app, tsconfig, specifier);
        if let Some((alias, tried)) = alias {
            line.push_str(&format!("; the tsconfig alias \"{alias}\" maps it to {} and no file exists there", tried.join(", ")));
        }
        bases = alias_bases;
    }
    let native = native_files(app, &bases);
    if !native.is_empty() {
        line.push_str(&format!(
            "; only a native file exists ({}), and the web build never uses .native, .ios or .android files",
            native.join(", ")
        ));
    }
    if let Some(hint) = missing_package_hint(specifier) {
        line.push_str(&format!("; {hint}"));
    }
    line
}

/// Ferrobase's own packages that another Ferrobase package imports on one platform only, so that an app can lack them
/// until it builds for that platform, with the step that adds each. Names of apps or of their packages are not here.
const PACKAGE_HINTS: [(&str, &str); 1] = [(
    "@ferrobase/native",
    "`@ferrobase/client/files` needs it on native: add `@ferrobase/native` to the app's dependencies and build the binary again",
)];

/// The step that adds the package of the bare import `specifier` that did not resolve, when [`PACKAGE_HINTS`] has the
/// package (a subpath import included).
pub(crate) fn missing_package_hint(specifier: &str) -> Option<&'static str> {
    let name = crate::sources::package_name(specifier)?;
    PACKAGE_HINTS.iter().find(|(package, _)| *package == name).map(|(_, hint)| *hint)
}

/// For a specifier that is not relative: the tsconfig alias that matches it with the paths that it tried (relative to
/// `app`), and the paths that the alias or else the `baseUrl` maps it to (absolute).
fn alias_bases(app: &Path, tsconfig: Option<&Tsconfig>, specifier: &str) -> (Option<(String, Vec<String>)>, Vec<PathBuf>) {
    let Some(tsconfig) = tsconfig else { return (None, Vec::new()) };
    if let Some((alias, tried)) = tsconfig.matched_alias(specifier) {
        let bases = tried.iter().map(|p| app.join(p)).collect();
        return (Some((alias, tried)), bases);
    }
    (None, tsconfig.base_url_candidate(specifier).map(|candidate| app.join(candidate)).into_iter().collect())
}

/// The nearest directory above `file` with a `package.json` file, at or below one of `bounds` (the project roots): the
/// package scope of `file`, where Node reads the `imports` of a `#` specifier. A stat only: no file is read. `None`
/// when no such directory is inside the bounds (a `package.json` above the app is not the app's).
fn package_scope(file: &Path, bounds: &[PathBuf]) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .take_while(|dir| bounds.iter().any(|bound| dir.starts_with(bound)))
        .find(|dir| dir.join("package.json").is_file())
        .map(Path::to_path_buf)
}

/// The canonical file of the module id `importer` (its query cut), as `ClientOwners::judge` takes it; the id's path as
/// it is when it cannot be made canonical (a file that is gone). No file is read.
pub(crate) fn canonical_importer(importer: &str) -> PathBuf {
    let file = Path::new(crate::web::split_query(importer).0);
    file.canonicalize().unwrap_or_else(|_| file.to_path_buf())
}

/// The path that the relative or absolute import `specifier` of `importer` names, lexically normalized, without a
/// query or a hash (as [`relative_base`]). `None` for any other specifier.
pub(crate) fn specifier_base(importer: &Path, specifier: &str) -> Option<PathBuf> {
    let plain = specifier.split(['?', '#']).next().unwrap_or(specifier);
    if Path::new(plain).is_absolute() {
        return Some(normalize(Path::new(plain)));
    }
    relative_base(importer, specifier)
}

/// The paths that would resolve the `ferrobase:packages/file/…` id of `path` (a settings component, a help image) in the
/// package directory `dir` (canonical), as the plugin resolves it (`./<path>` from the package's `package.json`), by
/// the resolver's own `options`; the package directory is the only root.
pub(crate) fn package_file_reads(dir: &Path, path: &str, options: &OxcOptions) -> Vec<PathBuf> {
    missing_paths(&dir.join(path), &[dir.to_path_buf()], options)
}

/// The paths and roots of plan nb-g40, R2 for the import `specifier` of app code in `importer` (canonical) that did
/// not resolve, by the resolver's own `options` (`PluginContext::resolver`), as `(paths, roots)`. The project roots
/// (R4) are the app and `owner`, the canonical directory of the client package that holds `importer`, if any. Each
/// path is without the query of the specifier, as the resolve was.
/// - a relative or absolute specifier, a tsconfig alias (each target that it tried) and the `baseUrl` candidate: the
///   [`missing_paths`] of each, inside the project roots;
/// - a `#imports` name: the root is the importer's package scope (searched no higher than the project roots), the
///   path its `package.json` (an `imports` edit);
/// - a bare name of a package whose canonical root is below no `node_modules` (a linked package or a companion root,
///   which the watcher sees): the root is that package root, the path its `package.json` (an `exports` edit). A
///   package below `node_modules` gives nothing: that directory is not watched.
pub(crate) fn failed_import_reads(
    app: &Path,
    tsconfig: Option<&Tsconfig>,
    importer: &Path,
    specifier: &str,
    options: &OxcOptions,
    owner: Option<&Path>,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let project: Vec<PathBuf> = std::iter::once(app.to_path_buf()).chain(owner.map(Path::to_path_buf)).collect();
    let scope = package_scope(importer, &project);
    if specifier.starts_with('#') {
        return scope.map_or_default(|root| (vec![root.join("package.json")], vec![root]));
    }
    // The resolve used the path before a query (`x.css?url`): so does each path here.
    let specifier = specifier.split(['?', '#']).next().unwrap_or(specifier);
    let mut paths = Vec::new();
    let mut roots = Vec::new();
    if let Some(base) = specifier_base(importer, specifier) {
        paths.extend(missing_paths(&base, &project, options));
        return (paths, roots);
    }
    let (_, bases) = alias_bases(app, tsconfig, specifier);
    for base in bases {
        paths.extend(missing_paths(&base, &project, options));
    }
    if let Some(name) = crate::sources::package_name(specifier) {
        let from = importer.parent().unwrap_or(app);
        let root = crate::sources::named_package_root(from, name).or_else(|| crate::sources::named_package_root(app, name));
        if let Some(root) = root.filter(|root| !root.components().any(|part| part.as_os_str() == "node_modules")) {
            paths.push(root.join("package.json"));
            roots.push(root);
        }
    }
    (paths, roots)
}

/// The most bytes of a `package.json` that [`missing_paths`] and [`AliasEntries`] read: a larger file is not read.
pub(crate) const PACKAGE_JSON_CAP: u64 = 1 << 20;

/// The most (importer, specifier) pairs that one [`MissingImports`] keeps (plan nb-g40, R3).
pub(crate) const MISSING_IMPORTS_CAP: usize = 1024;

/// The path that the relative import `specifier` of `importer` names, lexically normalized, as the resolver joins it:
/// the part before a query (`?url`) or a hash. `None` for a specifier that is not relative (a package, an alias of a
/// tsconfig, a `#imports` name) or an importer that is not an absolute path.
pub(crate) fn relative_base(importer: &Path, specifier: &str) -> Option<PathBuf> {
    let specifier = specifier.split(['?', '#']).next().unwrap_or(specifier);
    let relative = specifier.starts_with("./") || specifier.starts_with("../") || specifier == "." || specifier == "..";
    if !relative || !importer.is_absolute() {
        return None;
    }
    Some(normalize(&importer.parent()?.join(specifier)))
}

/// Each path that would resolve an import to `base` (an absolute, lexically normalized path), by the resolver's own
/// `options` (the bundle's: `PluginContext::resolver`), so that a Create of one of them can repair the import:
/// - the path, and the path with each of `extensions`;
/// - for a path whose extension has `extension_alias` entries (Rolldown's defaults: `.js` is also `.ts` and `.tsx`),
///   the path with each alias in place of its extension;
/// - as a directory: its `package.json`, each file that a `main_fields` entry of that file names (with each extension,
///   and as a directory: each `main_files` name in it with each extension), and each `main_files` name with each
///   extension.
///
/// Nothing for a `base` outside each of `roots` (the canonical project roots: the app root, the importer's package
/// root), and nothing for a `main_fields` entry that names a path outside them. The `package.json` is read only by
/// [`read_package_json`]; its path is in the list also when it is not read.
pub(crate) fn missing_paths(base: &Path, roots: &[PathBuf], options: &OxcOptions) -> Vec<PathBuf> {
    let base = normalize(base);
    if !roots.iter().any(|root| base.starts_with(root)) {
        return Vec::new();
    }
    let with = |path: &Path, ext: &str| {
        let mut text = path.as_os_str().to_owned();
        text.push(ext);
        PathBuf::from(text)
    };
    let with_each_extension = |path: &Path| -> Vec<PathBuf> {
        std::iter::once(path.to_path_buf()).chain(options.extensions.iter().map(|ext| with(path, ext))).collect()
    };
    let mut paths = with_each_extension(&base);
    if let Some(name) = base.file_name().map(|name| name.to_string_lossy().into_owned()) {
        for (extension, aliases) in &options.extension_alias {
            if let Some(stem) = name.strip_suffix(extension.as_str()) {
                paths.extend(aliases.iter().map(|alias| base.with_file_name(format!("{stem}{alias}"))));
            }
        }
    }
    let manifest = base.join("package.json");
    if let Some(text) = read_package_json(&manifest, roots)
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
    {
        for field in &options.main_fields {
            if let Some(main) = value.get(field).and_then(serde_json::Value::as_str) {
                let main = normalize(&base.join(main));
                if !roots.iter().any(|root| main.starts_with(root)) {
                    continue;
                }
                paths.extend(with_each_extension(&main));
                // A `main` that names a directory: the resolver reads its index file.
                for main_file in &options.main_files {
                    paths.extend(with_each_extension(&main.join(main_file)).into_iter().skip(1));
                }
            }
        }
    }
    paths.push(manifest);
    for main_file in &options.main_files {
        paths.extend(with_each_extension(&base.join(main_file)).into_iter().skip(1));
    }
    paths
}

/// The text of the `package.json` at `path`, when it is safe to read in a resolve hook: `path` itself is a regular
/// file (no link, no FIFO or device, which would block the thread), its canonical path is inside one of `roots`, and
/// it has at most [`PACKAGE_JSON_CAP`] bytes (also when it grows after the check). `None` otherwise, or when it
/// cannot be read as UTF-8.
fn read_package_json(path: &Path, roots: &[PathBuf]) -> Option<String> {
    read_package_json_with(path, roots, |_| {})
}

/// [`read_package_json`], with `before_open` called with the canonical path after the checks and before the open, so
/// that a test can change the file in that window.
fn read_package_json_with(path: &Path, roots: &[PathBuf], before_open: impl FnOnce(&Path)) -> Option<String> {
    use std::io::Read as _;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > PACKAGE_JSON_CAP {
        return None;
    }
    let canonical = path.canonicalize().ok()?;
    if !roots.iter().any(|root| canonical.starts_with(root)) {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // A file that became a link or a FIFO after the check: the open fails, or does not wait for a writer.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    before_open(&canonical);
    let file = options.open(&canonical).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() {
        return None;
    }
    // `O_NOFOLLOW` covers only the last name of the path: a parent directory changed to a link after the checks, or
    // a file put in place of the checked one, gives another file. Only the checked file is read.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if (opened.dev(), opened.ino()) != (metadata.dev(), metadata.ino()) {
            return None;
        }
    }
    let mut bytes = Vec::new();
    file.take(PACKAGE_JSON_CAP + 1).read_to_end(&mut bytes).ok()?;
    if u64::try_from(bytes.len()).ok()? > PACKAGE_JSON_CAP {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// What the failed imports of app code of one dev engine would read (plan nb-g40, R2): the exact paths that would
/// resolve one, and the directories below which a new file can resolve one, each with the importers (module ids) of
/// those imports. The session passes a change of a file that is no module of the engine only when it is in this set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissingSet {
    /// Each exact path, with the importers of the failed imports that it would resolve.
    pub paths: BTreeMap<PathBuf, BTreeSet<String>>,
    /// Each root (a package root of a bare subpath or of a `#imports` name), with the importers of its failed imports.
    pub roots: BTreeMap<PathBuf, BTreeSet<String>>,
}

impl MissingSet {
    /// Whether no failed import is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.roots.is_empty()
    }

    /// The importers whose failed import a Create of `path` (a file or a directory) can repair: an exact path is `path`
    /// or below it (a directory moved in), or a root is at or below `path`, or holds it (R4).
    #[must_use]
    pub fn importers_of(&self, path: &Path) -> BTreeSet<String> {
        let exact = self.paths.iter().filter(|(exact, _)| exact.starts_with(path));
        let roots = self.roots.iter().filter(|(root, _)| root.starts_with(path) || path.starts_with(root));
        exact.chain(roots).flat_map(|(_, importers)| importers.iter().cloned()).collect()
    }
}

/// The paths and roots that one failed import would be repaired by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MissingImport {
    paths: BTreeSet<PathBuf>,
    roots: BTreeSet<PathBuf>,
    /// The lazy entry (its proxy id) of the lazy compile that recorded the pair, if one did.
    origin: Option<String>,
}

/// The record of one engine's failed imports of app code (plan nb-g40, R3): for each (importer, specifier) pair, the
/// exact paths that would resolve it ([`missing_paths`]) and the directories below which a new file can resolve it
/// (a package root, R2). At most [`MISSING_IMPORTS_CAP`] pairs: a further pair records nothing and logs one `warn`
/// for the life of the record.
#[derive(Debug, Clone, Default)]
pub(crate) struct MissingImports {
    pairs: BTreeMap<(String, String), MissingImport>,
    warned: bool,
    /// The lazy entry whose compile runs now (web dev only), which each pair recorded meanwhile keeps.
    origin: Option<String>,
}

impl MissingImports {
    /// A lazy compile of the entry `origin` starts (`Some`) or ends (`None`).
    pub(crate) fn set_origin(&mut self, origin: Option<String>) {
        self.origin = origin;
    }

    /// The import `specifier` of `importer` failed: a Create of one of `paths`, or of a file below one of `roots`, can
    /// repair it. It replaces the last record of the same pair. A pair with no path and no root records nothing.
    pub(crate) fn insert(
        &mut self,
        importer: &str,
        specifier: &str,
        paths: impl IntoIterator<Item = PathBuf>,
        roots: impl IntoIterator<Item = PathBuf>,
    ) {
        let record = MissingImport { paths: paths.into_iter().collect(), roots: roots.into_iter().collect(), origin: self.origin.clone() };
        if record.paths.is_empty() && record.roots.is_empty() {
            return;
        }
        let key = (importer.to_string(), specifier.to_string());
        if !self.pairs.contains_key(&key) && self.pairs.len() >= MISSING_IMPORTS_CAP {
            if !self.warned {
                self.warned = true;
                tracing::warn!(
                    importer,
                    specifier,
                    cap = MISSING_IMPORTS_CAP,
                    "the record of failed imports is full: a new file that repairs a further failed import needs an edit of its importer"
                );
            }
            return;
        }
        self.pairs.insert(key, record);
    }

    /// The import `specifier` of `importer` resolved: its record goes.
    pub(crate) fn resolved(&mut self, importer: &str, specifier: &str) {
        self.pairs.remove(&(importer.to_string(), specifier.to_string()));
    }

    /// `importer` was read again or deleted: the record of each of its imports goes.
    pub(crate) fn forget(&mut self, importer: &str) {
        self.pairs.retain(|(of, _), _| of != importer);
    }

    /// `dir` (a file or a directory) was deleted: the record of each importer at or below it goes.
    pub(crate) fn forget_below(&mut self, dir: &Path) {
        self.pairs.retain(|(of, _), _| !Path::new(of.split_once('?').map_or(of.as_str(), |(file, _)| file)).starts_with(dir));
    }

    /// The importer of each pair, and the lazy entry of each pair that a lazy compile recorded.
    pub(crate) fn importers(&self) -> BTreeSet<String> {
        self.pairs.iter().flat_map(|((importer, _), record)| std::iter::once(importer.clone()).chain(record.origin.clone())).collect()
    }

    /// Keeps the pairs for which `keep(importer, lazy entry)` is true.
    pub(crate) fn retain_importers(&mut self, mut keep: impl FnMut(&str, Option<&str>) -> bool) {
        self.pairs.retain(|(of, _), record| keep(of, record.origin.as_deref()));
    }

    /// No failed import is left (a full build, a new engine).
    pub(crate) fn clear(&mut self) {
        self.pairs.clear();
    }

    /// The paths and roots of every pair, each with its importers.
    pub(crate) fn set(&self) -> MissingSet {
        let mut set = MissingSet::default();
        for ((importer, _), record) in &self.pairs {
            for path in &record.paths {
                set.paths.entry(path.clone()).or_default().insert(importer.clone());
            }
            for root in &record.roots {
                set.roots.entry(root.clone()).or_default().insert(importer.clone());
            }
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ruling N2 of the native-modules plan: the hint is for `@ferrobase/native` and its subpaths only.
    #[test]
    fn only_a_listed_package_gets_a_hint() {
        let hint = missing_package_hint("@ferrobase/native").unwrap();
        assert!(hint.contains("add `@ferrobase/native` to the app's dependencies and build the binary again"), "{hint}");
        assert_eq!(missing_package_hint("@ferrobase/native/sub"), Some(hint));
        for other in ["@ferrobase/nativex", "@ferrobase/client", "native", "./@ferrobase/native", "@other/native"] {
            assert_eq!(missing_package_hint(other), None, "{other}");
        }
    }

    /// Spec 14.4.6: the app's own `paths` with absolute targets, from the file that sets them or its `baseUrl`, through
    /// `extends`; none with no `tsconfig.json`.
    #[test]
    fn the_app_paths_are_absolute() {
        let (_dir, app) = alias_app(
            "{\n  // a comment\n  \"compilerOptions\": { \"paths\": { \"~/*\": [\"./*\"], \"@lib\": [\"./lib/index.ts\", \"./lib/alt\"] } },\n}\n",
        );
        let want = |rows: &[(&str, &[&str])]| -> Vec<(String, Vec<PathBuf>)> {
            rows.iter().map(|(key, targets)| ((*key).to_string(), targets.iter().map(|t| app.join(t)).collect())).collect()
        };
        assert_eq!(app_tsconfig_paths(&app).unwrap(), want(&[("~/*", &["*"]), ("@lib", &["lib/index.ts", "lib/alt"])]));

        put(&app, "config/base.json", r#"{"compilerOptions":{"baseUrl":"..","paths":{"@x/*":["src/*"]}}}"#);
        put(&app, "tsconfig.json", r#"{"extends":"./config/base.json"}"#);
        assert_eq!(app_tsconfig_paths(&app).unwrap(), want(&[("@x/*", &["src/*"])]));

        std::fs::remove_file(app.join("tsconfig.json")).unwrap();
        assert_eq!(app_tsconfig_paths(&app).unwrap(), want(&[]));
    }

    /// Spec 14.4.6, the shell: the root `tsconfig.json` loads the generated `tsconfig.ferrobase.json` last. Its paths
    /// (the app's own, rebased, and the peer entries) are never the app's own paths, else a removed peer stays in the
    /// next file. The app's own paths come from the other files of the chain.
    #[test]
    fn the_app_paths_never_come_from_the_generated_file() {
        let (_dir, app) = alias_app(r#"{"compilerOptions":{}}"#);
        let want = |rows: &[(&str, &[&str])]| -> Vec<(String, Vec<PathBuf>)> {
            rows.iter().map(|(key, targets)| ((*key).to_string(), targets.iter().map(|t| app.join(t)).collect())).collect()
        };
        put(&app, "tsconfig.base.json", r#"{"compilerOptions":{"paths":{"~/*":["./*"]}}}"#);
        let generated = format!(
            r#"{{"//":"{GENERATED_MARK} Do not edit.","compilerOptions":{{"paths":{{"~/*":["./*"],"@t/gone/api":["./packages/gone/api.ts"]}}}}}}"#
        );
        put(&app, "tsconfig.ferrobase.json", &generated);
        put(&app, "tsconfig.json", r#"{"extends":["./tsconfig.base.json","./tsconfig.ferrobase.json"]}"#);
        assert_eq!(app_tsconfig_paths(&app).unwrap(), want(&[("~/*", &["*"])]));

        // With no other file that sets paths, the app has no paths of its own.
        put(&app, "tsconfig.json", r#"{"extends":"./tsconfig.ferrobase.json"}"#);
        assert_eq!(app_tsconfig_paths(&app).unwrap(), want(&[]));
    }

    /// A file of the user with the name of the generated file, and with no mark of `ferrobase types`, is a file of the
    /// app: its paths stay app paths.
    #[test]
    fn a_user_file_with_the_generated_name_keeps_its_paths() {
        let (_dir, app) = alias_app(r#"{"extends":"./tsconfig.ferrobase.json"}"#);
        put(&app, "tsconfig.ferrobase.json", r#"{"compilerOptions":{"paths":{"@lib/*":["./lib/*"]}}}"#);
        assert_eq!(app_tsconfig_paths(&app).unwrap(), vec![("@lib/*".to_string(), vec![app.join("lib/*")])]);
    }

    #[test]
    fn a_path_from_the_app_goes_up_for_a_target_outside() {
        let app = Path::new("/work/app");
        assert_eq!(path_from(app, Path::new("/work/app/lib/x")), "lib/x");
        assert_eq!(path_from(app, Path::new("/work/shared/*")), "../shared/*");
        assert_eq!(path_from(app, Path::new("/work/app/../../elsewhere")), "../../elsewhere");
        assert_eq!(path_from(app, app), ".");
    }

    #[test]
    fn the_web_lists_have_no_native_extension_and_no_react_native_condition() {
        assert!(WEB_EXTENSIONS.iter().all(|e| NATIVE_SUFFIXES.iter().all(|s| !e.contains(s))));
        assert!(!WEB_CONDITIONS.contains(&"react-native"));
        assert!(!WEB_MAIN_FIELDS.contains(&"react-native"));
    }

    /// The web list has the same source extensions as the native-file check, each plain and with `.web`.
    #[test]
    fn every_source_extension_resolves_on_the_web_with_its_web_twin() {
        use std::collections::BTreeSet;
        let plain: BTreeSet<&str> = WEB_EXTENSIONS.iter().filter(|e| !e.starts_with(".web.") && *e != &".json").map(|e| &e[1..]).collect();
        let web: BTreeSet<&str> = WEB_EXTENSIONS.iter().filter_map(|e| e.strip_prefix(".web.")).collect();
        let source: BTreeSet<&str> = SOURCE_EXTENSIONS.iter().copied().collect();
        assert_eq!(plain, source);
        assert_eq!(web, source);
    }

    /// The bound of a test that would hang (as `HANG_GUARD` of `ferrobase_sync::test_support`): a failure, not a wait.
    const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

    /// Resolve options of the shape of Rolldown's: two extensions, `.js` also `.ts`, `main`, `index`.
    fn options() -> OxcOptions {
        OxcOptions {
            extensions: vec![".ts".into(), ".tsx".into()],
            extension_alias: vec![(".js".into(), vec![".ts".into(), ".js".into()])],
            main_fields: vec!["main".into()],
            main_files: vec!["index".into()],
            ..OxcOptions::default()
        }
    }

    /// A private directory and its canonical path.
    fn project() -> (tempfile::TempDir, PathBuf) {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        (dir, root)
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The paths of the import `specifier` of `<root>/app/index.tsx`, with `root` as the only root.
    fn missing_of(root: &Path, specifier: &str) -> BTreeSet<PathBuf> {
        relative_base(&root.join("app/index.tsx"), specifier)
            .map_or_default(|base| missing_paths(&base, &[root.to_path_buf()], &options()))
            .into_iter()
            .collect()
    }

    fn paths_in(dir: &Path, names: &[&str]) -> BTreeSet<PathBuf> {
        names.iter().map(|name| dir.join(name)).collect()
    }

    /// Plan nb-g40, Task 2: a relative import with a query names the file before the query, with each extension and
    /// as a directory.
    #[test]
    fn the_paths_of_a_relative_import_drop_its_query() {
        let (_dir, root) = project();
        let expected =
            paths_in(&root.join("app"), &["a.css", "a.css.ts", "a.css.tsx", "a.css/package.json", "a.css/index.ts", "a.css/index.tsx"]);
        assert_eq!(missing_of(&root, "./a.css?url"), expected);
    }

    /// Plan nb-g40, Task 2: `extension_alias` gives the path with each alias in place of the extension.
    #[test]
    fn the_paths_of_a_relative_import_follow_the_extension_alias() {
        let (_dir, root) = project();
        let expected =
            paths_in(&root.join("lib"), &["x.js", "x.js.ts", "x.js.tsx", "x.ts", "x.js/package.json", "x.js/index.ts", "x.js/index.tsx"]);
        assert_eq!(missing_of(&root, "../lib/x.js"), expected);
    }

    /// Plan nb-g40, Task 2: the `main` of a directory's `package.json`, as a file and as a directory.
    #[test]
    fn the_paths_of_a_directory_follow_the_main_of_its_package_json() {
        let (_dir, root) = project();
        write(&root.join("app/dir/package.json"), r#"{ "main": "lib/main" }"#);
        let expected = paths_in(
            &root.join("app/dir"),
            &[
                "../dir",
                "../dir.ts",
                "../dir.tsx",
                "package.json",
                "lib/main",
                "lib/main.ts",
                "lib/main.tsx",
                "lib/main/index.ts",
                "lib/main/index.tsx",
                "index.ts",
                "index.tsx",
            ],
        );
        let expected: BTreeSet<PathBuf> = expected.iter().map(|path| normalize(path)).collect();
        assert_eq!(missing_of(&root, "./dir"), expected);
    }

    /// Plan nb-g40, Task 2: a bare name, a `#imports` name and an importer that is no absolute path give no base; a
    /// base outside the roots gives nothing (R4).
    #[test]
    fn a_bare_name_or_a_base_outside_the_roots_gives_nothing() {
        let (_dir, root) = project();
        assert_eq!(relative_base(&root.join("app/index.tsx"), "react"), None);
        assert_eq!(relative_base(&root.join("app/index.tsx"), "#x/fresh"), None);
        assert_eq!(relative_base(Path::new("app/index.tsx"), "./x"), None);
        let (_other, outside) = project();
        assert_eq!(missing_paths(&outside.join("x"), std::slice::from_ref(&root), &options()), Vec::<PathBuf>::new());
        assert_eq!(missing_of(&root, "../../x"), BTreeSet::new());
    }

    /// Plan nb-g40, Task 2 (security): a `package.json` that is a link (to a valid file outside the roots) is not
    /// read; its path is still a path of the import.
    #[test]
    fn a_package_json_that_is_a_link_is_not_read() {
        let (_dir, root) = project();
        let (_other, outside) = project();
        write(&outside.join("package.json"), r#"{ "main": "secret" }"#);
        std::fs::create_dir_all(root.join("app/dir")).unwrap();
        std::os::unix::fs::symlink(outside.join("package.json"), root.join("app/dir/package.json")).unwrap();
        let paths = missing_of(&root, "./dir");
        assert!(paths.contains(&root.join("app/dir/package.json")), "{paths:#?}");
        assert!(!paths.contains(&root.join("app/dir/secret.ts")), "{paths:#?}");
    }

    /// Plan nb-g40, Task 2 (security): a FIFO named `package.json` is not opened, so the call does not block.
    #[test]
    fn a_package_json_that_is_a_fifo_is_not_opened() {
        let (_dir, root) = project();
        std::fs::create_dir_all(root.join("app/dir")).unwrap();
        let fifo = root.join("app/dir/package.json");
        let status = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success(), "mkfifo {} failed", fifo.display());
        let (send, receive) = std::sync::mpsc::channel();
        let from = root.clone();
        ferrobase_spawn::spawn_thread(move || send.send(missing_of(&from, "./dir")));
        let paths = receive.recv_timeout(HANG_GUARD).expect("the call returns");
        assert!(paths.contains(&fifo), "{paths:#?}");
    }

    /// Plan nb-g40, Task 2 (security): a `package.json` whose canonical path is outside the roots (a parent directory
    /// that is a link out) is not read.
    #[test]
    fn a_package_json_whose_canonical_path_is_outside_the_roots_is_not_read() {
        let (_dir, root) = project();
        let (_other, outside) = project();
        write(&outside.join("pkg/package.json"), r#"{ "main": "secret" }"#);
        std::fs::create_dir_all(root.join("app")).unwrap();
        std::os::unix::fs::symlink(outside.join("pkg"), root.join("app/linked")).unwrap();
        let paths = missing_of(&root, "./linked");
        assert!(paths.contains(&root.join("app/linked/package.json")), "{paths:#?}");
        assert!(!paths.contains(&root.join("app/linked/secret.ts")), "{paths:#?}");
    }

    /// Plan nb-g40, Task 2 (security): a `package.json` over 1 MiB is not read.
    #[test]
    fn a_package_json_over_the_cap_is_not_read() {
        let (_dir, root) = project();
        let pad = "x".repeat(1 << 20);
        write(&root.join("app/big/package.json"), &format!(r#"{{ "main": "big", "pad": "{pad}" }}"#));
        write(&root.join("app/small/package.json"), r#"{ "main": "small" }"#);
        let paths = missing_of(&root, "./big");
        assert!(paths.contains(&root.join("app/big/package.json")), "{paths:#?}");
        assert!(!paths.contains(&root.join("app/big/big.ts")), "{paths:#?}");
        assert!(missing_of(&root, "./small").contains(&root.join("app/small/small.ts")));
    }

    /// Plan nb-g40, final fix wave (security): a `package.json` that another file replaces after the checks and
    /// before the open (a parent directory changed to a link has the same effect) is not read: the opened file is not
    /// the file that was checked.
    #[test]
    fn a_package_json_replaced_before_the_open_is_not_read() {
        let (_dir, root) = project();
        let manifest = root.join("app/dir/package.json");
        write(&manifest, r#"{ "main": "checked" }"#);
        write(&root.join("app/other.json"), r#"{ "main": "swapped" }"#);
        let swap = |canonical: &Path| std::fs::rename(root.join("app/other.json"), canonical).unwrap();
        assert_eq!(read_package_json_with(&manifest, std::slice::from_ref(&root), swap), None);
        // Twin: with no change in the window, the file is read.
        assert_eq!(read_package_json_with(&manifest, std::slice::from_ref(&root), |_| {}).as_deref(), Some(r#"{ "main": "swapped" }"#));
    }

    /// Plan nb-g40, final fix wave (R4): a `main` that names a path outside the roots adds no path.
    #[test]
    fn a_main_outside_the_roots_adds_no_path() {
        let (_dir, root) = project();
        write(&root.join("app/dir/package.json"), r#"{ "main": "../../../outside/x" }"#);
        let paths = missing_of(&root, "./dir");
        let outside: Vec<&PathBuf> = paths.iter().filter(|path| !path.starts_with(&root)).collect();
        assert!(outside.is_empty(), "{outside:#?}");
        assert!(paths.contains(&root.join("app/dir/package.json")), "{paths:#?}");
    }

    /// Plan nb-g40, Task 2 (R3): the record of failed imports by (importer, specifier) pair.
    #[test]
    fn the_record_of_failed_imports_keeps_each_pair_until_it_resolves_or_its_importer_goes() {
        let mut record = MissingImports::default();
        let path = |name: &str| PathBuf::from("/app").join(name);
        record.insert("/app/a.ts", "./x", [path("x.ts"), path("x/index.ts")], []);
        record.insert("/app/a.ts", "@l/p/sub", [path("linked/package.json")], [path("linked")]);
        record.insert("/app/b.ts", "./y", [path("y.ts")], []);
        record.insert("/app/c.ts", "./z", [], []);
        assert_eq!(record.paths(), BTreeSet::from([path("x.ts"), path("x/index.ts"), path("linked/package.json"), path("y.ts")]));
        assert_eq!(record.roots(), BTreeSet::from([path("linked")]));
        let importers = |names: &[&str]| names.iter().map(|name| (*name).to_string()).collect::<BTreeSet<String>>();
        assert_eq!(record.importers_of(&path("x.ts")), importers(&["/app/a.ts"]));
        assert_eq!(record.importers_of(&path("x")), importers(&["/app/a.ts"]), "a directory that holds an exact path");
        assert_eq!(record.importers_of(&path("linked/sub/new.ts")), importers(&["/app/a.ts"]), "a file below a root");
        assert_eq!(record.importers_of(Path::new("/app")), importers(&["/app/a.ts", "/app/b.ts"]), "a directory above");
        assert_eq!(record.importers_of(&path("other.ts")), importers(&[]));

        record.insert("/app/b.ts", "./y", [path("y.tsx")], []);
        assert!(record.paths().contains(&path("y.tsx")) && !record.paths().contains(&path("y.ts")), "a new record replaces");
        record.resolved("/app/a.ts", "./x");
        assert_eq!(record.paths(), BTreeSet::from([path("linked/package.json"), path("y.tsx")]));
        record.forget("/app/a.ts");
        assert_eq!((record.paths(), record.roots()), (BTreeSet::from([path("y.tsx")]), BTreeSet::new()));
        record.clear();
        assert_eq!(record.paths(), BTreeSet::new());
    }

    /// Plan nb-g40, fix round of Task 3 (R3): a `Delete` of a directory drops the pairs of each importer at or below it
    /// (also an importer id with a query), and no pair of a file whose name only starts with the directory's.
    #[test]
    fn a_deleted_directory_drops_the_pairs_of_its_importers() {
        let mut record = MissingImports::default();
        let path = |name: &str| PathBuf::from("/app").join(name);
        record.insert("/app/lib/sub/a.ts", "./x", [path("lib/sub/x.ts")], []);
        record.insert("/app/lib/sub/deep/b.ts?raw", "./y", [path("lib/sub/deep/y.ts")], []);
        record.insert("/app/lib/subway.ts", "./z", [path("lib/z.ts")], []);
        record.insert("/app/lib/c.ts", "./w", [path("lib/w.ts")], []);
        record.forget_below(&path("lib/sub"));
        assert_eq!(record.paths(), BTreeSet::from([path("lib/z.ts"), path("lib/w.ts")]));
        record.forget_below(&path("lib/c.ts"));
        assert_eq!(record.paths(), BTreeSet::from([path("lib/z.ts")]), "a file is at or below itself");
    }

    /// Plan nb-g40, fix round of Task 3 (R4): the package scope of an importer is searched no higher than the project
    /// roots (the app and the importer's own package), so a `package.json` above them gives no root.
    #[test]
    fn the_package_scope_stops_at_the_project_roots() {
        let (_dir, root) = project();
        write(&root.join("package.json"), "{}");
        let app = root.join("site");
        let importer = app.join("app/index.tsx");
        write(&importer, "");
        let reads = |importer: &Path, owner: Option<&Path>| failed_import_reads(&app, None, importer, "#x/fresh", &options(), owner);
        assert_eq!(reads(&importer, None), (Vec::new(), Vec::new()), "a package.json above the app");
        let linked = root.join("linked");
        let file = linked.join("src/a.ts");
        write(&file, "");
        assert_eq!(reads(&file, Some(&linked)), (Vec::new(), Vec::new()), "a package.json above the importer's package");
        write(&linked.join("package.json"), "{}");
        assert_eq!(reads(&file, Some(&linked)), (vec![linked.join("package.json")], vec![linked.clone()]));
        assert_eq!(reads(&file, None), (Vec::new(), Vec::new()), "an importer outside the app with no package");
        write(&app.join("package.json"), "{}");
        assert_eq!(reads(&importer, None), (vec![app.join("package.json")], vec![app.clone()]));
    }

    /// Plan nb-g40, fix round of Task 3 (R2): the paths of a failed import have no query: the resolve used the path
    /// without it (`x.css?url`), for an alias as for a relative import.
    #[test]
    fn the_paths_of_a_failed_import_have_no_query() {
        let (_dir, root) = project();
        write(&root.join("tsconfig.json"), r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@/*": ["./*"] } } }"#);
        let tsconfig = Tsconfig::load(&root).unwrap();
        let importer = root.join("app/index.tsx");
        for specifier in ["@/lib/x.css?url", "../lib/x.css?url"] {
            let (paths, _) = failed_import_reads(&root, tsconfig.as_ref(), &importer, specifier, &options(), None);
            assert!(paths.contains(&root.join("lib/x.css")), "{specifier}: {paths:#?}");
            assert!(paths.iter().all(|path| !path.to_string_lossy().contains('?')), "{specifier}: {paths:#?}");
        }
    }

    /// Plan nb-g40, fix round of Task 3 (R2): an absolute specifier records the paths that would resolve it, inside the
    /// project roots only.
    #[test]
    fn an_absolute_failed_import_records_its_paths() {
        let (_dir, root) = project();
        let importer = root.join("app/index.tsx");
        let absolute = root.join("lib/fresh");
        let (paths, roots) = failed_import_reads(&root, None, &importer, &absolute.to_string_lossy(), &options(), None);
        let paths: BTreeSet<PathBuf> = paths.into_iter().collect();
        assert!(paths_in(&root.join("lib"), &["fresh", "fresh.ts", "fresh.tsx", "fresh/index.ts"]).is_subset(&paths), "{paths:#?}");
        assert_eq!(roots, Vec::<PathBuf>::new());
        let (paths, _) = failed_import_reads(&root, None, &importer, "/elsewhere/fresh", &options(), None);
        assert_eq!(paths, Vec::<PathBuf>::new());
    }

    /// The views of [`MissingImports::set`] that the record tests read.
    impl MissingImports {
        fn paths(&self) -> BTreeSet<PathBuf> {
            self.set().paths.into_keys().collect()
        }

        fn roots(&self) -> BTreeSet<PathBuf> {
            self.set().roots.into_keys().collect()
        }

        fn importers_of(&self, path: &Path) -> BTreeSet<String> {
            self.set().importers_of(path)
        }
    }

    /// Plan nb-g40, Task 2 (R3): at most 1 024 pairs; a further pair records nothing and logs one `warn` for the life
    /// of the record. A pair already in the record can still be recorded again.
    #[test]
    fn the_record_of_failed_imports_keeps_at_most_its_cap() {
        let path = |index: usize| PathBuf::from(format!("/app/f{index}.ts"));
        let (log, record) = ferrobase_testlog::capture(|| {
            let mut record = MissingImports::default();
            for index in 0..MISSING_IMPORTS_CAP + 2 {
                record.insert(&format!("/app/i{index}.ts"), "./f", [path(index)], []);
            }
            record.insert("/app/i0.ts", "./f", [path(9999)], []);
            record
        });
        let paths = record.paths();
        assert_eq!(paths.len(), MISSING_IMPORTS_CAP);
        assert!(!paths.contains(&path(MISSING_IMPORTS_CAP)) && !paths.contains(&path(MISSING_IMPORTS_CAP + 1)));
        assert!(paths.contains(&path(9999)) && !paths.contains(&path(0)), "the pair of /app/i0.ts is replaced");
        let warns = log.events.iter().filter(|event| event.level == tracing::Level::WARN).count();
        assert_eq!(warns, 1);
    }

    const DUAL: &str = r#"{"name":"fx-dual","main":"cjs.cjs","module":"esm.js","exports":{".":{"import":"./esm.js","require":"./cjs.cjs"},"./sub":{"import":"./sub/esm.js","require":"./sub/cjs.cjs"}}}"#;

    fn put(root: &Path, relative: &str, text: &str) {
        let file = root.join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    /// A package with the files of `DUAL` at `dir`, with `json` as its `package.json`.
    fn dual_package(dir: &Path, json: &str) {
        put(dir, "package.json", json);
        for file in ["esm.js", "cjs.cjs", "sub/esm.js", "sub/cjs.cjs", "sub/index.js"] {
            put(dir, file, "export default 1\n");
        }
    }

    /// An app (canonical) with `tsconfig` and the importer `app/index.tsx`.
    fn alias_app(tsconfig: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap();
        put(&app, "package.json", r#"{"name":"tiny"}"#);
        put(&app, "tsconfig.json", tsconfig);
        put(&app, "app/index.tsx", "export default 1\n");
        (dir, app)
    }

    fn entries(app: &Path) -> (AliasEntries, Tsconfig) {
        let entries = AliasEntries::new(
            app,
            rolldown_common::Platform::Neutral,
            crate::native::resolve::native_resolve_options(crate::native::Platform::Ios, app),
        );
        (entries, Tsconfig::load(app).unwrap().unwrap())
    }

    fn entry(app: &Path, specifier: &str, kind: rolldown_common::ImportKind) -> Option<(String, PathBuf)> {
        let (entries, tsconfig) = entries(app);
        let importer = app.join("app/index.tsx");
        entries.package_entry(&tsconfig, &importer, &importer.to_string_lossy(), specifier, kind).unwrap()
    }

    const DUAL_ALIASES: &str =
        r#"{"compilerOptions":{"paths":{"fx-dual":["./node_modules/fx-dual"],"fx-dual/sub":["./node_modules/fx-dual/sub"]}}}"#;

    #[test]
    fn a_directory_alias_takes_the_exports_file() {
        use rolldown_common::ImportKind;
        let (_dir, app) = alias_app(DUAL_ALIASES);
        let package = app.join("node_modules/fx-dual");
        dual_package(&package, DUAL);
        let package = package.canonicalize().unwrap();
        assert_eq!(entry(&app, "fx-dual", ImportKind::Import), Some(("fx-dual".to_string(), package.join("esm.js"))));
        assert_eq!(entry(&app, "fx-dual", ImportKind::Require), Some(("fx-dual".to_string(), package.join("cjs.cjs"))));
        assert_eq!(entry(&app, "fx-dual/sub", ImportKind::Import), Some(("fx-dual/sub".to_string(), package.join("sub/esm.js"))));
    }

    #[test]
    fn a_directory_alias_keeps_its_result_when_there_is_no_export() {
        use rolldown_common::ImportKind::Import;
        // No `exports`.
        let (_dir, app) = alias_app(DUAL_ALIASES);
        dual_package(&app.join("node_modules/fx-dual"), r#"{"name":"fx-dual","main":"cjs.cjs","module":"esm.js"}"#);
        assert_eq!(entry(&app, "fx-dual", Import), None);
        assert_eq!(entry(&app, "fx-dual/sub", Import), None);
        // `exports` with no `./sub`.
        let (_dir, app) = alias_app(DUAL_ALIASES);
        dual_package(&app.join("node_modules/fx-dual"), r#"{"name":"fx-dual","main":"cjs.cjs","exports":{".":"./esm.js"}}"#);
        assert_eq!(entry(&app, "fx-dual/sub", Import), None);
        // A file alias.
        let (_dir, app) = alias_app(r#"{"compilerOptions":{"paths":{"fx-dual":["./node_modules/fx-dual/esm.js"]}}}"#);
        dual_package(&app.join("node_modules/fx-dual"), DUAL);
        assert_eq!(entry(&app, "fx-dual", Import), None);
        // An importer under `node_modules`: no alias applies to it.
        let (_dir, app) = alias_app(DUAL_ALIASES);
        dual_package(&app.join("node_modules/fx-dual"), DUAL);
        put(&app, "node_modules/user/index.js", "export default 1\n");
        let (entries, tsconfig) = entries(&app);
        let origin = app.join("node_modules/user/index.js");
        assert_eq!(entries.package_entry(&tsconfig, &origin, &origin.to_string_lossy(), "fx-dual", Import).unwrap(), None);
        // `"exports": null` is no `exports` (Node's PACKAGE_SELF_RESOLVE and PACKAGE_EXPORTS_RESOLVE skip it).
        let (_dir, app) = alias_app(DUAL_ALIASES);
        dual_package(&app.join("node_modules/fx-dual"), r#"{"name":"fx-dual","main":"cjs.cjs","module":"esm.js","exports":null}"#);
        assert_eq!(entry(&app, "fx-dual", Import), None);
        // A directory of the app, whose own package.json has `exports`: the app is no package here.
        let (_dir, app) = alias_app(r#"{"compilerOptions":{"paths":{"~/*":["./*"]}}}"#);
        put(&app, "package.json", r#"{"name":"tiny","exports":{".":"./lib/other.js","./lib":"./lib/other.js"}}"#);
        put(&app, "lib/index.js", "export default 1\n");
        put(&app, "lib/other.js", "export default 2\n");
        assert_eq!(entry(&app, "~/lib", Import), None);
    }

    /// A subpath directory whose `package.json` points its `main` out of the directory (the old subpath pattern,
    /// `sub/package.json` with `"main": "../dist/sub.cjs"`) is a directory, not a file alias: it takes the `exports` file.
    #[test]
    fn a_subpath_directory_with_a_main_outside_it_takes_the_exports_file() {
        let (_dir, app) = alias_app(r#"{"compilerOptions":{"paths":{"fx-dual/sub":["./node_modules/fx-dual/sub"]}}}"#);
        let package = app.join("node_modules/fx-dual");
        put(&package, "package.json", r#"{"name":"fx-dual","exports":{"./sub":{"import":"./dist/sub.mjs","require":"./dist/sub.cjs"}}}"#);
        put(&package, "sub/package.json", r#"{"main":"../dist/sub.cjs"}"#);
        put(&package, "dist/sub.cjs", "module.exports = 1\n");
        put(&package, "dist/sub.mjs", "export default 1\n");
        let package = package.canonicalize().unwrap();
        assert_eq!(
            entry(&app, "fx-dual/sub", rolldown_common::ImportKind::Import),
            Some(("fx-dual/sub".to_string(), package.join("dist/sub.mjs")))
        );
    }

    /// A package inside the app and not in `node_modules` (`packages/ui`): the nearest `package.json` below the app.
    #[test]
    fn a_directory_alias_to_a_package_of_the_app_takes_its_exports() {
        let (_dir, app) = alias_app(r#"{"compilerOptions":{"paths":{"@acme/ui":["./packages/ui"],"@acme/ui/*":["./packages/ui/*"]}}}"#);
        dual_package(&app.join("packages/ui"), &DUAL.replace("fx-dual", "@acme/ui"));
        let package = app.join("packages/ui");
        assert_eq!(entry(&app, "@acme/ui", rolldown_common::ImportKind::Import), Some(("@acme/ui".to_string(), package.join("esm.js"))));
        assert_eq!(
            entry(&app, "@acme/ui/sub", rolldown_common::ImportKind::Import),
            Some(("@acme/ui/sub".to_string(), package.join("sub/esm.js")))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_alias_to_a_linked_member_takes_its_exports() {
        let (_dir, app) = alias_app(r#"{"compilerOptions":{"paths":{"@acme/ui":["./node_modules/@acme/ui"]}}}"#);
        let outside = ferrobase_testlog::private_tempdir();
        let member = outside.path().canonicalize().unwrap().join("ui");
        dual_package(&member, &DUAL.replace("fx-dual", "@acme/ui"));
        std::fs::create_dir_all(app.join("node_modules/@acme")).unwrap();
        std::os::unix::fs::symlink(&member, app.join("node_modules/@acme/ui")).unwrap();
        assert_eq!(entry(&app, "@acme/ui", rolldown_common::ImportKind::Import), Some(("@acme/ui".to_string(), member.join("esm.js"))));
    }

    #[cfg(unix)]
    #[test]
    fn an_exports_file_outside_the_package_fails() {
        let (_dir, app) = alias_app(DUAL_ALIASES);
        let package = app.join("node_modules/fx-dual");
        dual_package(&package, DUAL);
        put(&app, "elsewhere.js", "export default 'ELSEWHERE'\n");
        std::fs::remove_file(package.join("esm.js")).unwrap();
        std::os::unix::fs::symlink(app.join("elsewhere.js"), package.join("esm.js")).unwrap();
        let (entries, tsconfig) = entries(&app);
        // Resolved from the app (as a one-copy import or a linked package's import is): the error names the importer.
        let origin = app.join("package.json");
        let importer = app.join("app/index.tsx");
        let result = entries.package_entry(&tsconfig, &origin, &importer.to_string_lossy(), "fx-dual", rolldown_common::ImportKind::Import);
        match result {
            Err(BuildError::UnsupportedImport { importer, import, reason }) => {
                assert_eq!(importer, "app/index.tsx");
                assert_eq!(import, "fx-dual");
                assert!(reason.contains("fx-dual"), "{reason}");
                assert!(!format!("{importer} {reason}").contains(app.to_str().unwrap()), "{importer} {reason}");
            }
            other => panic!("the exports file outside the package was taken: {other:?}"),
        }
    }

    /// The `package.json` of an aliased package is read with the guards of [`read_package_json`]: a `package.json`
    /// that is a link is not read, so the alias result stands.
    #[cfg(unix)]
    #[test]
    fn a_directory_alias_does_not_read_a_package_json_that_is_a_link() {
        let (_dir, app) = alias_app(DUAL_ALIASES);
        let package = app.join("node_modules/fx-dual");
        dual_package(&package, DUAL);
        std::fs::rename(package.join("package.json"), app.join("fx-dual.json")).unwrap();
        std::os::unix::fs::symlink(app.join("fx-dual.json"), package.join("package.json")).unwrap();
        assert_eq!(entry(&app, "fx-dual", rolldown_common::ImportKind::Import), None);
        // Twin: the same file in place is read.
        std::fs::remove_file(package.join("package.json")).unwrap();
        std::fs::rename(app.join("fx-dual.json"), package.join("package.json")).unwrap();
        let package = package.canonicalize().unwrap();
        assert_eq!(entry(&app, "fx-dual", rolldown_common::ImportKind::Import), Some(("fx-dual".to_string(), package.join("esm.js"))));
    }
}
