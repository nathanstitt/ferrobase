//! One's native entry (`virtual:one-entry-native`): React Native's environment, the native WebSocket,
//! and `createApp` with the route table of the platform.
use std::collections::BTreeMap;
use std::path::Path;

use super::NativeMode;
use crate::client_packages::{ClientOwners, ClientPackage};
use crate::diagnostic::Diagnostic;
use crate::error::BuildError;
use crate::packages_module::{PackageIds, PackagesModules};
use crate::routes::{Route, RouteMounts, RouteScan, route_import, route_table_entries};

/// The specifier of the entry, and its resolved id.
pub(crate) const ENTRY: &str = "virtual:one-entry-native";
pub(crate) const ENTRY_RESOLVED: &str = "\0one-entry-native";

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

/// The native entry of a build: its source and the places that its route files must be in. A full build of dev mode
/// replaces both together, so the plugin never judges a route file by the places of another table.
#[derive(Debug, Default)]
pub(crate) struct NativeEntry {
    /// The source of the entry ([`entry_module`]).
    pub(crate) code: String,
    /// The places of the route files of the packages.
    pub(crate) mounts: RouteMounts,
    /// The packages by canonical directory: the read rule of their client code.
    pub(crate) owners: ClientOwners,
    /// The source of `ferrobase:packages` (`crate::packages_module`).
    pub(crate) packages_code: String,
    /// The source of `ferrobase:packages/schemas`.
    pub(crate) schemas_code: String,
    /// The source of each help module, by `<package>/<topic>`.
    pub(crate) help_modules: BTreeMap<String, String>,
    /// What the plugin resolves and checks the ids of `ferrobase:packages` with.
    pub(crate) package_ids: PackageIds,
    /// The warnings of the help directories: the build adds them to its warnings.
    pub(crate) help_warnings: Vec<Diagnostic>,
}

impl NativeEntry {
    /// The entry of the routes of `scan` in `app`, for the packages `client` and the build identity `build`, with the map
    /// of the imports by npm name `imports`.
    ///
    /// # Errors
    ///
    /// The errors of [`RouteMounts::of`] and of the help topics of the packages ([`PackagesModules::of`]).
    pub(crate) fn of(
        app: &Path,
        scan: &RouteScan,
        mode: NativeMode,
        client: &[ClientPackage],
        build: &ferrobase_data::BuildIdentity,
        imports: crate::PackageImports,
    ) -> Result<Self, BuildError> {
        let PackagesModules { code, schemas, help, warnings, ids } = PackagesModules::of(app, client, &scan.mounts, build)?;
        Ok(Self {
            packages_code: code,
            schemas_code: schemas,
            help_modules: help,
            package_ids: ids,
            help_warnings: warnings,
            code: entry_module(&scan.routes, mode),
            mounts: RouteMounts::of(app, &scan.routes, client, &scan.mounts)?,
            owners: ClientOwners::new(app, client, imports)?,
        })
    }
}

