//! Metro's fallback of a native build when a package's `exports` give no file (plan nb-nb5).
use std::path::{Path, PathBuf};

use rolldown_common::ImportKind;
use rolldown_resolver::{ResolveError, ResolveReturn};

use super::Platform;
use super::resolve::native_resolve_options;

/// The resolver of a bare import whose package's `exports` give no file: the same native options with no `exports`,
/// so that the package root resolves by its main fields and a subpath by plain file lookup.
///
/// Metro's rule (metro-resolver 0.88.1): `resolvePackage` (src/resolve.js:567-610) reads `exports` when the package has
/// them (:568-571). On `PackagePathNotExportedError` (src/PackageExportsResolve.js:37-50 for a subpath that is not
/// listed; the end of `resolvePackageTargetFromExports` for no matching condition or a `null` target) and on
/// `InvalidPackageConfigurationError` (a bad target, a missing target file, mixed `.` and condition keys) it warns
/// "Falling back to file-based resolution" (:593-602) and resolves the path inside the package with no `exports`
/// (`resolveModulePath`, :609, :471-508): as a file with the platform and source extensions, else as a directory by
/// its `package.json` main fields (`react-native`, `browser`, `main`: `@expo/metro-config` ExpoMetroConfig.js:324-328,
/// `getPackageEntryPoint` src/PackageResolve.js:15-39), else `index`. So Metro falls back for every `exports` failure,
/// inside the package that it found. When that gives no file either, `resolveModuleFromTargetPath` gives `null`
/// (src/resolve.js:404-407) and the hierarchical lookup goes on to the next `node_modules` directory (:245-279), where
/// the next copy of the package resolves as any copy: with its `exports` first, then with its own fallback.
///
/// Why more resolvers: Rolldown's resolve options cannot change per call (`PluginContextResolveOptions` has no
/// `exports_fields`), and oxc stops at the first `exports` error with no fallback and no next copy
/// (`load_package_exports`). These are built once per plugin from [`native_resolve_options`], one with `exports_fields`
/// empty, as [`crate::resolve::AliasEntries`] is; they are asked only after the normal resolution failed with an
/// `exports` error of the package.
pub(crate) struct ExportsFallback {
    app: PathBuf,
    resolver: rolldown_resolver::Resolver,
    /// The normal native resolution, for a farther copy of the package.
    with_exports: rolldown_resolver::Resolver,
}

impl std::fmt::Debug for ExportsFallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportsFallback").field("app", &self.app).finish_non_exhaustive()
    }
}

impl ExportsFallback {
    /// The fallback resolver of the native build of `app` for `platform`, with no tsconfig (the plugin calls it only
    /// for a specifier that no tsconfig alias matches).
    pub(crate) fn new(app: &Path, platform: Platform) -> Self {
        use oxc_resolver::FileSystem as _;
        let new = |options| {
            rolldown_resolver::Resolver::new(
                rolldown_fs::OsFileSystem::new(false),
                app.to_path_buf(),
                rolldown_common::Platform::Neutral,
                &rolldown_common::TsConfig::Auto(false),
                options,
            )
        };
        let resolver = new(rolldown::ResolveOptions { exports_fields: Some(Vec::new()), ..native_resolve_options(platform, app) });
        let with_exports = new(native_resolve_options(platform, app));
        Self { app: app.to_path_buf(), resolver, with_exports }
    }

    /// Drops what the resolvers have cached, on the same events as [`crate::resolve::AliasEntries::clear_cache`].
    pub(crate) fn clear_cache(&self) {
        self.resolver.clear_cache();
        self.with_exports.clear_cache();
    }

