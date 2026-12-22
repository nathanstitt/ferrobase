//! Module resolution of the web build: the platform extensions and package conditions that One's web
//! build uses, and the app's `tsconfig.json` (`baseUrl`, `paths`, `extends`).
//!
//! Rolldown's resolver (`oxc_resolver`) does the resolving: extensions, `exports` conditions, `main`
//! fields and tsconfig `paths` are options of it. This module sets the options, reads the tsconfig
//! once to check it (a parse error, a target outside the app), and explains an import that did not
//! resolve (the importer, the alias that matched and the paths that it tried, a native-only file).
use std::{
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
/// `.jsx` (gluestack's `withStyleContext/index.jsx`). `.web.jsx` is the last web file, so every `.web.*` file still
/// wins over every plain file; `.jsx` takes its place in Vite's `DEFAULT_EXTENSIONS` (after `.ts`, before `.tsx`).
/// No `.native`, `.ios` or `.android` file is ever in the list.
pub(crate) const WEB_EXTENSIONS: &[&str] =
    &[".web.tsx", ".web.ts", ".web.mjs", ".web.js", ".web.jsx", ".mjs", ".js", ".ts", ".jsx", ".tsx", ".json"];

/// The conditions of a package `exports` map on the web: `vxrn-web` (`vxrn/src/config/getBaseVitePlugins.ts`,
/// the client environment), Vite's client conditions `module`, `browser` and `production`, and `import`
/// and `default`. The order in an `exports` map decides, not this list. `react-native` is not in it.
pub(crate) const WEB_CONDITIONS: &[&str] = &["vxrn-web", "browser", "module", "production", "import", "default"];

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
    } else if let Some(tsconfig) = tsconfig {
        if let Some((alias, tried)) = tsconfig.matched_alias(specifier) {
            line.push_str(&format!("; the tsconfig alias \"{alias}\" maps it to {} and no file exists there", tried.join(", ")));
            bases.extend(tried.iter().map(|p| app.join(p)));
        } else if let Some(candidate) = tsconfig.base_url_candidate(specifier) {
            bases.push(app.join(&candidate));
        }
    }
    let native = native_files(app, &bases);
    if !native.is_empty() {
        line.push_str(&format!(
            "; only a native file exists ({}), and the web build never uses .native, .ios or .android files",
            native.join(", ")
        ));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// The web build resolves every source extension that the native-file check knows, each also with its `.web`
    /// twin, so a file that a native suffix would name always has a web counterpart that resolves.
    #[test]
    fn every_source_extension_resolves_on_the_web_with_its_web_twin() {
        use std::collections::BTreeSet;
        let plain: BTreeSet<&str> = WEB_EXTENSIONS.iter().filter(|e| !e.starts_with(".web.") && *e != &".json").map(|e| &e[1..]).collect();
        let web: BTreeSet<&str> = WEB_EXTENSIONS.iter().filter_map(|e| e.strip_prefix(".web.")).collect();
        let source: BTreeSet<&str> = SOURCE_EXTENSIONS.iter().copied().collect();
        assert_eq!(plain, source);
        assert_eq!(web, source);
    }
}
