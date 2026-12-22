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
/// Rolldown also adds `import` for an `import` statement and keeps `require` on, so both are on for it.
/// Metro turns on only one of `import` and `require`, by the kind of the import. A package that lists
/// `require` before `import` thus gets its `require` file here where Metro gives the `import` file.
pub(crate) const CONDITIONS: &[&str] = &["react-native", "require"];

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
}
