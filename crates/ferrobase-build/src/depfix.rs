//! Three of One's `node_modules` patches (`vxrn/src/patches/builtInDepPatches.ts`, One 2.24.0), as
//! transforms of the module text in the `transform` hook. One writes its patches into `node_modules`;
//! this build changes only the text that it bundles, so a build does not depend on which One command
//! ran before it. The other ten entries of One's list need no port (`spike/answers2/Q2`).
//!
//! The drift check compares One's list with the reviewed list in `depfix/one-dep-patches.lock`, so a
//! One upgrade that adds, removes or changes a patch fails a test until a person reviews it.
use std::collections::BTreeMap;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::BuildError;

/// Which build a module is in: some patches are for one of them only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    /// The web build.
    Web,
    /// The native build.
    Native,
}

/// The patched text of the module `id` (an absolute path, perhaps with a query), or `None` when no
/// patch changes it. The patches run before every other transform.
///
/// # Errors
///
/// A [`BuildError::StalePatch`] when a file that a patch must change does not hold the patch's anchor.
pub(crate) fn apply(target: Target, id: &str, code: &str) -> Result<Option<String>, BuildError> {
    let path = id.split_once('?').map_or(id, |(path, _)| path).replace('\\', "/");
    // One's glob is `src/*.tsx`: the files directly in `src/`, not below it. Most of these files have no
    // such field, so no match is no error.
    let maps_file = path.rsplit_once("/node_modules/react-native-maps/src/").map(|(_, rest)| rest);
    if maps_file.is_some_and(|name| !name.contains('/') && name.ends_with(".tsx")) {
        return Ok(maps_declare_fields(code));
    }
    match target {
        Target::Native if path.contains("/node_modules/react-native-gesture-handler/") => gesture_handler_guard(&path, code),
        Target::Web if path.ends_with("/node_modules/react-native-web/dist/index.js") => Ok(react_native_web_batched_updates(code)),
        Target::Native | Target::Web => Ok(None),
    }
}

/// react-native-maps (native and web): the `name!:` class fields become `declare name:`, so the class
/// field transform gives no instance an `undefined` property that hides the method on the prototype.
fn maps_declare_fields(code: &str) -> Option<String> {
    const NAMES: [&str; 4] = ["context", "getNativeComponent", "getMapManagerCommand", "getUIManagerCommand"];
    let mut changed = false;
    let lines: Vec<String> = code
        .split('\n')
        .map(|line| {
            let rest = line.trim_start();
            let indent = &line[..line.len() - rest.len()];
            let field = NAMES.iter().find_map(|name| rest.strip_prefix(name).and_then(|r| r.strip_prefix("!:")).map(|after| (name, after)));
            match field {
                Some((name, after)) => {
                    changed = true;
                    format!("{indent}declare {name}:{after}")
                }
                None => line.to_string(),
            }
        })
        .collect();
    changed.then(|| lines.join("\n"))
}

/// The text that One's gesture-handler patch replaces in `lib/module/getShadowNodeFromRef.js`.
const RNGH_LIB_ANCHOR: &str = "const hostInstance = isAlreadyHostInstance ? ref : findHostInstance_DEPRECATED(ref);

  // @ts-ignore Fabric
  return getInternalInstanceHandleFromPublicInstance(hostInstance).stateNode.node;";

/// The text that One's gesture-handler patch replaces in `src/getShadowNodeFromRef.ts`, the file
/// that the `react-native` field of the package names.
const RNGH_SRC_ANCHOR: &str = "const hostInstance = isAlreadyHostInstance
    ? ref
    : findHostInstance_DEPRECATED(ref);

  // @ts-ignore Fabric
  return getInternalInstanceHandleFromPublicInstance(hostInstance).stateNode
    .node;";

