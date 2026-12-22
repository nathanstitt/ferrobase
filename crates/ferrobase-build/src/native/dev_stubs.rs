//! The virtual modules of the native dev build: the native shell (phase 1 in the prelude, phase 2 a module, spec 9),
//! the native preamble of Fast Refresh (spec 10), and the stub of React Native's `HMRClient` (spec 8).
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::dev::preamble::runtime_file;
use crate::error::BuildError;
use crate::sources::node_package_root;

/// The native shell, phase 1 (spec 9): the text that the prelude of a dev bundle has after its own text. It makes
/// `globalThis.__ferrobase_dev__` from the head line, with nothing of React Native.
pub(crate) const SHELL_HEAD: &str = include_str!("dev_shell_head.js");

/// The native shell, phase 2 (spec 9): the text of the module [`SHELL_ID`]. It connects the dev socket with React
/// Native's parts.
pub(crate) const SHELL: &str = include_str!("dev_shell.js");

/// The id of the native shell, phase 2: a virtual module that the native entry imports after React Native's set-up.
pub(crate) const SHELL_ID: &str = "virtual:ferrobase-dev-native-shell";

/// The resolved id of [`SHELL_ID`].
pub(crate) const SHELL_RESOLVED: &str = "\0virtual:ferrobase-dev-native-shell";

/// The import line of the shell, which `entry_module` puts after React Native's set-up in dev mode.
pub(crate) fn shell_import() -> &'static str {
    "import \"virtual:ferrobase-dev-native-shell\";\n"
}

/// The id of the native preamble and its resolved id.
pub(crate) const NATIVE_PREAMBLE: &str = "virtual:ferrobase-native-preamble";
pub(crate) const NATIVE_PREAMBLE_RESOLVED: &str = "\0virtual:ferrobase-native-preamble";

/// The resolved id of the stub of React Native's HMR client.
pub(crate) const HMR_CLIENT_STUB: &str = "\0ferrobase-hmr-client-stub";

/// The end of the path of React Native's HMR client, which speaks Metro's protocol on `/hot`.
const HMR_CLIENT_FILE: &str = "/react-native/Libraries/Utilities/HMRClient.js";

/// True for a resolved path that is React Native's HMR client (`…/react-native/Libraries/Utilities/HMRClient.js`).
pub(crate) fn is_hmr_client(resolved: &Path) -> bool {
    resolved.to_string_lossy().replace('\\', "/").ends_with(HMR_CLIENT_FILE)
}

/// The text of the stub: a default export with `setup`, `enable`, `disable`, `registerBundle`, `log` and
/// `unstable_notifyFuseboxConsoleEnabled`, each with an empty body. So no client speaks Metro's protocol (decision
/// C1); the native shell has its own socket.
pub(crate) fn hmr_client_stub() -> &'static str {
    "const HMRClient = {\n    setup() {},\n    enable() {},\n    disable() {},\n    registerBundle() {},\n    log() {},\n    \
     unstable_notifyFuseboxConsoleEnabled() {},\n};\nexport default HMRClient;\n"
}

/// The file of React's refresh runtime that `react-refresh/runtime` loads in a development build.
const REFRESH_RUNTIME_FILE: &str = "react-refresh/cjs/react-refresh-runtime.development.js";

/// `react-refresh/runtime` beside `react-native` (the copy that React Native's own set-up loads), or `None`.
///
/// The search starts at the directory of `react-native`, as Node resolves `require('react-refresh/runtime')` of
/// React Native's `setUpReactRefresh`: so the preamble and React Native use one copy, also when the app has another
/// `react-refresh` of its own.
///
/// # Errors
///
/// `BuildError::Io` for a file that cannot be read (an error other than not-found).
pub(crate) fn native_refresh_runtime(app: &Path) -> Result<Option<PathBuf>, BuildError> {
    let root =
        |from: &Path, name: &str| node_package_root(from, name).map_err(|(path, source)| BuildError::Io { action: "read", path, source });
    let Some(native) = root(app, "react-native")? else { return Ok(None) };
    Ok(root(&native, "react-refresh")?.map(|package| runtime_file(&package)).transpose()?.flatten())
}