    /// The file of the bare import `specifier` from `origin` with no `exports`, when the normal resolution failed with
    /// `error`, an `exports` error of the package; `None` (the caller keeps `error`) otherwise.
    ///
    /// The errors: the five `exports` errors of oxc, each of which names the package, and `NotFound`, which oxc gives
    /// for an `exports` target file that does not exist. The copy where oxc stopped is the package that the error
    /// names; for `NotFound`, the first `node_modules/<package>` directory on the lookup path from `origin`, whose
    /// `package.json` has `exports` (else the miss was already a lookup with no `exports`). The fallback file of that
    /// copy must be inside it. When it has none, each farther copy on the lookup path is tried in order, as Metro does:
    /// with its `exports`, then with its own fallback, and its file must be inside it.
    pub(crate) fn resolve(&self, origin: &Path, specifier: &str, kind: ImportKind, error: &ResolveError) -> Option<ResolveReturn> {
        let name = crate::sources::package_name(specifier)?;
        let named = match error {
            ResolveError::NotFound(_) => None,
            _ => Some(exports_error_package(error)?),
        };
        // The package first: for `NotFound` its guard is cheaper than the resolve, and fails for every import of an
        // absent package (a library's `try { require('optional') }`).
        let package = match named {
            Some(path) => {
                let dir =
                    if path.file_name().is_some_and(|file_name| file_name == "package.json") { path.parent()? } else { path.as_path() };
                dir.canonicalize().ok()?
            }
            None => {
                let dir = self.package_copies(origin, name).into_iter().next()?;
                // The guards of a read in a resolve hook (no link, no FIFO, a size cap), with the package as the only root.
                let text = crate::resolve::read_package_json(&dir.join("package.json"), std::slice::from_ref(&dir))?;
                let json = serde_json::from_str::<serde_json::Value>(&text).ok()?;
                // `"exports": null` is no `exports`, as in Node.
                if json.get("exports").is_none_or(serde_json::Value::is_null) {
                    return None;
                }
                dir
            }
        };
        if let Some(found) = inside(&package, self.resolver.resolve(Some(origin), specifier, kind, false)) {
            return Some(found);
        }
        let copies = self.package_copies(origin, name);
        let start = copies.iter().position(|copy| *copy == package)?;
        copies[start + 1..].iter().find_map(|copy| {
            // The `node_modules` directory as the importer: the lookup starts at its parent, so this copy is the first
            // candidate (Metro's next `nodeModulesPath`).
            let modules = copy.ancestors().nth(name.split('/').count()).filter(|dir| dir.ends_with("node_modules"))?;
            match self.with_exports.resolve(Some(modules), specifier, kind, false) {
                Ok(found) => inside(copy, Ok(found)),
                Err(error) if exports_error_package(&error).is_some() || matches!(error, ResolveError::NotFound(_)) => {
                    inside(copy, self.resolver.resolve(Some(modules), specifier, kind, false))
                }
                Err(_) => None,
            }
        })
    }

    /// Each `node_modules/<name>` directory with a `package.json` on the lookup path of a bare import from `origin`,
    /// canonical, nearest first, each once: each directory from the real directory of `origin` up, then the app's own
    /// `node_modules`, in the order of the `modules` of [`native_resolve_options`].
    fn package_copies(&self, origin: &Path, name: &str) -> Vec<PathBuf> {
        let Some(dir) = origin.parent().and_then(|dir| dir.canonicalize().ok()) else { return Vec::new() };
        let mut copies: Vec<PathBuf> = Vec::new();
        let candidates = dir.ancestors().map(|dir| dir.join("node_modules")).chain(std::iter::once(self.app.join("node_modules")));
        for candidate in candidates.map(|modules| modules.join(name)) {
            if !candidate.join("package.json").is_file() {
                continue;
            }
            if let Ok(copy) = candidate.canonicalize()
                && !copies.contains(&copy)
            {
                copies.push(copy);
            }
        }
        copies
    }
}

/// The package path that an `exports` error of oxc names, other than `NotFound`; `None` for any other error.
fn exports_error_package(error: &ResolveError) -> Option<&PathBuf> {
    match error {
        ResolveError::PackagePathNotExported { package_path, .. } => Some(package_path),
        ResolveError::InvalidModuleSpecifier(_, path)
        | ResolveError::InvalidPackageTarget(_, _, path)
        | ResolveError::InvalidPackageConfig(path)
        | ResolveError::InvalidPackageConfigDirectory(path) => Some(path),
        _ => None,
    }
}

