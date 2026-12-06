//! Spike 2: source changes applied in memory, in the transform hook, never on disk.
//!
//! - `SPIKE_CODEGEN_TRACE=1` (Q1): React Native's run-time `codegenNativeComponent` logs each
//!   component name that it builds from the native view config (the path with no codegen step).
//! - `SPIKE_DEPFIX=<name>,...|all` (Q2): One's dependency patches
//!   (`vxrn/src/patches/builtInDepPatches.ts`, One 2.24.0), ported as transforms. A patch whose
//!   module matches but whose anchor is not found prints `depfix: STALE …` on stderr, so an upgrade
//!   of the package shows that the patch no longer applies.

fn enabled(name: &str) -> bool {
    std::env::var("SPIKE_DEPFIX").map(|v| v.split(',').any(|x| x == name || x == "all")).unwrap_or(false)
}

fn stale(patch: &str, id: &str) {
    eprintln!("depfix: STALE {patch}: anchor not found in {id}");
}

fn applied(patch: &str, id: &str) {
    if std::env::var("SPIKE_DEPFIX_LOG").is_ok() {
        eprintln!("depfix: applied {patch} to {id}");
    }
}

/// react-native-maps (builtInDepPatches.ts:15-28): `name!:` class fields become `declare name:`,
/// so the transform does not give each instance an `undefined` field that hides the prototype method.
fn maps_declare_fields(code: &str) -> Option<String> {
    const NAMES: [&str; 4] = ["context", "getNativeComponent", "getMapManagerCommand", "getUIManagerCommand"];
    let mut changed = false;
    let out: Vec<String> = code
        .split('\n')
        .map(|line| {
            let rest = line.trim_start();
            let indent = &line[..line.len() - rest.len()];
            for name in NAMES {
                if let Some(after) = rest.strip_prefix(name).and_then(|r| r.strip_prefix("!:")) {
                    changed = true;
                    return format!("{indent}declare {name}:{after}");
                }
            }
            line.to_string()
        })
        .collect();
    changed.then(|| out.join("\n"))
}

const RNGH_LIB_OLD: &str = "const hostInstance = isAlreadyHostInstance ? ref : findHostInstance_DEPRECATED(ref);

  // @ts-ignore Fabric
  return getInternalInstanceHandleFromPublicInstance(hostInstance).stateNode.node;";
const RNGH_SRC_OLD: &str = "const hostInstance = isAlreadyHostInstance
    ? ref
    : findHostInstance_DEPRECATED(ref);

  // @ts-ignore Fabric
  return getInternalInstanceHandleFromPublicInstance(hostInstance).stateNode
    .node;";
const RNGH_GUARD: &str = "
  if (hostInstance === null || hostInstance === undefined) {
    return null;
  }
  const internalHandle = getInternalInstanceHandleFromPublicInstance(hostInstance);
  if (internalHandle === null || internalHandle === undefined) {
    return null;
  }
  return internalHandle.stateNode?.node ?? null;";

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
    if enabled("rnw-batched-updates") && id.ends_with("/node_modules/react-native-web/dist/index.js") {
        // builtInDepPatches.ts:32-41 (web only)
        if code.contains("unstable_batchedUpdates") {
            return None;
        }
        applied("rnw-batched-updates", id);
        return Some(format!("{code}\nexport {{ unstable_batchedUpdates }} from 'react-dom';\n"));
    }
    if enabled("maps-declare-fields") && id.contains("/node_modules/react-native-maps/src/") && id.ends_with(".tsx") {
        // One's glob is `src/*.tsx`; most files have no such field, so no match is not stale here.
        let out = maps_declare_fields(code);
        if out.is_some() {
            applied("maps-declare-fields", id);
        }
        return out;
    }
    if enabled("rngh-shadow-node") && id.contains("/node_modules/react-native-gesture-handler/") {
        // builtInDepPatches.ts:45-92 (version >=3.0.0)
        let old = if id.ends_with("/lib/module/getShadowNodeFromRef.js") {
            RNGH_LIB_OLD
        } else if id.ends_with("/src/getShadowNodeFromRef.ts") {
            RNGH_SRC_OLD
        } else {
            return None;
        };
        if !code.contains(old) {
            stale("rngh-shadow-node", id);
            return None;
        }
        let head = old.split("\n\n").next().unwrap();
        applied("rngh-shadow-node", id);
        return Some(code.replacen(old, &format!("{head}{RNGH_GUARD}"), 1));
    }
    if enabled("whatwg-punycode") && id.contains("/node_modules/whatwg-url-without-unicode/") && id.ends_with(".js") {
        // builtInDepPatches.ts:166-181 (onejs/one#258). Glob `**/*.js`: a file with no match is not stale.
        if !code.contains("punycode.ucs2.") {
            return None;
        }
        applied("whatwg-punycode", id);
        return Some(
            code.replace("punycode.ucs2.decode", "(punycode.ucs2decode || punycode.ucs2.decode)")
                .replace("punycode.ucs2.encode", "(punycode.ucs2encode || punycode.ucs2.encode)"),
        );
    }
    None
}