/// What follows the first statement of the anchor after the patch.
const RNGH_GUARD: &str = "
  if (hostInstance === null || hostInstance === undefined) {
    return null;
  }
  const internalHandle = getInternalInstanceHandleFromPublicInstance(hostInstance);
  if (internalHandle === null || internalHandle === undefined) {
    return null;
  }
  return internalHandle.stateNode?.node ?? null;";

/// The package of the gesture-handler patch.
const RNGH: &str = "react-native-gesture-handler";

/// react-native-gesture-handler 3 (native): null checks in `getShadowNodeFromRef`, which crashes on
/// React Native 0.86 and later when `findHostInstance_DEPRECATED` gives `null`. As One, only for
/// versions `>=3.0.0`. A file that One has already patched in `node_modules` is left as it is.
fn gesture_handler_guard(path: &str, code: &str) -> Result<Option<String>, BuildError> {
    let anchor = if path.ends_with("/lib/module/getShadowNodeFromRef.js") {
        RNGH_LIB_ANCHOR
    } else if path.ends_with("/src/getShadowNodeFromRef.ts") {
        RNGH_SRC_ANCHOR
    } else {
        return Ok(None);
    };
    if !at_least(&package_version(path, RNGH)?, 3) {
        return Ok(None);
    }
    let head = anchor.split_once("\n\n").map_or(anchor, |(head, _)| head);
    let patched = format!("{head}{RNGH_GUARD}");
    if code.contains(&patched) {
        return Ok(None);
    }
    if !code.contains(anchor) {
        let file = path.rfind("node_modules/").map_or(path, |at| &path[at..]).to_string();
        return Err(BuildError::StalePatch { patch: RNGH, file });
    }
    Ok(Some(code.replacen(anchor, &patched, 1)))
}

/// What a patch's version rule reads of a semver `version`.
struct Version {
    major: u64,
    prerelease: bool,
}

/// The `version` of the package `name` that owns the module at `path`: the first `package.json` named
/// `name`, from the module's directory up to the package's root directory (`…/node_modules/<name>`).
/// A `package.json` inside the package with no name or another name (`lib/module/package.json` only
/// sets the module type) is passed over.
///
/// # Errors
///
/// A [`BuildError::PatchPackage`] when the root's `package.json` is missing, not JSON or of another
/// package, or its version is not semver.
fn package_version(path: &str, name: &str) -> Result<Version, BuildError> {
    let marker = format!("/node_modules/{name}");
    let root = Path::new(path.rfind(&format!("{marker}/")).map_or(path, |at| &path[..at + marker.len()]));
    let fail = |reason: String| BuildError::PatchPackage { file: format!("{}/package.json", &marker[1..]), reason };
    for dir in Path::new(path).ancestors().skip(1) {
        let file = dir.join("package.json");
        let is_root = dir == root;
        if is_root || file.is_file() {
            let json = std::fs::read_to_string(&file).map_err(|error| fail(format!("cannot read it: {error}"))).and_then(|text| {
                ferrobase_json::from_str::<serde_json::Value>(&text).map_err(|error| fail(format!("it is not JSON: {error}")))
            });
            match json {
                Ok(json) if json.get("name").and_then(serde_json::Value::as_str) == Some(name) => {
                    let version =
                        json.get("version").and_then(serde_json::Value::as_str).ok_or_else(|| fail("it has no version text".into()))?;
                    return parse_version(version).ok_or_else(|| fail(format!("the version {version:?} is not MAJOR.MINOR.PATCH")));
                }
                Ok(_) if is_root => return Err(fail(format!("its name is not {name}"))),
                Err(error) if is_root => return Err(error),
                _ => {}
            }
        }
        if is_root {
            break;
        }
    }
    Err(fail("the module is not inside the package's directory".into()))
}