/// The resolved file when it is inside the copy `package` (canonical).
fn inside(package: &Path, found: Result<ResolveReturn, ResolveError>) -> Option<ResolveReturn> {
    let found = found.ok()?;
    let file = Path::new(found.path.as_str()).canonicalize().ok()?;
    crate::sources::in_package_source(package, &file).then_some(found)
}

/// Whether Metro warns for the fallback of the bare import `specifier` to `file`. With Expo's
/// `unstable_resolveExportsFromPackageRoot: false` Metro reads `exports` only from the closest `package.json` at or
/// above the target path (metro-resolver src/resolve.js:349-406, 617-619). A `package.json` in a directory between the
/// package root (not included) and the directory of the subpath (included) is that file; it has no `exports` that
/// oxc read, so Metro resolved the import with no `exports` and gave no warning (R5b of plan nb-nb5). The file is the
/// same.
///
/// Two cases are not judged as Metro judges them; each changes only the warning, not the file. A nested `package.json`
/// that has `exports` also gives no warning here (Metro would apply those `exports`, and warn when they miss). A
/// package whose real path has no `node_modules/<name>` (a link out of the app) always gives the warning.
pub(crate) fn metro_warns(specifier: &str, file: &Path) -> bool {
    let Some(name) = crate::sources::package_name(specifier) else { return true };
    let Some(subpath) = specifier.strip_prefix(name) else { return true };
    let Some(package) = file.canonicalize().ok().and_then(|file| package_dir_of(&file, name)) else { return true };
    let mut dir = package;
    for part in Path::new(subpath.trim_start_matches('/')).components() {
        let std::path::Component::Normal(part) = part else { return true };
        dir.push(part);
        if dir.join("package.json").is_file() {
            return false;
        }
    }
    true
}