/// The text of the native preamble: imports the runtime at `runtime`, calls `injectIntoGlobalHook(globalThis)`, keeps
/// the hook that the call made in `globalThis.__ferrobase_refresh_hook` (for the check of fact N4), sets
/// `globalThis.$RefreshSig$`, and keeps the runtime in `globalThis.__ferrobase_refresh__`, as the refresh script of the
/// web does (`crate::dev::preamble`). The dev runtime takes it from there when it first needs it (`takeRefresh`), and
/// then sets `globalThis.$RefreshReg$` (plan correction 4, option (a)). A native host has no HTML for a script before
/// the chunk, so this module of the chunk sets the global, before React Native starts; one copy of `react-refresh`.
pub(crate) fn native_preamble_module(runtime: &Path) -> String {
    let specifier = serde_json::Value::String(runtime.to_string_lossy().into_owned());
    format!(
        "import RefreshRuntime from {specifier};\n\
         RefreshRuntime.injectIntoGlobalHook(globalThis);\n\
         globalThis.__ferrobase_refresh_hook = globalThis.__REACT_DEVTOOLS_GLOBAL_HOOK__;\n\
         globalThis.$RefreshSig$ = RefreshRuntime.createSignatureFunctionForTransform;\n\
         globalThis.__ferrobase_refresh__ = RefreshRuntime;\n"
    )
}

/// The import line of the preamble, which `entry_module` and `start_plain_for_tests` put first: the preamble must run
/// before React Native's renderer starts (spec 10).
pub(crate) fn preamble_import() -> &'static str {
    "import \"virtual:ferrobase-native-preamble\";\n"
}

/// The modules of the engine's graph whose file is `react-refresh/cjs/react-refresh-runtime.development.js`, in order.
pub(crate) fn refresh_copy_files(module_files: &BTreeSet<PathBuf>) -> Vec<&PathBuf> {
    module_files.iter().filter(|file| file.to_string_lossy().replace('\\', "/").ends_with(REFRESH_RUNTIME_FILE)).collect()
}

/// The number of copies of React's refresh runtime in the graph ([`refresh_copy_files`]).
pub(crate) fn refresh_copies(module_files: &BTreeSet<PathBuf>) -> usize {
    refresh_copy_files(module_files).len()
}

