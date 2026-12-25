//! The rules for the npm packages of the server bundle (spec 5.3): Node built-ins, the five checks for a native
//! addon, and the warning for an install script.
//!
//! "A package of the server bundle" is an npm package of which one module or more is in the bundle. The build
//! reads its `package.json` and its directory, without its own `node_modules`.
use std::path::{Path, PathBuf};

use crate::{
    diagnostic::Diagnostic,
    error::{BuildError, io},
    sources::{display, linked_package_label, own_package_root},
};

/// The bare names of Node 22's built-in modules: `require('node:module').builtinModules`, written out. The modules
/// that exist only with the prefix (`node:sea`, `node:sqlite`, `node:test`, `node:test/reporters`) have no bare
/// form: a specifier that starts with `node:` is always a built-in (`is_node_builtin`).
pub(crate) const NODE_BUILTINS: &[&str] = &[
    "_http_agent",
    "_http_client",
    "_http_common",
    "_http_incoming",
    "_http_outgoing",
    "_http_server",
    "_stream_duplex",
    "_stream_passthrough",
    "_stream_readable",
    "_stream_transform",
    "_stream_wrap",
    "_stream_writable",
    "_tls_common",
    "_tls_wrap",
    "assert",
    "assert/strict",
    "async_hooks",
    "buffer",
    "child_process",
    "cluster",
    "console",
    "constants",
    "crypto",
    "dgram",
    "diagnostics_channel",
    "dns",
    "dns/promises",
    "domain",
    "events",
    "fs",
    "fs/promises",
    "http",
    "http2",
    "https",
    "inspector",
    "inspector/promises",
    "module",
    "net",
    "os",
    "path",
    "path/posix",
    "path/win32",
    "perf_hooks",
    "process",
    "punycode",
    "querystring",
    "readline",
    "readline/promises",
    "repl",
    "stream",
    "stream/consumers",
    "stream/promises",
    "stream/web",
    "string_decoder",
    "sys",
    "timers",
    "timers/promises",
    "tls",
    "trace_events",
    "tty",
    "url",
    "util",
    "util/types",
    "v8",
    "vm",
    "wasi",
    "worker_threads",
    "zlib",
];

/// Whether `specifier` names a Node built-in whatever `node_modules` holds: it starts with `node:`. A bare name of
/// `NODE_BUILTINS` is a built-in only when no package of `node_modules` has that name; the caller resolves it first.
pub(crate) fn is_node_builtin(specifier: &str) -> bool {
    specifier.starts_with("node:")
}

/// Declares the loaders and builders of native addons once: their names, and the name of the check of each.
macro_rules! native_addon_loaders {
    ($($name:literal),+ $(,)?) => {
        /// The loaders and builders of native addons (spec 5.3, check 5): a package whose `dependencies` or
        /// `optionalDependencies` name one of them has a native addon.
        pub(crate) const NATIVE_ADDON_LOADERS: &[&str] = &[$($name),+];
        /// The name of check 5 for each entry of `NATIVE_ADDON_LOADERS`, in the same order.
        const LOADER_CHECKS: &[&str] = &[$(concat!("dependency:", $name)),+];
    };
}

native_addon_loaders![
    "node-gyp-build",
    "node-gyp-build-optional-packages",
    "prebuild-install",
    "node-pre-gyp",
    "@mapbox/node-pre-gyp",
    "node-gyp",
    "cmake-js",
    "bindings",
    "node-addon-api",
    "nan",
];

/// The install scripts of a `package.json`, in the order npm runs them.
const INSTALL_SCRIPTS: [&str; 3] = ["preinstall", "install", "postinstall"];

/// An npm package of the server bundle.
#[derive(Debug)]
pub(crate) struct Package {
    /// The `name` of its `package.json`, else the name of its directory.
    pub(crate) name: String,
    /// Its canonical root directory.
    pub(crate) root: PathBuf,
    /// Its `package.json`.
    manifest: serde_json::Value,
}

/// The canonical root of the npm package of the module file `file` (canonical); `None` for app code, which is in no
/// package.
pub(crate) fn package_root(app: &Path, file: &Path) -> Option<PathBuf> {
    if file.strip_prefix(app).is_ok_and(|rest| !rest.components().any(|c| c.as_os_str() == "node_modules")) {
        return None;
    }
    own_package_root(file)
}

