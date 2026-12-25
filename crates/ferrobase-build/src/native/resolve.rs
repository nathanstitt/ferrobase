//! Module resolution of the native build: Metro's rules for React Native (the platform extensions, the
//! `react-native` condition and field), as One's native build sets them.
use std::path::Path;

use rolldown::ResolveOptions;

use super::Platform;

/// The extensions, in Metro's order: for each of `.<platform>`, `.native` and no prefix, the source
/// extensions `.tsx`, `.ts`, `.jsx` and `.js`; then `.mjs`, `.cjs` and `.json`. No `.web` file is in it.
pub(crate) fn extensions(platform: Platform) -> Vec<String> {
    let mut out = Vec::new();
    for prefix in [format!(".{}", platform.as_str()), ".native".to_string(), String::new()] {
        for ext in [".tsx", ".ts", ".jsx", ".js"] {
            out.push(format!("{prefix}{ext}"));
        }
    }
    out.extend([".mjs", ".cjs", ".json"].map(String::from));
    out
}

/// Metro's conditions on native. With `import` or `browser` here, a package that lists those keys
/// before `react-native` (uniwind does) would resolve to its web build.
///
/// Metro on iOS and Android turns on `default`, one of `import` and `require` by the kind of the import, and
/// `react-native` (metro-resolver 0.88.1 `src/utils/matchSubpathFromExportsLike.js:17-24`;
/// `@react-native/metro-config` 0.88.1 `dist/index.js:49`; Expo's `unstable_conditionsByPlatform` gives
/// `react-native` for ios and android, `ExpoMetroConfig.js:306-322`). Rolldown adds `default`, and `import` for
/// an `import`, an `export … from`, an `import()` or a hot accept, or `require` for a `require()`
/// (`rolldown_resolver` 1.3.2 `resolver_config.rs:27-48`), so this list has only `react-native`.
///
/// Unlike Metro, a package whose `exports` match none of these conditions is an error of the build, not a fall
/// back to the main fields.
pub(crate) const CONDITIONS: &[&str] = &["react-native"];

/// Metro's main fields on native: `@react-native/metro-config` 0.88.1 (`dist/index.js:47`) and
/// `@expo/metro-config` (`ExpoMetroConfig.js:324-328`) set `react-native`, `browser`, `main`. There is no
/// `module`: a package with no `exports` and only `module` resolves its `index` file, as under Metro.
pub(crate) const MAIN_FIELDS: &[&str] = &["react-native", "browser", "main"];

/// The resolve options of a native build of `platform` for the app at `app`. The `react-native` and
/// `browser` fields of a package's `package.json` also map its files, `react-native` first.
///
/// A bare import is looked up in the `node_modules` directories from the importer's real path up, and then
/// in the app's own `node_modules` (Metro's `nodeModulesPaths` of a workspace). The second place changes
/// only an import that the first does not find: that of a package that `node_modules` links from a
/// directory out of the app (pnpm's `link:`), such as `react-native` of `@ferrobase/client/updates`.
pub(crate) fn native_resolve_options(platform: Platform, app: &Path) -> ResolveOptions {
    ResolveOptions {
        extensions: Some(extensions(platform)),
        condition_names: Some(CONDITIONS.iter().map(ToString::to_string).collect()),
        main_fields: Some(MAIN_FIELDS.iter().map(ToString::to_string).collect()),
        alias_fields: Some(vec![vec!["react-native".to_string()], vec!["browser".to_string()]]),
        modules: Some(vec!["node_modules".to_string(), app.join("node_modules").to_string_lossy().into_owned()]),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_platform_comes_first_then_native_then_plain() {
        let ios = extensions(Platform::Ios);
        assert_eq!(&ios[..5], [".ios.tsx", ".ios.ts", ".ios.jsx", ".ios.js", ".native.tsx"]);
        assert_eq!(&ios[ios.len() - 3..], [".mjs", ".cjs", ".json"]);
        assert_eq!(ios.len(), 15);
        let android = extensions(Platform::Android);
        assert_eq!(android[0], ".android.tsx");
        assert!(!android.iter().chain(&ios).any(|e| e.contains("web")));
    }

    #[test]
    fn the_main_fields_are_metros() {
        assert_eq!(MAIN_FIELDS, ["react-native", "browser", "main"]);
    }

    /// Metro turns on `import` for an ES import and `require` for a `require()`, never both: a package that lists
    /// `require` before `import` gives its `import` file to an `import`, an `import()` and a hot accept.
    #[test]
    fn the_conditions_follow_the_kind_of_import_as_metro() {
        use oxc_resolver::FileSystem as _;
        use rolldown_common::ImportKind;
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap();
        let put = |path: &str, text: &str| {
            let file = app.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        put("package.json", r#"{"name":"tiny"}"#);
        put("app/index.tsx", "export default 1\n");
        put(
            "node_modules/fx-kind/package.json",
            r#"{"name":"fx-kind","exports":{".":{"require":"./req.cjs","import":"./imp.js","default":"./def.js"}}}"#,
        );
        put("node_modules/fx-kind/imp.js", "export const m = 'MARKER_FXKIND_IMP'\n");
        put("node_modules/fx-kind/req.cjs", "exports.m = 'MARKER_FXKIND_REQ'\n");
        put("node_modules/fx-kind/def.js", "export const m = 'MARKER_FXKIND_DEF'\n");
        let resolver = rolldown_resolver::Resolver::new(
            rolldown_fs::OsFileSystem::new(false),
            app.clone(),
            rolldown_common::Platform::Neutral,
            &rolldown_common::TsConfig::Auto(false),
            native_resolve_options(Platform::Ios, &app),
        );
        let importer = app.join("app/index.tsx");
        let package = app.join("node_modules/fx-kind");
        let found: Vec<_> = [ImportKind::Import, ImportKind::DynamicImport, ImportKind::HotAccept, ImportKind::Require]
            .into_iter()
            .map(|kind| {
                let path = resolver.resolve(Some(&importer), "fx-kind", kind, false).unwrap().path;
                (kind, Path::new(path.as_str()).strip_prefix(&package).unwrap().to_string_lossy().into_owned())
            })
            .collect();
        let want = [
            (ImportKind::Import, "imp.js".to_string()),
            (ImportKind::DynamicImport, "imp.js".to_string()),
            (ImportKind::HotAccept, "imp.js".to_string()),
            (ImportKind::Require, "req.cjs".to_string()),
        ];
        assert_eq!(found, want);
    }
}
