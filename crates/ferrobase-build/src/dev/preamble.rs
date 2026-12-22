//! The parts of React Fast Refresh that dev mode adds (spec 9, "The dev footer and the preamble"; spec 22): the refresh
//! transform of the JSX, the footer at the end of each module of app and package source, and the refresh script, which
//! the dev page runs before the entry (it took the place of the preamble module of the entry: the blocker of Task 30).
use std::path::{Path, PathBuf};

use rolldown::{Either, JsxOptions};

use crate::error::BuildError;
use crate::sources::node_package_root;

/// The statement that the build adds at the end of each module of app and package source: it tells the dev runtime
/// that the `$RefreshReg$` calls that follow belong to this module (spec 11). It follows the last line, so no source
/// position moves.
pub(crate) const FOOTER: &str = "\n;import.meta.hot.ferrobaseEnd();";

/// The JSX options of dev mode: React's development JSX, and the refresh registrations of each component when
/// `fast_refresh` is on (fact F2).
pub(crate) fn jsx_options(fast_refresh: bool) -> JsxOptions {
    JsxOptions {
        runtime: Some("automatic".into()),
        development: Some(true),
        refresh: fast_refresh.then_some(Either::Left(true)),
        ..Default::default()
    }
}

/// `react-refresh/runtime` of the app: from the app's `node_modules`, then from the directory of `react-native`, which
/// depends on it (fact F4). Not through the resolver of the build: the web build aliases `react-native` to
/// `react-native-web`. `None`: no Fast Refresh.
///
/// # Errors
///
/// `BuildError::Io` for a file that cannot be read (an error other than not-found).
pub(crate) fn refresh_runtime(app: &Path) -> Result<Option<PathBuf>, BuildError> {
    let root =
        |from: &Path, name: &str| node_package_root(from, name).map_err(|(path, source)| BuildError::Io { action: "read", path, source });
    if let Some(found) = root(app, "react-refresh")?.map(|package| runtime_file(&package)).transpose()?.flatten() {
        return Ok(Some(found));
    }
    let Some(native) = root(app, "react-native")? else { return Ok(None) };
    Ok(root(&native, "react-refresh")?.map(|package| runtime_file(&package)).transpose()?.flatten())
}

/// The canonical `runtime.js` of the package `package` (the export `./runtime` of `react-refresh`), if it and its
/// development build (which the refresh script holds) are files. A package with no development build is no refresh
/// runtime: the dev build warns `fast_refresh_unavailable` and runs without Fast Refresh (review 30).
pub(crate) fn runtime_file(package: &Path) -> Result<Option<PathBuf>, BuildError> {
    let Some(found) = existing_file(&package.join("runtime.js"))? else { return Ok(None) };
    let development = found.parent().unwrap_or(Path::new("")).join(DEVELOPMENT);
    Ok(existing_file(&development)?.map(|_| found))
}

/// The canonical path of `file`, if it is a file.
fn existing_file(file: &Path) -> Result<Option<PathBuf>, BuildError> {
    match file.canonicalize() {
        Ok(found) if found.is_file() => Ok(Some(found)),
        Ok(_) => Ok(None),
        Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(None),
        Err(source) => Err(BuildError::Io { action: "read", path: file.to_path_buf(), source }),
    }
}

/// The development build of the refresh runtime, which `runtime.js` asks for outside production.
const DEVELOPMENT: &str = "./cjs/react-refresh-runtime.development.js";

