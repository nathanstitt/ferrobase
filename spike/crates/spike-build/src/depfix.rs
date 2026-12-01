//! Spike 2: source changes applied in memory, in the transform hook, never on disk.
//!
//! - `SPIKE_CODEGEN_TRACE=1` (Q1): React Native's run-time `codegenNativeComponent` logs each
//!   component name that it builds from the native view config (the path with no codegen step).
//! - `SPIKE_DEPFIX=<name>,...` (Q2): One's dependency patches, ported as transforms.

fn enabled(name: &str) -> bool {
    std::env::var("SPIKE_DEPFIX").map(|v| v.split(',').any(|x| x == name || x == "all")).unwrap_or(false)
}

/// Returns the changed code, or None when nothing applies to this module.
pub fn apply(id: &str, code: &str) -> Option<String> {
    if std::env::var("SPIKE_CODEGEN_TRACE").is_ok() && id.ends_with("/react-native/Libraries/Utilities/codegenNativeComponent.js") {
        let anchor = "): HostComponent<Props> {\n";
        assert!(code.contains(anchor), "codegen trace: anchor not found in {id}");
        return Some(code.replacen(
            anchor,
            &format!("{anchor}  console.error('[spike-codegen-fallback] ' + componentName);\n"),
            1,
        ));
    }
    if enabled("rnw-batched-updates") && id.ends_with("/react-native-web/dist/index.js") {
        // One's patch (vxrn builtInDepPatches.ts, module react-native-web): add the export that
        // react-native has and react-native-web lacks.
        if code.contains("unstable_batchedUpdates") {
            return None;
        }
        return Some(format!("{code}\nexport {{ unstable_batchedUpdates }} from 'react-dom';\n"));
    }
    None
}
