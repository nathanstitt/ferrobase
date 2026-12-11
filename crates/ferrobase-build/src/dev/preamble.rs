//! The parts of React Fast Refresh that the dev build adds (spec 9, "The dev footer and the preamble"): the refresh
//! transform of the JSX, the footer at the end of each module of app and package source, and the preamble, a virtual
//! module that is the first import of the entry.
use std::path::{Path, PathBuf};

use rolldown::{Either, JsxOptions};

use crate::error::BuildError;
use crate::sources::node_package_root;

/// The id of the preamble module, and its resolved id.
pub(crate) const PREAMBLE: &str = "virtual:ferrobase-preamble";
pub(crate) const PREAMBLE_RESOLVED: &str = "\0virtual:ferrobase-preamble";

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

/// The canonical `runtime.js` of the package `package` (the export `./runtime` of `react-refresh`), if it is a file.
pub(crate) fn runtime_file(package: &Path) -> Result<Option<PathBuf>, BuildError> {
    let file = package.join("runtime.js");
    match file.canonicalize() {
        Ok(found) if found.is_file() => Ok(Some(found)),
        Ok(_) => Ok(None),
        Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(None),
        Err(source) => Err(BuildError::Io { action: "read", path: file, source }),
    }
}

/// The text of the preamble: it imports the refresh runtime at `runtime`, puts it into React's global hook before
/// `react-dom` starts (fact U2), sets the signature global of the refresh transform, and gives the runtime to the dev
/// runtime, which sets `$RefreshReg$` (spec 11). It names `globalThis`, not `window`: the same text runs in a page and
/// in a runtime with no `window` (part 5e).
pub(crate) fn preamble_module(runtime: &Path) -> String {
    let specifier = serde_json::Value::String(runtime.to_string_lossy().into_owned());
    format!(
        "import RefreshRuntime from {specifier};\n\
         RefreshRuntime.injectIntoGlobalHook(globalThis);\n\
         globalThis.$RefreshSig$ = RefreshRuntime.createSignatureFunctionForTransform;\n\
         globalThis.__rolldown_runtime__.setRefresh(RefreshRuntime);\n"
    )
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
        dir
    }

    #[test]
    fn the_runtime_is_found_in_the_app_then_beside_react_native() {
        // The app has react-refresh: that one, also when react-native has its own.
        let tree = tempfile::tempdir().unwrap();
        let app = tree.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let own = package(&app, "react-refresh");
        let native = package(&app, "react-native");
        package(&native, "react-refresh");
        let found = refresh_runtime(&app).unwrap();
        assert_eq!(found, Some(own.join("runtime.js").canonicalize().unwrap()));

        // The app has none: the one beside react-native.
        let tree = tempfile::tempdir().unwrap();
        let app = tree.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let native = package(&app, "react-native");
        let beside = package(&native, "react-refresh");
        let found = refresh_runtime(&app).unwrap();
        assert_eq!(found, Some(beside.join("runtime.js").canonicalize().unwrap()));

        // Neither: no Fast Refresh.
        let tree = tempfile::tempdir().unwrap();
        let app = tree.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        package(&app, "react-native");
        assert_eq!(refresh_runtime(&app).unwrap(), None);
        assert_eq!(refresh_runtime(tree.path()).unwrap(), None);
    }

    #[test]
    fn the_preamble_has_the_four_statements_in_order() {
        let text = preamble_module(Path::new("/m/node_modules/react-refresh/runtime.js"));
        let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("no {needle:?} in:\n{text}"));
        let import = at("import RefreshRuntime from \"/m/node_modules/react-refresh/runtime.js\";");
        let inject = at("RefreshRuntime.injectIntoGlobalHook(globalThis);");
        let signature = at("globalThis.$RefreshSig$ = RefreshRuntime.createSignatureFunctionForTransform;");
        let set = at("globalThis.__rolldown_runtime__.setRefresh(RefreshRuntime);");
        assert!(import < inject && inject < signature && signature < set, "{text}");
        // The mark of the spike test of fact U2 is gone (Task 27), and the preamble sets no global of its own.
        assert!(!text.contains("__hookInjected"), "{text}");
        assert!(!text.contains("$RefreshReg$"), "the runtime sets $RefreshReg$ in setRefresh:\n{text}");
        assert_eq!(text.lines().count(), 4, "{text}");
    }

    #[test]
    fn a_path_with_a_quote_is_a_json_string() {
        let text = preamble_module(Path::new("/a \"b\"\\c/runtime.js"));
        let first = text.lines().next().unwrap();
        assert_eq!(first, r#"import RefreshRuntime from "/a \"b\"\\c/runtime.js";"#);
    }

    #[test]
    fn the_footer_is_one_statement_after_the_last_line() {
        assert_eq!(FOOTER, "\n;import.meta.hot.ferrobaseEnd();");
        assert_eq!(PREAMBLE_RESOLVED, format!("\0{PREAMBLE}"));
    }
}