/// Parses a semver version; `None` when it is not `MAJOR.MINOR.PATCH`, with an optional `-prerelease`
/// and `+build`.
fn parse_version(text: &str) -> Option<Version> {
    let core = text.split_once('+').map_or(text, |(core, _)| core);
    let (core, prerelease) = match core.split_once('-') {
        Some((_, "")) => return None,
        Some((core, _)) => (core, true),
        None => (core, false),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 || !parts.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    Some(Version { major: parts[0].parse().ok()?, prerelease })
}

/// Whether `version` satisfies semver's `>=MAJOR.0.0`. A prerelease never does: a semver range that
/// names no prerelease leaves them all out, and One checks with `semver.satisfies`.
fn at_least(version: &Version, major: u64) -> bool {
    !version.prerelease && version.major >= major
}

/// react-native-web (web): the export of `unstable_batchedUpdates` that React Native has and
/// react-native-web does not, when the file does not name it yet.
fn react_native_web_batched_updates(code: &str) -> Option<String> {
    (!code.contains("unstable_batchedUpdates")).then(|| format!("{code}\nexport {{ unstable_batchedUpdates }} from 'react-dom';\n"))
}

/// One entry of the patch list: its module, the first 16 hex characters of the SHA-256 of its text, and
/// its number of lines.
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    hash: String,
    lines: usize,
}

/// The entries of One's `builtInDepPatches.ts`, by module. An entry starts at a line that is exactly
/// two spaces and `{` (one element of the array) and runs to the line before the next such line or the
/// line that closes the array (`]`): template strings in a patch can hold `  }` lines, so the end of
/// an entry is not searched for. A comment between two entries belongs to the entry before it. The text
/// of an entry is its lines, each with `\n`. A second entry of one module gets the key `module (2)`, and
/// an entry with no `module` the key `(no module)`, so that no entry hides another.
fn entries(list: &str) -> BTreeMap<String, Entry> {
    let mut blocks: Vec<String> = Vec::new();
    let mut open = false;
    for line in list.lines() {
        if line.starts_with(']') {
            open = false;
        }
        if line == "  {" {
            open = true;
            blocks.push(String::new());
        }
        if open && let Some(block) = blocks.last_mut() {
            block.push_str(line);
            block.push('\n');
        }
    }
    let mut out = BTreeMap::new();
    for block in blocks {
        let module = block
            .split_once("module: '")
            .and_then(|(_, rest)| rest.split_once('\''))
            .map_or_else(|| "(no module)".to_string(), |(name, _)| name.to_string());
        let digest = Sha256::digest(block.as_bytes());
        let hash: String = digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect();
        let key = (1..).map(|n| if n == 1 { module.clone() } else { format!("{module} ({n})") }).find(|key| !out.contains_key(key));
        out.insert(key.unwrap_or(module), Entry { hash, lines: block.lines().count() });
    }
    out
}

/// The entries of the lock: `module<TAB>hash<TAB>lines`; a line that starts with `#` is a comment.
fn locked(lock: &str) -> BTreeMap<String, Entry> {
    lock.lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| {
            let mut fields = line.split('\t');
            let module = fields.next().unwrap_or_default().to_string();
            let hash = fields.next().unwrap_or_default().to_string();
            let lines = fields.next().and_then(|n| n.trim().parse().ok()).unwrap_or_default();
            (module, Entry { hash, lines })
        })
        .collect()
}

/// One line for each entry of One's list that is new, removed or changed against the lock, in the
/// order of the module names. Empty when there is no drift.
pub(crate) fn drift(list: &str, lock: &str) -> Vec<String> {
    let (now, reviewed) = (entries(list), locked(lock));
    let mut modules: Vec<&String> = now.keys().chain(reviewed.keys()).collect();
    modules.sort();
    modules.dedup();
    modules
        .into_iter()
        .filter_map(|module| match (reviewed.get(module), now.get(module)) {
            (Some(_), None) => Some(format!("REMOVED by One: {module}")),
            (None, Some(entry)) => Some(format!("NEW in One: {module} ({} lines)", entry.lines)),
            (Some(old), Some(new)) if old.hash != new.hash => Some(format!("CHANGED in One: {module}")),
            _ => None,
        })
        .collect()
}