impl Package {
    /// Reads the package at `root` (canonical).
    ///
    /// # Errors
    ///
    /// `BuildError::Io` when its `package.json` cannot be read or is not JSON.
    pub(crate) fn read(root: &Path) -> Result<Self, BuildError> {
        let file = root.join("package.json");
        let text = std::fs::read_to_string(&file).map_err(io("read", &file))?;
        let manifest: serde_json::Value =
            ferrobase_json::from_str(&text).map_err(|e| io("read", &file)(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        let name = manifest
            .get("name")
            .and_then(serde_json::Value::as_str)
            .filter(|n| !n.is_empty())
            .map(String::from)
            .or_else(|| root.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        Ok(Self { name, root: root.to_path_buf(), manifest })
    }

    /// Its `package.json` as an error names it: from its `node_modules` part, for a linked package too.
    pub(crate) fn manifest_name(&self, app: &Path) -> String {
        let file = self.root.join("package.json");
        let name = display(app, &file);
        if name.starts_with("..") { linked_package_label(&file).unwrap_or(name) } else { name }
    }

    /// The first of the checks for a native addon (the five of spec 5.3, and a `prebuilds/` directory after
    /// `binding.gyp`) that finds one; `None` when the package passes each. `imports_addon` is check 1: bundled code of
    /// the package imports a file whose name ends in `.node`.
    ///
    /// # Errors
    ///
    /// `BuildError::Io` when the directory of the package cannot be read.
    pub(crate) fn native_addon(&self, imports_addon: bool) -> Result<Option<&'static str>, BuildError> {
        if imports_addon {
            return Ok(Some("import"));
        }
        if self.holds_addon_file()? {
            return Ok(Some("file"));
        }
        if self.root.join("binding.gyp").is_file() {
            return Ok(Some("binding.gyp"));
        }
        // The directory of prebuilt addons that `prebuildify` writes and `node-gyp-build` loads, also when its files
        // do not end in `.node` (plan 4g, Task 9). As in check 2, a link is followed only when its real target is inside
        // the package's real root: the check reads only the package.
        if self.holds_prebuilds() {
            return Ok(Some("prebuilds"));
        }
        if self.manifest.get("gypfile").and_then(serde_json::Value::as_bool) == Some(true) {
            return Ok(Some("gypfile"));
        }
        let named = |field: &str, name: &str| self.manifest.get(field).and_then(|deps| deps.get(name)).is_some();
        Ok(NATIVE_ADDON_LOADERS
            .iter()
            .zip(LOADER_CHECKS)
            .find(|(name, _)| named("dependencies", name) || named("optionalDependencies", name))
            .map(|(_, check)| *check))
    }

    /// Whether the package has a `prebuilds/` directory: a directory, or a link whose real target is a directory
    /// inside the package's real root (a link that leaves the package is not followed, as in check 2).
    fn holds_prebuilds(&self) -> bool {
        let path = self.root.join("prebuilds");
        let Ok(metadata) = std::fs::symlink_metadata(&path) else { return false };
        if metadata.file_type().is_dir() {
            return true;
        }
        metadata.file_type().is_symlink()
            && matches!((path.canonicalize(), self.root.canonicalize()), (Ok(target), Ok(root)) if target.starts_with(&root) && target.is_dir())
    }

    /// Check 2: a file of the package's directory, outside its own `node_modules`, has a name that ends in `.node`.
    /// The walk follows a link only when its real target is inside the package's real root and not under its
    /// `node_modules` (a prebuild tool can link a directory of binaries into the package). A link that leaves the
    /// package is not followed and is no error: the check reads only the package. Each directory is walked once, so
    /// a link back to a directory above it ends that branch. A link to nothing counts by its own name.
    fn holds_addon_file(&self) -> Result<bool, BuildError> {
        let is_addon = |name: &std::ffi::OsStr| name.to_string_lossy().ends_with(".node");
        let root = self.root.canonicalize().map_err(io("read", &self.root))?;
        let in_package =
            |path: &Path| path.strip_prefix(&root).is_ok_and(|rest| !rest.components().any(|part| part.as_os_str() == "node_modules"));
        let mut walked = std::collections::BTreeSet::from([root.clone()]);
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).map_err(io("read", &dir))? {
                let entry = entry.map_err(io("read", &dir))?;
                let path = entry.path();
                let kind = entry.file_type().map_err(io("read", &path))?;
                let target = if kind.is_symlink() {
                    match path.canonicalize() {
                        Ok(target) => target,
                        Err(_) if is_addon(&entry.file_name()) => return Ok(true),
                        Err(_) => continue,
                    }
                } else {
                    path
                };
                if !in_package(&target) {
                    continue;
                }
                if target.is_dir() {
                    if walked.insert(target.clone()) {
                        pending.push(target);
                    }
                } else if is_addon(&entry.file_name()) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// One `server_install_script` warning for each install script of the package (`preinstall`, `install`,
    /// `postinstall`), with the text of the script. The caller gives them only for a package with no native addon.
    pub(crate) fn install_script_warnings(&self, app: &Path) -> Vec<Diagnostic> {
        let Some(scripts) = self.manifest.get("scripts") else { return Vec::new() };
        INSTALL_SCRIPTS
            .iter()
            .filter_map(|script| scripts.get(*script).and_then(serde_json::Value::as_str).map(|text| (*script, text)))
            .map(|(script, text)| {
                Diagnostic::new(
                    "server_install_script",
                    format!(
                        "the package {} of the server bundle has the {script} script `{text}`. Ferrobase did not run this script. If the package needs the result of the script, it does not work on the server.",
                        self.name
                    ),
                )
                .in_file(self.manifest_name(app))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_builtin_list_has_the_common_modules_and_no_prefix_only_module() {
        for name in ["fs", "path", "crypto", "child_process", "fs/promises", "events", "worker_threads"] {
            assert!(NODE_BUILTINS.contains(&name), "{name}");
        }
        // `node:test`, `node:sqlite` and `node:sea` exist only with the prefix: the bare name is a normal package.
        for name in ["test", "sqlite", "sea", "test/reporters"] {
            assert!(!NODE_BUILTINS.contains(&name), "{name}");
        }
        assert!(NODE_BUILTINS.iter().all(|n| !n.starts_with("node:")));
        assert!(is_node_builtin("node:test") && is_node_builtin("node:fs") && !is_node_builtin("fs"));
        let mut sorted = NODE_BUILTINS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), NODE_BUILTINS.len(), "no name twice");
    }

    #[test]
    fn the_loader_list_has_the_ten_names_of_the_spec() {
        assert_eq!(NATIVE_ADDON_LOADERS.len(), 10);
        assert_eq!(LOADER_CHECKS.len(), 10);
        assert_eq!(LOADER_CHECKS[4], "dependency:@mapbox/node-pre-gyp");
        assert!(NATIVE_ADDON_LOADERS.contains(&"bindings") && NATIVE_ADDON_LOADERS.contains(&"nan"));
    }
}