/// The last `node_modules/<name>` directory on the path of `file` (canonical) that has `file` below it.
fn package_dir_of(file: &Path, name: &str) -> Option<PathBuf> {
    let parts: Vec<_> = file.components().collect();
    let name_parts: Vec<&str> = name.split('/').collect();
    let width = name_parts.len();
    let start = (0..parts.len()).rev().find(|&at| {
        at + width < parts.len().saturating_sub(1)
            && parts[at].as_os_str() == "node_modules"
            && parts[at + 1..=at + width].iter().zip(&name_parts).all(|(part, wanted)| part.as_os_str() == *wanted)
    })?;
    Some(parts[..=start + width].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A package `name` with `fields` in its `package.json` and each marker file of the test.
    fn package(app: &Path, name: &str, fields: &str) {
        let dir = app.join("node_modules").join(name);
        write(&dir.join("package.json"), &format!(r#"{{"name":"{name}",{fields}}}"#));
        let tag = name.to_uppercase().replace('-', "");
        for (file, suffix) in [
            ("main.js", "MAIN"),
            ("rn.js", "RN"),
            ("exp.js", "EXP"),
            ("extra.js", "EXTRA"),
            ("extra.native.js", "EXTRA_NATIVE"),
            ("private/x.js", "PRIVATE"),
        ] {
            write(&dir.join(file), &format!("export const m = 'MARKER_{tag}_{suffix}'\n"));
        }
    }

    fn variant(error: &ResolveError) -> &'static str {
        match error {
            ResolveError::NotFound(_) => "NotFound",
            ResolveError::PackagePathNotExported { .. } => "PackagePathNotExported",
            ResolveError::InvalidPackageConfig(_) => "InvalidPackageConfig",
            ResolveError::InvalidPackageTarget(..) => "InvalidPackageTarget",
            ResolveError::InvalidModuleSpecifier(..) => "InvalidModuleSpecifier",
            ResolveError::InvalidPackageConfigDirectory(_) => "InvalidPackageConfigDirectory",
            _ => "other",
        }
    }

    /// Plan nb-nb5, Task 1: each `exports` miss of Metro's fallback resolves with no `exports` (the main fields in
    /// Metro's order for the root, the native extensions for a subpath); a missing package, a package with no
    /// `exports` and a relative specifier give nothing; a hit is no fallback case.
    #[test]
    fn exports_misses_resolve_without_exports_as_metro() {
        let (_dir, app) = project();
        write(&app.join("package.json"), r#"{"name":"tiny"}"#);
        write(&app.join("app/index.tsx"), "export {}\n");
        package(&app, "fx-fb-root", r#""main":"./main.js","react-native":"./rn.js","exports":{".":{"node":"./exp.js"}}"#);
        package(&app, "fx-fb-sub", r#""main":"./main.js","exports":{".":"./exp.js"}"#);
        package(&app, "fx-fb-null", r#""main":"./main.js","exports":{".":"./exp.js","./private/*":null}"#);
        package(&app, "fx-fb-gone", r#""main":"./main.js","exports":{".":"./gone.js"}"#);
        package(&app, "fx-fb-mixed", r#""main":"./main.js","exports":{".":"./exp.js","import":"./exp.js"}"#);
        package(&app, "fx-fb-hit", r#""main":"./main.js","exports":{".":{"react-native":"./exp.js"}}"#);
        package(&app, "fx-fb-plain", r#""main":"./main.js""#);

        let plain = {
            use oxc_resolver::FileSystem as _;
            rolldown_resolver::Resolver::new(
                rolldown_fs::OsFileSystem::new(false),
                app.clone(),
                rolldown_common::Platform::Neutral,
                &rolldown_common::TsConfig::Auto(false),
                native_resolve_options(Platform::Ios, &app),
            )
        };
        let fallback = ExportsFallback::new(&app, Platform::Ios);
        let origin = app.join("app/index.tsx");
        let ends = |found: &ResolveReturn, suffix: &str| Path::new(found.path.as_str()).ends_with(Path::new("node_modules").join(suffix));

        let cases: [(&str, ImportKind, &str, Option<&str>); 9] = [
            ("fx-fb-root", ImportKind::Import, "PackagePathNotExported", Some("fx-fb-root/rn.js")),
            ("fx-fb-sub/extra", ImportKind::Import, "PackagePathNotExported", Some("fx-fb-sub/extra.native.js")),
            ("fx-fb-null/private/x", ImportKind::Import, "PackagePathNotExported", Some("fx-fb-null/private/x.js")),
            ("fx-fb-gone", ImportKind::Import, "NotFound", Some("fx-fb-gone/main.js")),
            ("fx-fb-mixed", ImportKind::Import, "InvalidPackageConfig", Some("fx-fb-mixed/main.js")),
            ("fx-fb-root", ImportKind::Require, "PackagePathNotExported", Some("fx-fb-root/rn.js")),
            ("fx-fb-absent", ImportKind::Import, "NotFound", None),
            ("fx-fb-plain/nothing", ImportKind::Import, "NotFound", None),
            ("./local", ImportKind::Import, "NotFound", None),
        ];
        let mut mismatches = Vec::new();
        for (specifier, kind, wanted_variant, wanted_file) in cases {
            let error = match plain.resolve(Some(&origin), specifier, kind, false) {
                Ok(found) => {
                    mismatches.push(format!("{specifier} {kind:?}: resolved to {} with exports", found.path));
                    continue;
                }
                Err(error) => error,
            };
            if variant(&error) != wanted_variant {
                mismatches.push(format!("{specifier} {kind:?}: error {error:?}, wanted {wanted_variant}"));
            }
            let got = fallback.resolve(&origin, specifier, kind, &error);
            let matches = match (&got, wanted_file) {
                (Some(found), Some(suffix)) => ends(found, suffix),
                (None, None) => true,
                _ => false,
            };
            if !matches {
                mismatches.push(format!("{specifier} {kind:?}: fallback {:?}, wanted {wanted_file:?}", got.map(|found| found.path)));
            }
        }
        let local = ResolveError::NotFound("./local".into());
        if let Some(found) = fallback.resolve(&origin, "./local", ImportKind::Import, &local) {
            mismatches.push(format!("./local with NotFound: fallback {}", found.path));
        }
        match plain.resolve(Some(&origin), "fx-fb-hit", ImportKind::Import, false) {
            Ok(found) if ends(&found, "fx-fb-hit/exp.js") => {}
            other => mismatches.push(format!("fx-fb-hit: {:?}, wanted exp.js", other.map(|found| found.path))),
        }
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }

    /// Plan nb-nb5, m1 reversal: when the first copy of a package gives no file, also with no `exports`, Metro goes on
    /// to the next `node_modules` copy and resolves it as any copy, with its `exports` first (metro-resolver
    /// src/resolve.js:245-279, 404-407). A copy of `fx-fb-shadow` nested in `fx-fb-lib` has a missing `exports` target;
    /// the app's own copy has `exports` and a main file.
    #[test]
    fn a_first_copy_with_no_file_goes_on_to_the_next_copy_as_metro() {
        let (_dir, app) = project();
        write(&app.join("package.json"), r#"{"name":"tiny"}"#);
        let lib = app.join("node_modules/fx-fb-lib");
        write(&lib.join("package.json"), r#"{"name":"fx-fb-lib","main":"./index.js"}"#);
        write(&lib.join("index.js"), "export {}\n");
        let inner = lib.join("node_modules/fx-fb-shadow");
        let plain = {
            use oxc_resolver::FileSystem as _;
            rolldown_resolver::Resolver::new(
                rolldown_fs::OsFileSystem::new(false),
                app.clone(),
                rolldown_common::Platform::Neutral,
                &rolldown_common::TsConfig::Auto(false),
                native_resolve_options(Platform::Ios, &app),
            )
        };
        let origin = lib.join("index.js");
        // (outer package.json fields, inner has a main file, the wanted file below `app`)
        let cases = [
            // The outer copy resolves with its `exports`, as Metro does: not with its main file.
            (r#""main":"./main.js","exports":{".":"./exp.js"}"#, false, "node_modules/fx-fb-shadow/exp.js"),
            // The outer copy also misses its `exports`: its own fallback gives its main file.
            (r#""main":"./main.js","exports":{".":"./gone.js"}"#, false, "node_modules/fx-fb-shadow/main.js"),
            // The first copy has a file with no `exports`: a farther copy never wins.
            (r#""main":"./main.js","exports":{".":"./exp.js"}"#, true, "node_modules/fx-fb-lib/node_modules/fx-fb-shadow/main.js"),
        ];
        let mut mismatches = Vec::new();
        for (outer, inner_main, wanted) in cases {
            package(&app, "fx-fb-shadow", outer);
            let inner_fields = if inner_main { r#","main":"./main.js""# } else { "" };
            write(&inner.join("package.json"), &format!(r#"{{"name":"fx-fb-shadow","exports":{{".":"./gone.js"}}{inner_fields}}}"#));
            if inner_main {
                write(&inner.join("main.js"), "export const m = 'MARKER_INNER_MAIN'\n");
            }
            let error = match plain.resolve(Some(&origin), "fx-fb-shadow", ImportKind::Import, false) {
                Ok(found) => {
                    mismatches.push(format!("{outer} {inner_main}: the nested copy resolved with exports: {}", found.path));
                    continue;
                }
                Err(error) => error,
            };
            if variant(&error) != "NotFound" {
                mismatches.push(format!("{outer} {inner_main}: error {error:?}, wanted NotFound"));
            }
            let fallback = ExportsFallback::new(&app, Platform::Ios);
            let got = fallback.resolve(&origin, "fx-fb-shadow", ImportKind::Import, &error).map(|found| found.path.to_string());
            if !got.as_deref().is_some_and(|path| Path::new(path) == app.join(wanted)) {
                mismatches.push(format!("{outer} {inner_main}: fallback {got:?}, wanted {wanted}"));
            }
        }
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }
}