/// The source of the native entry, from the routes of one platform (`routes::scan_routes_for`).
///
/// The table has a key `/app/<file>` for each route file, with a function that imports it
/// (`./app/<file>`, relative to the app; the plugin resolves it there). A route whose file has a
/// platform suffix also has the key of its plain file, because One's router needs it
/// (`getMostSpecific` throws without it); that function is never called, so it gives an empty module
/// and the plain file stays out of the bundle. The bundle has no code splitting: each import is part
/// of the one chunk. The same routes give the same text.
///
/// In dev mode with Fast Refresh, the first import is the native preamble (`dev_stubs::preamble_import`): it must run
/// before React Native's set-up (spec 10). In dev mode, the import of the native shell, phase 2
/// (`dev_stubs::shell_import`), comes after React Native's set-up and before the routes (spec 9).
pub(crate) fn entry_module(routes: &[Route], mode: NativeMode) -> String {
    let (first, shell) = match mode {
        NativeMode::Production => ("", ""),
        NativeMode::Dev { fast_refresh } => {
            (if fast_refresh { super::dev_stubs::preamble_import() } else { "" }, super::dev_stubs::shell_import())
        }
    };
    let table: String = route_table_entries(routes)
        .iter()
        .map(|(key, file)| {
            let load = match file {
                Some(file) => format!("() => import({})", json_string(&route_import(file))),
                None => "() => Promise.resolve({})".to_string(),
            };
            format!("  {}: {load},\n", json_string(&format!("/{key}")))
        })
        .collect();
    format!(
        "{first}import * as ReactNativeEnvironment from 'react-native/setup-env';\n\
         {shell}import NativeWebSocket from 'react-native/Libraries/WebSocket/WebSocket';\n\
         import {{ createApp }} from 'one';\n\
         void ReactNativeEnvironment;\n\
         globalThis.WebSocket = NativeWebSocket;\n\
         globalThis.__vxrnVersion = (globalThis.__vxrnVersion || 0) + 1;\n\
         const routes = {{\n{table}}};\n\
         createApp({{ routes, routerRoot: \"app\", flags: {{}} }});\n"
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::routes::RouteKind;

    fn route(file: &str, fallback: Option<&str>) -> Route {
        Route {
            pattern: String::new(),
            route: String::new(),
            key: file.to_string(),
            file: PathBuf::from(file),
            kind: RouteKind::Page,
            layouts: Vec::new(),
            fallback_key: fallback.map(ToString::to_string),
            fallback: fallback.map(PathBuf::from),
        }
    }

    #[test]
    fn the_plain_file_of_a_platform_route_has_a_key_and_no_import() {
        let code = entry_module(
            &[route("app/platform.native.tsx", Some("app/platform.tsx")), route("app/index.tsx", None)],
            NativeMode::Production,
        );
        assert!(code.contains("  \"/app/index.tsx\": () => import(\"./app/index.tsx\"),\n"));
        assert!(code.contains("  \"/app/platform.native.tsx\": () => import(\"./app/platform.native.tsx\"),\n"));
        assert!(code.contains("  \"/app/platform.tsx\": () => Promise.resolve({}),\n"));
        assert!(!code.contains("import(\"./app/platform.tsx\")"));
        assert!(code.contains("createApp({ routes, routerRoot: \"app\", flags: {} });"));
        assert!(!code.contains(crate::native::dev_stubs::NATIVE_PREAMBLE), "{code}");
        assert!(!code.contains(crate::native::dev_stubs::SHELL_ID), "{code}");
    }

    /// Fact N4: in dev mode with Fast Refresh, the preamble is the first import of the native entry, before React
    /// Native's environment.
    #[test]
    fn n4_the_preamble_is_the_first_import_of_the_native_entry() {
        let routes = [route("app/index.tsx", None)];
        let code = entry_module(&routes, NativeMode::Dev { fast_refresh: true });
        assert!(code.starts_with(crate::native::dev_stubs::preamble_import()), "{code}");
        assert_eq!(code.matches(crate::native::dev_stubs::NATIVE_PREAMBLE).count(), 1, "{code}");
        assert_eq!(
            &code[crate::native::dev_stubs::preamble_import().len()..],
            entry_module(&routes, NativeMode::Dev { fast_refresh: false })
        );
    }

    /// Task 11: in dev mode the shell's import is after React Native's set-up and before the routes.
    #[test]
    fn the_shell_import_is_after_the_setup_import_and_before_the_routes() {
        let code = entry_module(&[route("app/index.tsx", None)], NativeMode::Dev { fast_refresh: false });
        let at = |needle: &str| code.find(needle).unwrap_or_else(|| panic!("no {needle} in:\n{code}"));
        let (setup, shell, routes) = (at("'react-native/setup-env';"), at(crate::native::dev_stubs::shell_import()), at("const routes"));
        assert!(setup < shell && shell < routes, "{code}");
    }
}
