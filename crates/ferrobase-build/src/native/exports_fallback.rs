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
/// inside the package that it found. When the target there is a directory with a `package.json` that gives no file,
/// `resolvePackageEntryPoint` throws (src/resolve.js:752-757) and the resolve ends with an error. When the target gives
/// no file in another way (a missing subpath file), `resolveModuleFromTargetPath` gives `null` (:404-407) and the
/// hierarchical lookup goes on to the next `node_modules` directory (:245-279), where the next copy of the package
/// resolves as any copy: with its `exports` first, then with its own fallback.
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
    /// copy must be inside it. When it has none, the error stays if the target is a directory with a `package.json`
    /// (always so for the package root: [`ends_the_lookup`]). Else each farther copy on the lookup path is tried in
    /// order, as Metro does: with its `exports`, then with its own fallback; its file must be inside it, and the same
    /// stop rule applies to it. Not as Metro: a farther copy with a nested `package.json` on the subpath is read with
    /// its root `exports`, where Metro reads the nested file (gap NB-7). A farther copy is resolved from the `node_modules` directory of the lookup path that
    /// holds it, so a copy that is a link to a directory outside every `node_modules` (pnpm `link:`) resolves too.
    ///
    /// The warning is judged as Metro gives it: for the first copy (where its `exports` failed), and for each farther
    /// copy whose `exports` failed too ([`metro_warns`] on each).
    pub(crate) fn resolve(&self, origin: &Path, specifier: &str, kind: ImportKind, error: &ResolveError) -> Option<Fallback> {
        let name = crate::sources::package_name(specifier)?;
        let subpath = specifier.strip_prefix(name)?.trim_start_matches('/');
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
                let dir = self.package_copies(origin, name).into_iter().next()?.dir;
                if !has_exports(&dir) {
                    return None;
                }
                dir
            }
        };
        let mut warns = metro_warns(&package, subpath);
        if let Some(found) = inside(&package, self.resolver.resolve(Some(origin), specifier, kind, false)) {
            return Some(Fallback { found, warns });
        }
        if ends_the_lookup(&package, subpath) {
            return None;
        }
        let copies = self.package_copies(origin, name);
        let start = copies.iter().position(|copy| copy.dir == package)?;
        for PackageCopy { modules, dir: copy } in &copies[start + 1..] {
            // The `node_modules` directory of the lookup path as the importer: the lookup starts at its parent, so this
            // copy is the first candidate (Metro's next `nodeModulesPath`), also when its real path is outside every
            // `node_modules` (a link).
            let modules = modules.as_path();
            let found = match self.with_exports.resolve(Some(modules), specifier, kind, false) {
                Ok(found) => inside(copy, Ok(found)),
                Err(error) if exports_error_package(&error).is_some() || matches!(error, ResolveError::NotFound(_)) => {
                    // A `NotFound` is an `exports` miss only when the copy has `exports`.
                    let missed = exports_error_package(&error).is_some() || has_exports(copy);
                    warns |= missed && metro_warns(copy, subpath);
                    inside(copy, self.resolver.resolve(Some(modules), specifier, kind, false))
                }
                Err(_) => None,
            };
            if let Some(found) = found {
                return Some(Fallback { found, warns });
            }
            if ends_the_lookup(copy, subpath) {
                return None;
            }
        }
        None
    }

    /// Each `node_modules/<name>` directory with a `package.json` on the lookup path of a bare import from `origin`,
    /// nearest first, each real directory once: each directory from the real directory of `origin` up, then the app's
    /// own `node_modules`, in the order of the `modules` of [`native_resolve_options`].
    fn package_copies(&self, origin: &Path, name: &str) -> Vec<PackageCopy> {
        let Some(dir) = origin.parent().and_then(|dir| dir.canonicalize().ok()) else { return Vec::new() };
        let mut copies: Vec<PackageCopy> = Vec::new();
        let candidates = dir.ancestors().map(|dir| dir.join("node_modules")).chain(std::iter::once(self.app.join("node_modules")));
        for modules in candidates {
            let candidate = modules.join(name);
            if !candidate.join("package.json").is_file() {
                continue;
            }
            if let Ok(copy) = candidate.canonicalize()
                && !copies.iter().any(|known| known.dir == copy)
            {
                copies.push(PackageCopy { modules, dir: copy });
            }
        }
        copies
    }
}