/// The refresh script of the dev page (the blocker fix of Task 30, spec 22, as Vite does): a module script that the page
/// runs before the entry, so the refresh runtime is in React's global hook before any chunk, a plain shared chunk too,
/// starts `react-dom`. It holds `runtime` (the `runtime.js` that [`refresh_runtime`] found) and the development build
/// beside it, each as a CommonJS module, puts the runtime into the hook, sets the signature global of the refresh
/// transform, and keeps the runtime in `globalThis.__ferrobase_refresh__`, which the dev runtime takes when it starts
/// (and then sets `$RefreshReg$`, spec 11). It names `globalThis`, not `window`.
///
/// # Errors
///
/// `BuildError::Io` when `runtime` or its development build cannot be read.
pub(crate) fn refresh_script(runtime: &Path) -> Result<String, BuildError> {
    let read = |path: PathBuf| std::fs::read_to_string(&path).map_err(|source| BuildError::Io { action: "read", path, source });
    let wrapper = read(runtime.to_path_buf())?;
    let development = read(runtime.parent().unwrap_or(Path::new("")).join(DEVELOPMENT))?;
    let wanted = serde_json::Value::String(DEVELOPMENT.to_string());
    Ok(format!(
        "// ferrobase dev: React Fast Refresh, before the entry (spec 22).\n\
         const process = {{ env: {{ NODE_ENV: 'development' }} }};\n\
         const development = {{ exports: {{}} }};\n\
         (function (module, exports) {{\n{development}\n}})(development, development.exports);\n\
         const runtime = {{ exports: {{}} }};\n\
         (function (module, exports, require) {{\n{wrapper}\n}})(runtime, runtime.exports, (id) => {{\n\
         \x20   if (id === {wanted}) return development.exports;\n\
         \x20   throw new Error('ferrobase dev: the refresh runtime asks for ' + id);\n\
         }});\n\
         const RefreshRuntime = runtime.exports;\n\
         RefreshRuntime.injectIntoGlobalHook(globalThis);\n\
         globalThis.$RefreshSig$ = RefreshRuntime.createSignatureFunctionForTransform;\n\
         globalThis.__ferrobase_refresh__ = RefreshRuntime;\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a package `name` with a `package.json` and an empty `runtime.js` below `<root>/node_modules`.
    fn package(root: &Path, name: &str) -> PathBuf {
        let dir = root.join("node_modules").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("package.json"), format!("{{\"name\": \"{name}\"}}")).unwrap();
        std::fs::write(dir.join("runtime.js"), "").unwrap();
        std::fs::create_dir_all(dir.join("cjs")).unwrap();
        std::fs::write(dir.join("cjs/react-refresh-runtime.development.js"), "").unwrap();
        dir
    }

    #[test]
    fn the_runtime_is_found_in_the_app_then_beside_react_native() {
        // The app has react-refresh: that one, also when react-native has its own.
        let tree = ferrobase_testlog::private_tempdir();
        let app = tree.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let own = package(&app, "react-refresh");
        let native = package(&app, "react-native");
        package(&native, "react-refresh");
        let found = refresh_runtime(&app).unwrap();
        assert_eq!(found, Some(own.join("runtime.js").canonicalize().unwrap()));

        // The app has none: the one beside react-native.
        let tree = ferrobase_testlog::private_tempdir();
        let app = tree.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let native = package(&app, "react-native");
        let beside = package(&native, "react-refresh");
        let found = refresh_runtime(&app).unwrap();
        assert_eq!(found, Some(beside.join("runtime.js").canonicalize().unwrap()));

        // Neither: no Fast Refresh.
        let tree = ferrobase_testlog::private_tempdir();
        let app = tree.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        package(&app, "react-native");
        assert_eq!(refresh_runtime(&app).unwrap(), None);
        assert_eq!(refresh_runtime(tree.path()).unwrap(), None);
    }

    /// A `react-refresh` package with the layout of the real one: `runtime.js` asks for the development build in `cjs/`.
    fn refresh_package(root: &Path) -> PathBuf {
        let dir = package(root, "react-refresh");
        std::fs::write(
            dir.join("runtime.js"),
            "'use strict';\nif (process.env.NODE_ENV === 'production') {\n  module.exports = require('./cjs/react-refresh-runtime.production.min.js');\n} else {\n  module.exports = require('./cjs/react-refresh-runtime.development.js');\n}\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("cjs")).unwrap();
        std::fs::write(dir.join("cjs/react-refresh-runtime.development.js"), "exports.DEVELOPMENT_MARK = 1;\n").unwrap();
        dir.join("runtime.js")
    }

    /// The blocker of Task 30 (ruling, spec 22): the refresh script holds the runtime and its development build, then
    /// puts the runtime into React's hook, sets the signature global, and keeps the runtime for the dev runtime.
    #[test]
    fn the_refresh_script_has_the_runtime_then_the_three_statements() {
        let tree = ferrobase_testlog::private_tempdir();
        let runtime = refresh_package(tree.path());
        let text = refresh_script(&runtime).unwrap();
        let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("no {needle:?} in:\n{text}"));
        let development = at("exports.DEVELOPMENT_MARK = 1;");
        let wrapper = at("module.exports = require('./cjs/react-refresh-runtime.development.js');");
        let inject = at("RefreshRuntime.injectIntoGlobalHook(globalThis);");
        let signature = at("globalThis.$RefreshSig$ = RefreshRuntime.createSignatureFunctionForTransform;");
        let keep = at("globalThis.__ferrobase_refresh__ = RefreshRuntime;");
        assert!(development < wrapper && wrapper < inject && inject < signature && signature < keep, "{text}");
        // The dev runtime sets `$RefreshReg$` when it takes the runtime (`setRefresh`).
        assert!(!text.contains("$RefreshReg$"), "{text}");
    }

    /// Review 30, item 5: a `react-refresh` with no development build is no refresh runtime, as an app with none (the
    /// dev build then warns `fast_refresh_unavailable` and runs without Fast Refresh); the one beside `react-native`
    /// still counts.
    #[test]
    fn a_refresh_runtime_with_no_development_build_is_no_refresh_runtime() {
        let tree = ferrobase_testlog::private_tempdir();
        let app = tree.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let own = refresh_package(&app);
        std::fs::remove_file(own.parent().unwrap().join("cjs/react-refresh-runtime.development.js")).unwrap();
        assert_eq!(refresh_runtime(&app).unwrap(), None);
        let native = package(&app, "react-native");
        let beside = refresh_package(&native);
        assert_eq!(refresh_runtime(&app).unwrap(), Some(beside.canonicalize().unwrap()));
    }

    #[test]
    fn the_footer_is_one_statement_after_the_last_line() {
        assert_eq!(FOOTER, "\n;import.meta.hot.ferrobaseEnd();");
    }
}
