//! One's native entry (`virtual:one-entry-native`): React Native's environment, the native WebSocket,
//! and `createApp` with the route table of the platform.
use crate::routes::Route;

/// The specifier of the entry, and its resolved id.
pub(crate) const ENTRY: &str = "virtual:one-entry-native";
pub(crate) const ENTRY_RESOLVED: &str = "\0one-entry-native";

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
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
/// With `preamble` (dev mode with Fast Refresh), the first import is the native preamble
/// (`dev_stubs::preamble_import`): it must run before React Native's set-up (spec 10).
pub(crate) fn entry_module(routes: &[Route], preamble: bool) -> String {
    let first = if preamble { super::dev_stubs::preamble_import() } else { "" };
    let path = |file: &std::path::Path| file.to_string_lossy().replace('\\', "/");
    let mut table: Vec<(String, String)> = Vec::new();
    for route in routes {
        let file = path(&route.file);
        table.push((file.clone(), format!("() => import({})", json_string(&format!("./{file}")))));
        if let Some(fallback) = &route.fallback {
            table.push((path(fallback), "() => Promise.resolve({})".to_string()));
        }
    }
    table.sort();
    let table: String = table.iter().map(|(file, load)| format!("  {}: {load},\n", json_string(&format!("/{file}")))).collect();
    format!(
        "{first}import * as ReactNativeEnvironment from 'react-native/setup-env';\n\
         import NativeWebSocket from 'react-native/Libraries/WebSocket/WebSocket';\n\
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
            file: PathBuf::from(file),
            kind: RouteKind::Page,
            layouts: Vec::new(),
            fallback: fallback.map(PathBuf::from),
        }
    }

    #[test]
    fn the_plain_file_of_a_platform_route_has_a_key_and_no_import() {
        let code = entry_module(&[route("app/platform.native.tsx", Some("app/platform.tsx")), route("app/index.tsx", None)], false);
        assert!(code.contains("  \"/app/index.tsx\": () => import(\"./app/index.tsx\"),\n"));
        assert!(code.contains("  \"/app/platform.native.tsx\": () => import(\"./app/platform.native.tsx\"),\n"));
        assert!(code.contains("  \"/app/platform.tsx\": () => Promise.resolve({}),\n"));
        assert!(!code.contains("import(\"./app/platform.tsx\")"));
        assert!(code.contains("createApp({ routes, routerRoot: \"app\", flags: {} });"));
        assert!(!code.contains(crate::native::dev_stubs::NATIVE_PREAMBLE), "{code}");
    }

    /// Fact N4: in dev mode with Fast Refresh, the preamble is the first import of the native entry, before React
    /// Native's environment.
    #[test]
    fn n4_the_preamble_is_the_first_import_of_the_native_entry() {
        let routes = [route("app/index.tsx", None)];
        let code = entry_module(&routes, true);
        assert!(code.starts_with(crate::native::dev_stubs::preamble_import()), "{code}");
        assert_eq!(code.matches(crate::native::dev_stubs::NATIVE_PREAMBLE).count(), 1, "{code}");
        assert_eq!(&code[crate::native::dev_stubs::preamble_import().len()..], entry_module(&routes, false));
    }
}