/// The warning of two or more copies of the refresh runtime in the bundle: React Native's set-up loads one, the preamble
/// keeps that one, and a second copy would have its own components, so no update could refresh them. Each file is named
/// relative to `app`, or from its `node_modules` when it is outside the app (no absolute path in a message).
pub(crate) fn two_copies_warning(app: &Path, copies: &[&PathBuf]) -> String {
    let shown: Vec<String> = copies
        .iter()
        .map(|file| {
            let text = file.to_string_lossy().replace('\\', "/");
            let relative = file.strip_prefix(app).map(|rest| rest.to_string_lossy().replace('\\', "/")).ok();
            let from_modules = text.find("node_modules/").map(|at| text[at..].to_string());
            relative.or(from_modules).unwrap_or(text)
        })
        .collect();
    format!("the bundle has two copies of react-refresh ({}), so each JavaScript change reloads the app", shown.join(", "))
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
        // 5d (review 30): a refresh runtime needs its development build too.
        std::fs::create_dir_all(dir.join("cjs")).unwrap();
        std::fs::write(dir.join("cjs/react-refresh-runtime.development.js"), "").unwrap();
        dir
    }

    #[test]
    fn the_native_runtime_is_the_copy_beside_react_native() {
        // The app has its own react-refresh, and react-native has another: React Native's copy.
        let tree = ferrobase_testlog::private_tempdir();
        let app = tree.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        package(&app, "react-refresh");
        let native = package(&app, "react-native");
        let beside = package(&native, "react-refresh");
        assert_eq!(native_refresh_runtime(&app).unwrap(), Some(beside.join("runtime.js").canonicalize().unwrap()));

        // A hoisted copy: react-native finds the app's.
        let tree = ferrobase_testlog::private_tempdir();
        let app = tree.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let own = package(&app, "react-refresh");
        package(&app, "react-native");
        assert_eq!(native_refresh_runtime(&app).unwrap(), Some(own.join("runtime.js").canonicalize().unwrap()));

        // No react-native: none.
        let tree = ferrobase_testlog::private_tempdir();
        package(tree.path(), "react-refresh");
        assert_eq!(native_refresh_runtime(tree.path()).unwrap(), None);
    }

    #[test]
    fn the_native_preamble_keeps_the_hook_after_the_inject_call() {
        let text = native_preamble_module(Path::new("/m/node_modules/react-refresh/runtime.js"));
        let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("no {needle:?} in:\n{text}"));
        let import = at("import RefreshRuntime from \"/m/node_modules/react-refresh/runtime.js\";");
        let inject = at("RefreshRuntime.injectIntoGlobalHook(globalThis);");
        let kept = at("globalThis.__ferrobase_refresh_hook = globalThis.__REACT_DEVTOOLS_GLOBAL_HOOK__;");
        let signature = at("globalThis.$RefreshSig$ = RefreshRuntime.createSignatureFunctionForTransform;");
        // Correction 4, option (a): the dev runtime takes the refresh runtime from this global when it first needs it.
        let set = at("globalThis.__ferrobase_refresh__ = RefreshRuntime;");
        assert!(import < inject && inject < kept && kept < signature && signature < set, "{text}");
        assert!(!text.contains("setRefresh"), "{text}");
        assert_eq!(preamble_import(), format!("import \"{NATIVE_PREAMBLE}\";\n"));
        assert_eq!(NATIVE_PREAMBLE_RESOLVED, format!("\0{NATIVE_PREAMBLE}"));
    }

    #[test]
    fn only_the_hmr_client_of_react_native_is_stubbed() {
        assert!(is_hmr_client(Path::new("/a/node_modules/react-native/Libraries/Utilities/HMRClient.js")));
        assert!(is_hmr_client(Path::new(
            "/a/node_modules/.pnpm/react-native@0.88.0/node_modules/react-native/Libraries/Utilities/HMRClient.js"
        )));
        for other in [
            "/a/node_modules/react-native/Libraries/Utilities/HMRClientProdShim.js",
            "/a/node_modules/other/Libraries/Utilities/HMRClient.js",
            "/a/app/react-native/Libraries/Utilities/HMRClient.ts",
        ] {
            assert!(!is_hmr_client(Path::new(other)), "{other}");
        }
        assert!(HMR_CLIENT_STUB.starts_with('\0'));
        let stub = hmr_client_stub();
        for name in ["setup", "enable", "disable", "registerBundle", "log", "unstable_notifyFuseboxConsoleEnabled"] {
            assert!(stub.contains(&format!("    {name}() {{}},\n")), "{name}: {stub}");
        }
        assert!(stub.contains("export default HMRClient;"), "{stub}");
    }

    #[test]
    fn the_copies_of_the_refresh_runtime_are_counted_by_file() {
        let files: BTreeSet<PathBuf> = [
            "/a/node_modules/react-refresh/cjs/react-refresh-runtime.development.js",
            "/a/node_modules/react-native/node_modules/react-refresh/cjs/react-refresh-runtime.development.js",
            "/a/node_modules/react-refresh/cjs/react-refresh-runtime.production.js",
            "/a/node_modules/react-refresh/runtime.js",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(refresh_copies(&files), 2);
        assert_eq!(refresh_copies(&BTreeSet::new()), 0);
    }
}