/// The file of Metro's fallback for a bare import, and whether Metro warns for it.
pub(crate) struct Fallback {
    pub(crate) found: ResolveReturn,
    /// Whether the import gets an `exports_fallback` warning.
    pub(crate) warns: bool,
}

/// A copy of a package on the lookup path of a bare import.
struct PackageCopy {
    /// The `node_modules` directory of the lookup path that holds the copy, as the lookup names it (not canonical).
    modules: PathBuf,
    /// The real directory of the copy: its identity, and the directory that a file of the copy must be inside.
    dir: PathBuf,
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

/// Whether Metro stops with an error, and tries no farther copy, when the target `subpath` of the copy `package` gave
/// no file: the target is a directory with a `package.json` whose main fields and `index` give no file, and
/// `resolvePackageEntryPoint` throws `InvalidPackageError` (metro-resolver src/resolve.js:729-758). That is always so
/// for the package root. A missing target gives a `failedFor` instead (:721-728), and the lookup goes on.
fn ends_the_lookup(package: &Path, subpath: &str) -> bool {
    package.join(subpath).join("package.json").is_file()
}

/// The resolved file when it is inside the copy `package` (canonical).
fn inside(package: &Path, found: Result<ResolveReturn, ResolveError>) -> Option<ResolveReturn> {
    let found = found.ok()?;
    let file = Path::new(found.path.as_str()).canonicalize().ok()?;
    crate::sources::in_package_source(package, &file).then_some(found)
}

/// Whether the root `package.json` of the copy `dir` (canonical) has `exports`, read with the guards of a read in a
/// resolve hook (no link, no FIFO, a size cap), with the copy as the only root. `"exports": null` is no `exports`, as
/// in Node. A file that cannot be read or parsed has none.
fn has_exports(dir: &Path) -> bool {
    let Some(text) = crate::resolve::read_package_json(&dir.join("package.json"), std::slice::from_ref(&dir.to_path_buf())) else {
        return false;
    };
    ferrobase_json::from_str::<serde_json::Value>(&text).is_ok_and(|json| json.get("exports").is_some_and(|exports| !exports.is_null()))
}

/// Whether Metro warns when the `exports` of the copy `package` (canonical) give no file for `subpath`. With Expo's
/// `unstable_resolveExportsFromPackageRoot: false` Metro reads `exports` only from the closest `package.json` at or
/// above the target path (metro-resolver src/resolve.js:349-406, 617-619). A `package.json` in a directory between the
/// package root (not included) and the directory of the subpath (included) is that file; it has no `exports` that
/// oxc read, so Metro resolved the path in that copy with no `exports` and gave no warning (R5b of plan nb-nb5).
///
/// One case is not judged as Metro judges it; it changes only the warning, not the file: a nested `package.json` that
/// has `exports` also gives no warning here (Metro would apply those `exports`, and warn when they miss).
fn metro_warns(package: &Path, subpath: &str) -> bool {
    let mut dir = package.to_path_buf();
    for part in Path::new(subpath).components() {
        let std::path::Component::Normal(part) = part else { return true };
        dir.push(part);
        if dir.join("package.json").is_file() {
            return false;
        }
    }
    true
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
            let got = fallback.resolve(&origin, specifier, kind, &error).map(|fallback| fallback.found);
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
        if let Some(fallback) = fallback.resolve(&origin, "./local", ImportKind::Import, &local) {
            mismatches.push(format!("./local with NotFound: fallback {}", fallback.found.path));
        }
        match plain.resolve(Some(&origin), "fx-fb-hit", ImportKind::Import, false) {
            Ok(found) if ends(&found, "fx-fb-hit/exp.js") => {}
            other => mismatches.push(format!("fx-fb-hit: {:?}, wanted exp.js", other.map(|found| found.path))),
        }
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }

    /// Plan nb-nb5, m1 reversal: a copy of `fx-fb-shadow` nested in `fx-fb-lib` has `exports` that miss and gives no
    /// file with no `exports`. oxc gives `NotFound` for the root cases here and `PackagePathNotExported`, a named
    /// error, for the subpath cases (also for the missing target of `./extra`). For the package root, or a target directory with a `package.json`, Metro
    /// throws (metro-resolver src/resolve.js:752-757): the error stays. For a missing subpath file, Metro goes on to the
    /// app's copy and resolves it as any copy, with its `exports` first (:245-279, 404-407). A file in the first copy
    /// always wins.
    #[test]
    fn a_first_copy_with_no_file_goes_on_to_the_next_copy_only_as_metro() {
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
        let outer_exports = r#""main":"./main.js","exports":{".":"./exp.js","./extra":"./exp.js"}"#;
        let inner_dir = "node_modules/fx-fb-lib/node_modules/fx-fb-shadow";
        // (specifier, inner package.json fields, inner files, outer package.json fields, the oxc error, the wanted file
        // below `app`, or none: the error stays)
        type Case<'a> = (&'a str, &'a str, &'a [&'a str], &'a str, &'a str, Option<String>);
        let cases: [Case; 8] = [
            // The package root: Metro throws in the first copy, also when the outer copy has a file.
            ("fx-fb-shadow", r#""exports":{".":"./gone.js"}"#, &[], outer_exports, "NotFound", None),
            ("fx-fb-shadow", r#""exports":{".":{"node":"./exp.js"}}"#, &[], outer_exports, "NotFound", None),
            // The package root with a main file in the first copy: that file.
            (
                "fx-fb-shadow",
                r#""main":"./main.js","exports":{".":"./gone.js"}"#,
                &["main.js"],
                outer_exports,
                "NotFound",
                Some(format!("{inner_dir}/main.js")),
            ),
            // A subpath file missing in the first copy: the outer copy with its `exports`, not its plain file.
            (
                "fx-fb-shadow/extra",
                r#""exports":{"./extra":"./gone.js"}"#,
                &[],
                outer_exports,
                "PackagePathNotExported",
                Some("node_modules/fx-fb-shadow/exp.js".into()),
            ),
            // The same with an outer copy with no `exports`: its file by the native extensions.
            (
                "fx-fb-shadow/extra",
                r#""exports":{"./extra":"./gone.js"}"#,
                &[],
                r#""main":"./main.js""#,
                "PackagePathNotExported",
                Some("node_modules/fx-fb-shadow/extra.native.js".into()),
            ),
            // A subpath that the first copy does not list goes on in the same way.
            (
                "fx-fb-shadow/extra",
                r#""exports":{".":"./exp.js"}"#,
                &[],
                outer_exports,
                "PackagePathNotExported",
                Some("node_modules/fx-fb-shadow/exp.js".into()),
            ),
            // The first copy has the subpath file: that file.
            (
                "fx-fb-shadow/extra",
                r#""exports":{"./extra":"./gone.js"}"#,
                &["extra.js"],
                outer_exports,
                "PackagePathNotExported",
                Some(format!("{inner_dir}/extra.js")),
            ),
            // The subpath is a directory with a `package.json` and no file in the first copy: Metro throws.
            (
                "fx-fb-shadow/extra",
                r#""exports":{"./extra":"./gone.js"}"#,
                &["extra/package.json"],
                outer_exports,
                "PackagePathNotExported",
                None,
            ),
        ];
        let mut mismatches = Vec::new();
        for (specifier, inner_fields, inner_files, outer, wanted_variant, wanted) in cases {
            let case = format!("{specifier} {inner_fields} {inner_files:?} {outer}");
            let outer_dir = app.join("node_modules/fx-fb-shadow");
            for dir in [&inner, &outer_dir] {
                if dir.exists() {
                    std::fs::remove_dir_all(dir).unwrap();
                }
            }
            package(&app, "fx-fb-shadow", outer);
            write(&inner.join("package.json"), &format!(r#"{{"name":"fx-fb-shadow",{inner_fields}}}"#));
            for file in inner_files {
                let text = if file.ends_with(".json") { "{}\n" } else { "export const m = 'MARKER_INNER'\n" };
                write(&inner.join(file), text);
            }
            let error = match plain.resolve(Some(&origin), specifier, ImportKind::Import, false) {
                Ok(found) => {
                    mismatches.push(format!("{case}: the nested copy resolved with exports: {}", found.path));
                    continue;
                }
                Err(error) => error,
            };
            if variant(&error) != wanted_variant {
                mismatches.push(format!("{case}: error {error:?}, wanted {wanted_variant}"));
            }
            let fallback = ExportsFallback::new(&app, Platform::Ios);
            let got = fallback.resolve(&origin, specifier, ImportKind::Import, &error).map(|fallback| fallback.found.path.to_string());
            let matches = match (&got, &wanted) {
                (Some(path), Some(wanted)) => Path::new(path) == app.join(wanted),
                (None, None) => true,
                _ => false,
            };
            if !matches {
                mismatches.push(format!("{case}: fallback {got:?}, wanted {wanted:?}"));
            }
        }
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }

    /// Plan nb-nb5, review m1: farther copies on the lookup path of `fx-fb-deep`, which is nested in `fx-fb-lib`. Its
    /// own copy of `fx-fb-shadow` has a missing `exports` target for `./extra` and no file. Metro walks the importer's
    /// `node_modules` directories (metro-resolver src/resolve.js:245-279), so a copy that is a link to a directory
    /// outside every `node_modules` (pnpm `link:`) resolves (probe c12), and a linked copy with no file does not end the
    /// walk. A middle copy whose `extra` is a directory with a `package.json` and no file throws (:752-757, probe c13).
    #[test]
    fn farther_copies_resolve_from_the_lookup_path_and_keep_the_stop_rule() {
        let (_dir, app) = project();
        write(&app.join("package.json"), r#"{"name":"tiny"}"#);
        let lib = app.join("node_modules/fx-fb-lib");
        write(&lib.join("package.json"), r#"{"name":"fx-fb-lib","main":"./index.js"}"#);
        let deep = lib.join("node_modules/fx-fb-deep");
        write(&deep.join("package.json"), r#"{"name":"fx-fb-deep","main":"./index.js"}"#);
        write(&deep.join("index.js"), "export {}\n");
        let origin = deep.join("index.js");
        let first = deep.join("node_modules/fx-fb-shadow");
        write(&first.join("package.json"), r#"{"name":"fx-fb-shadow","exports":{"./extra":"./gone.js"}}"#);
        let middle = lib.join("node_modules/fx-fb-shadow");
        let outer = app.join("node_modules/fx-fb-shadow");
        let linked = app.join("linked/fx-fb-shadow");
        let linked_middle = app.join("linked/fx-fb-shadow-middle");
        let outer_exports = r#""main":"./main.js","exports":{"./extra":"./exp.js"}"#;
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
        let error = match plain.resolve(Some(&origin), "fx-fb-shadow/extra", ImportKind::Import, false) {
            Ok(found) => panic!("the first copy resolved with exports: {}", found.path),
            Err(error) => error,
        };
        let reset = || {
            for dir in [&middle, &outer, &linked, &linked_middle] {
                if dir.symlink_metadata().is_ok_and(|meta| meta.file_type().is_symlink()) {
                    std::fs::remove_file(dir).unwrap();
                } else if dir.exists() {
                    std::fs::remove_dir_all(dir).unwrap();
                }
            }
        };
        let link = |target: &Path, at: &Path| {
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(target, at).unwrap();
        };
        // A copy of `fx-fb-shadow` at `dir` with `fields` and the marker files.
        let copy = |dir: &Path, fields: &str| {
            write(&dir.join("package.json"), &format!(r#"{{"name":"fx-fb-shadow",{fields}}}"#));
            for (file, suffix) in [("main.js", "MAIN"), ("exp.js", "EXP")] {
                write(&dir.join(file), &format!("export const m = 'MARKER_{suffix}'\n"));
            }
        };
        let mut mismatches = Vec::new();
        let mut check = |case: &str, wanted: Option<PathBuf>| {
            let fallback = ExportsFallback::new(&app, Platform::Ios);
            let got = fallback
                .resolve(&origin, "fx-fb-shadow/extra", ImportKind::Import, &error)
                .and_then(|fallback| Path::new(fallback.found.path.as_str()).canonicalize().ok());
            if got != wanted {
                mismatches.push(format!("{case}: fallback {got:?}, wanted {wanted:?}"));
            }
        };

        reset();
        copy(&linked, outer_exports);
        link(&linked, &outer);
        check("the outer copy is a link out of node_modules", Some(linked.join("exp.js")));

        reset();
        copy(&linked_middle, r#""exports":{"./extra":"./gone.js"}"#);
        link(&linked_middle, &middle);
        copy(&outer, outer_exports);
        check("a linked middle copy with no file", Some(outer.join("exp.js")));

        reset();
        copy(&middle, r#""exports":{"./extra":"./gone.js"}"#);
        write(&middle.join("extra/package.json"), "{}\n");
        copy(&outer, outer_exports);
        check("the middle copy's extra has a package.json and no file", None);

        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }
}
