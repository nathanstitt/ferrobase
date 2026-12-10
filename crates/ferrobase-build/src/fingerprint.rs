//! The runtime fingerprint of an app binary, one for each platform: a hash of what the binary's native
//! code depends on. A bundle runs in a binary only when both have the same fingerprint (and bytecode
//! version), so the value changes on a native change and stays on a JavaScript-only change. A native
//! change that the fingerprint misses is the worse error (a bundle goes to a binary that cannot run it),
//! so when in doubt a file is an input.
//!
//! The inputs are lines of text, sorted, and the value is the first 20 hex characters of the SHA-256 of
//! the lines (each with a line feed):
//!
//! - `platform <ios|android>`, `hermes-bytecode-version <n>`;
//! - `react-native <version>` and `hermes-engine <HERMES_VERSION_NAME>` (from React Native's
//!   `sdks/hermes-engine/version.properties`);
//! - `app-config <vite.config.*> <sha256>` for each Vite config file of the app: One writes Info.plist and
//!   the Android manifest from it; and `app-config <react-native.config.*> <sha256>` for the app's own React
//!   Native config, which autolinking reads;
//! - `app-native-file <path in the app> <sha256>` for each file that the app's `package.json` lists in
//!   `ferrobase.nativeFiles.<platform>` (a listed directory: each file below it);
//! - `app-package-config op-sqlite <sha256>` of the app's `package.json` key `op-sqlite` as canonical JSON
//!   (op-sqlite's podspec and Gradle file read it), and, when it sets `tokenizers`, `app-c-source <path in
//!   the app> <sha256>` for each file below the app's `c_sources/` (both builds compile them). On iOS
//!   `c_sources/tokenizers.h` is not an input: `pod install` generates it from the tokenizer names. On
//!   Android it is (Gradle compiles the app's file as it is), so for an equal Android value on all machines
//!   the app must commit that file;
//! - `patch <name> <sha256>` for each pnpm patch of `react-native` or of a package with native code for
//!   the platform: from `pnpm.patchedDependencies` of the app's `package.json` and `patchedDependencies` of
//!   its `pnpm-workspace.yaml`, and from the same two files of the workspace root above the app (see
//!   [`workspace_root`]); a patch path resolves against the directory of the file that lists it;
//! - `native <name> <version> <hash>` for each package that React Native autolinks for the platform: the hash
//!   covers each native source and build file of the package, wherever it is, its configs beside them, its codegen
//!   specs and its `codegenConfig` (see [`fingerprint`]);
//! - `native-app-name <name as JSON>`: the name under which the bundle registers the app, from the function
//!   that `build-native` uses. The binary starts the component of that name, so a new name needs a new binary.
//!
//! No line holds an absolute path, a time or a fact of the machine.
//!
//! Known gaps: a package's own `react-native.config.js` is not read (it is JavaScript, and the build runs
//! none). Such a file can turn the linking of a platform off, or point it at other source directories;
//! the fingerprint then still follows the rules above. A JSON file that a build script reads from a directory
//! with no native file is not an input either: `src/featureFlags/staticFlags.json` of react-native-worklets and
//! react-native-reanimated (Gradle and `worklets_utils.rb` read it). A new version of the package, or a pnpm
//! patch of it, changes the value. One's iOS link set (the feature groups that a release binary links, which
//! `one prebuild` writes to `ios/one-link-set.json` from the APIs of the production bundle) is not an input yet:
//! a JavaScript-only update that starts to use another group gets the value of a binary that does not link it
//! (an open finding of the review of part 5c). Until it is, `build-native` refuses an iOS bundle that uses a group
//! that the app's `ios/one-link-set.json` does not link (`native::link_set`). Android has no such link set.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::BuildError;
use crate::native::{self, Platform};
use crate::sources;

/// The runtime fingerprint of an app binary for one platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// The first 20 hex characters (lowercase) of the SHA-256 of the input lines.
    pub value: String,
    /// The input lines, sorted.
    pub inputs: Vec<String>,
    /// The packages with native code for the platform, sorted by name.
    pub packages: Vec<NativePackage>,
}

/// A package that React Native autolinks for the platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativePackage {
    /// The package name.
    pub name: String,
    /// The version in its `package.json`.
    pub version: String,
    /// The number of its native files that the hash covers.
    pub native_files: usize,
}

/// The output directories of Gradle and CocoaPods that have no dot: no inputs of a package where those tools write
/// them, at the package root or one level below it (`build/`, `android/build/`, `ios/build/`, `ReactAndroid/build/`).
/// Deeper down such a name is a source directory (React Native's
/// `ReactAndroid/src/main/java/com/facebook/react/common/build/`) and its files are inputs. (`.cxx/`, `.gradle/` and
/// `.build/` are hidden names, skipped anywhere. The app's own trees keep build names: op-sqlite compiles every
/// `*.cpp` and `*.h` below `c_sources/`.)
const BUILD_OUTPUT: [&str; 2] = ["build", "Pods"];

/// The state of editors, IDEs and the machine that has no dot: never inputs, anywhere (a hidden name is skipped too).
const MACHINE: [&str; 2] = ["xcuserdata", "local.properties"];

/// The Vite config files that One reads.
const VITE_CONFIGS: [&str; 6] =
    ["vite.config.ts", "vite.config.mts", "vite.config.cts", "vite.config.js", "vite.config.mjs", "vite.config.cjs"];

/// The app's own React Native config files, which React Native's autolinking reads.
const REACT_NATIVE_CONFIGS: [&str; 4] =
    ["react-native.config.js", "react-native.config.cjs", "react-native.config.mjs", "react-native.config.ts"];

/// Extensions of native sources and build files that only the iOS build reads.
const IOS_EXTENSIONS: [&str; 5] = ["swift", "m", "mm", "podspec", "rb"];
/// Extensions of native sources and build files that only the Android build reads.
const ANDROID_EXTENSIONS: [&str; 4] = ["kt", "java", "gradle", "kts"];
/// Extensions of native sources and build files that both builds read.
const BOTH_EXTENSIONS: [&str; 6] = ["h", "hpp", "c", "cc", "cpp", "cmake"];

/// The top directories of a package whose files only one platform builds, whatever their extension (a `.cpp` file
/// below `android/` is an Android source). A name matches in any case, read from the disk.
const PLATFORM_DIRS: [(&str, Platform); 7] = [
    ("ios", Platform::Ios),
    ("apple", Platform::Ios),
    ("React", Platform::Ios),
    ("ReactApple", Platform::Ios),
    ("Libraries", Platform::Ios),
    ("android", Platform::Android),
    ("ReactAndroid", Platform::Android),
];

/// The kind of a file of a package: a native source or build file of one platform, or of both; `None` when it is
/// no native file (JavaScript, documents, data).
fn native_kind(name: &str) -> Option<Option<Platform>> {
    if name == "Podfile" {
        return Some(Some(Platform::Ios));
    }
    if name == "CMakeLists.txt" {
        return Some(None);
    }
    let extension = Path::new(name).extension()?.to_str()?;
    if IOS_EXTENSIONS.contains(&extension) {
        Some(Some(Platform::Ios))
    } else if ANDROID_EXTENSIONS.contains(&extension) {
        Some(Some(Platform::Android))
    } else if BOTH_EXTENSIONS.contains(&extension) {
        Some(None)
    } else {
        None
    }
}

/// Whether a name is skipped wherever it is: a hidden name (`.gradle`, `.cxx`, `.idea`, `.project`, `.settings`,
/// `.externalNativeBuild`, `.DS_Store`, a `.*.swp` file), a [`MACHINE`] name, `node_modules`, an IDE module file
/// (`*.iml`), an editor backup (`*~`) and a `.vxrn.original` copy.
fn skipped_name(name: &str) -> bool {
    name.starts_with('.')
        || MACHINE.contains(&name)
        || name == "node_modules"
        || name.ends_with(".iml")
        || name.ends_with('~')
        || name.ends_with(".vxrn.original")
}

/// Whether the entry `path` of the package in `root` is skipped: [`skipped_name`], or a [`BUILD_OUTPUT`] directory
/// at the root or one level below it.
fn skipped(root: &Path, path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    if skipped_name(&name) {
        return true;
    }
    BUILD_OUTPUT.contains(&name.as_ref()) && path.strip_prefix(root).is_ok_and(|rel| rel.components().count() <= 2)
}

/// Computes the fingerprint of the app in `app` for `platform`, with the Hermes bytecode version that the
/// binary runs.
///
/// The packages are the app's `dependencies`, `peerDependencies` and `devDependencies` (as React Native's
/// autolinking reads them) and the `bundledNativePackages` of One's `react-native-config.cjs` (resolved
/// from One; such an entry wins over the app's own), each found as Node finds it. A package has native
/// code for iOS when it has a root `*.podspec`, for Android when it has `android/build.gradle` or
/// `android/build.gradle.kts`. A dependency that is not installed is not linked, so it is no input.
///
/// A package's hash covers, anywhere in the package (links followed; a link out of the workspace is an error):
/// - each native source and build file ([`native_kind`]): for iOS `*.swift`, `*.m`, `*.mm`, `*.podspec`, `*.rb`
///   and `Podfile`; for Android `*.kt`, `*.java`, `*.gradle`, `*.kts`; for both `*.h`, `*.hpp`, `*.c`, `*.cc`,
///   `*.cpp`, `*.cmake` and `CMakeLists.txt`. Below a platform's own top directory ([`PLATFORM_DIRS`]: `ios/`,
///   `apple/`, `android/`, React Native's `React/`, `ReactApple/`, `Libraries/`, `ReactAndroid/`, in any case) a
///   file belongs to that platform only;
/// - each `*.json` and `*.properties` file in a directory that holds a native file (not the root `package.json`,
///   not `tsconfig*.json`);
/// - for both platforms, its `codegenConfig` object and each file below `codegenConfig.jsSrcsDir` (React Native's
///   codegen writes native code from these specs).
///
/// JavaScript is no input. Skipped: hidden names, editor and IDE files, `node_modules` ([`skipped_name`]), and
/// build output ([`BUILD_OUTPUT`]) at the root or one level below it.
///
/// Each fixed name (`package.json`, `node_modules/<name>`, `android/build.gradle`, `vite.config.*`, a listed path,
/// …) is looked up with the case of the name on the disk ([`exact`]), so a file system that ignores case gives
/// the value of one that does not.
///
/// # Errors
///
/// - `BuildError::AppDir` when the app directory cannot be read;
/// - `BuildError::Fingerprint` when `package.json` cannot be read or `ferrobase.nativeFiles` or
///   `patchedDependencies` has another form, a listed file or patch does not exist, React Native or its
///   Hermes version is not installed, One's config does not have the expected form, a package of One's
///   list is not installed, op-sqlite's tokenizers are set and the app has no `c_sources/`, or a file
///   or directory cannot be read;
/// - `BuildError::FileRefused` when a file of the app that is an input is outside the app, under
///   `node_modules` or hidden (the read rule of the web build).
pub fn fingerprint(app: &Path, platform: Platform, bytecode_version: u32) -> Result<Fingerprint, BuildError> {
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    let app = app.as_path();
    let package = parse_json(app, &app.join("package.json"), read_exact(app, app, "package.json")?)?;

    let mut inputs = BTreeSet::new();
    inputs.insert(format!("platform {platform}"));
    inputs.insert(format!("hermes-bytecode-version {bytecode_version}"));
    let (native_name, _) = native::native_app_name(app)?;
    inputs.insert(format!("native-app-name {}", serde_json::Value::from(native_name)));

    let react_native = package_root(app, app, "react-native")?
        .ok_or_else(|| fail("react-native is not installed in the app's node_modules; run pnpm install"))?;
    inputs.insert(format!("react-native {}", version(app, &react_native)?));
    inputs.insert(format!("hermes-engine {}", hermes_version(app, &react_native)?));

    for name in VITE_CONFIGS.iter().chain(&REACT_NATIVE_CONFIGS).copied() {
        let config = app.join(name);
        if entry_exists(app, &config)? && exact(app, app, Path::new(name))? {
            let (_, bytes) = read_app_file(app, name, &config)?;
            inputs.insert(format!("app-config {name} {}", sha(&bytes)));
        }
    }
    for listed in native_files(&package, platform)? {
        for (name, bytes) in listed_files(app, platform, &listed)? {
            inputs.insert(format!("app-native-file {name} {}", sha(&bytes)));
        }
    }
    if let Some(config) = package.get("op-sqlite") {
        inputs.insert(format!("app-package-config op-sqlite {}", sha(canonical_json(config).as_bytes())));
        if let Some(tokenizers) = config.get("tokenizers")
            && tokenizers_on(tokenizers, platform)?
        {
            let dir = app.join("c_sources");
            if !exact_metadata(app, app, "c_sources")?.is_some_and(|m| m.is_dir()) {
                return Err(fail(
                    "package.json sets op-sqlite.tokenizers, and the app has no directory c_sources/ (op-sqlite builds its files)",
                ));
            }
            for (name, bytes) in app_tree(app, "c_sources", &dir)? {
                // On iOS, op-sqlite's podspec writes this file on `pod install` (`generate_tokenizers_header_file`)
                // from the tokenizer names alone, which the `op-sqlite` line already covers; hashing it would make
                // the value depend on whether `pod install` ran on this machine. Gradle writes no such file and
                // compiles the app's own (`android/build.gradle` 198-207), so on Android it is an input.
                if platform == Platform::Ios && name == "c_sources/tokenizers.h" {
                    continue;
                }
                inputs.insert(format!("app-c-source {name} {}", sha(&bytes)));
            }
        }
    }

    let mut packages = vec![];
    // A symlink in a package may point anywhere inside the workspace (pnpm's store is there), not outside it.
    let workspace = workspace_root(app)?.unwrap_or_else(|| app.to_path_buf());
    for (name, root) in candidates(app, &package)? {
        if !has_native_code(app, &root, platform)? {
            continue;
        }
        let version = version(app, &root)?;
        let (hash, native_files) = native_hash(app, &workspace, &name, &root, platform)?;
        inputs.insert(format!("native {name} {version} {hash}"));
        packages.push(NativePackage { name, version, native_files });
    }

    for Patch { name, file, root } in patches(app, &package)? {
        let base = root.as_deref().unwrap_or(app);
        let path = relative_path(base, &file, "patchedDependencies")?;
        if !path.exists() || !exact(app, base, Path::new(&file))? {
            return Err(fail(format!("patchedDependencies lists {file} for {name}, which does not exist")));
        }
        let wanted = name == "react-native" || packages.iter().any(|p| p.name == name);
        let bytes = match &root {
            // A patch that the workspace root above the app lists: the one read outside the app, and only
            // inside that root.
            Some(root) => {
                let canonical = path.canonicalize().map_err(|error| fail(format!("cannot read the patch {file}: {error}")))?;
                if !canonical.starts_with(root) {
                    return Err(fail(format!(
                        "patchedDependencies of the workspace root {} lists {file}, which is outside the workspace root",
                        sources::path_from(app, root)
                    )));
                }
                if wanted { Some(read(app, &canonical)?) } else { None }
            }
            None if wanted => Some(read_app_file(app, &file, &path)?.1),
            None => None,
        };
        if let Some(bytes) = bytes {
            inputs.insert(format!("patch {name} {}", sha(&bytes)));
        }
    }

    let text: String = inputs.iter().map(|line| format!("{line}\n")).collect();
    let value = sha(text.as_bytes())[..20].to_string();
    Ok(Fingerprint { value, inputs: inputs.into_iter().collect(), packages })
}

fn fail(reason: impl Into<String>) -> BuildError {
    BuildError::Fingerprint { reason: reason.into() }
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn read(app: &Path, path: &Path) -> Result<Vec<u8>, BuildError> {
    std::fs::read(path).map_err(|error| fail(format!("cannot read {}: {error}", sources::display(app, path))))
}

/// The metadata of `path` (links followed); `None` when it does not exist. Any other error is an error.
fn metadata(app: &Path, path: &Path) -> Result<Option<std::fs::Metadata>, BuildError> {
    match std::fs::metadata(path) {
        Ok(found) => Ok(Some(found)),
        Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(None),
        Err(error) => Err(fail(format!("cannot read {}: {error}", sources::display(app, path)))),
    }
}

/// Whether a directory entry exists at `path`, also a symlink whose target is missing (the read rule
/// then refuses it). Any other error is an error.
fn entry_exists(app: &Path, path: &Path) -> Result<bool, BuildError> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(false),
        Err(error) => Err(fail(format!("cannot read {}: {error}", sources::display(app, path)))),
    }
}

fn walk_error(app: &Path, error: &walkdir::Error) -> BuildError {
    let path = error.path().map(|path| sources::display(app, path)).unwrap_or_default();
    let cause = error.io_error().map_or_else(|| "a symlink loop".to_string(), ToString::to_string);
    fail(format!("cannot read {path}: {cause}"))
}

fn read_json(app: &Path, path: &Path) -> Result<serde_json::Value, BuildError> {
    parse_json(app, path, read(app, path)?)
}

fn parse_json(app: &Path, path: &Path, bytes: Vec<u8>) -> Result<serde_json::Value, BuildError> {
    serde_json::from_slice(&bytes).map_err(|error| fail(format!("{} is not valid JSON: {error}", sources::display(app, path))))
}

/// Whether each part of `rel` below `base` is an entry of its directory with exactly that name, as read from the
/// disk. A file system that ignores case (macOS) opens `Android/build.gradle` for `android/build.gradle`, and Linux
/// does not: each lookup of a fixed name passes this check too, so that the value is the same on each host. `.` and
/// `..` are not checked. Not found is `false`; any other error is an error.
fn exact(app: &Path, base: &Path, rel: &Path) -> Result<bool, BuildError> {
    let mut dir = base.to_path_buf();
    for part in rel.components() {
        if let Component::Normal(name) = part {
            let unreadable = |error: std::io::Error| fail(format!("cannot read {}: {error}", sources::display(app, &dir)));
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                    return Ok(false);
                }
                Err(error) => return Err(unreadable(error)),
            };
            let mut found = false;
            for entry in entries {
                if entry.map_err(unreadable)?.file_name() == name {
                    found = true;
                    break;
                }
            }
            if !found {
                return Ok(false);
            }
        }
        dir.push(part);
    }
    Ok(true)
}

/// [`metadata`] of `base/rel`, when [`exact`] finds each part of `rel`; `None` when it does not.
fn exact_metadata(app: &Path, base: &Path, rel: &str) -> Result<Option<std::fs::Metadata>, BuildError> {
    if exact(app, base, Path::new(rel))? { metadata(app, &base.join(rel)) } else { Ok(None) }
}

/// The bytes of `base/rel`, when [`exact`] finds each part of `rel`; else the error of a missing file.
fn read_exact(app: &Path, base: &Path, rel: &str) -> Result<Vec<u8>, BuildError> {
    let path = base.join(rel);
    if !exact(app, base, Path::new(rel))? {
        return Err(fail(format!(
            "cannot read {}: there is no file of this name (the case of each name on the disk must match)",
            sources::display(app, &path)
        )));
    }
    read(app, &path)
}

/// A JSON value as text with sorted keys and no whitespace.
fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<&String, &serde_json::Value> = map.iter().collect();
            let items: Vec<String> =
                sorted.into_iter().map(|(k, v)| format!("{}:{}", serde_json::Value::from(k.as_str()), canonical_json(v))).collect();
            format!("{{{}}}", items.join(","))
        }
        serde_json::Value::Array(items) => format!("[{}]", items.iter().map(canonical_json).collect::<Vec<_>>().join(",")),
        scalar => scalar.to_string(),
    }
}

/// Whether the `op-sqlite.tokenizers` value of the app turns tokenizers on for `platform`, as that platform's
/// build reads it.
///
/// - iOS, `op-sqlite.podspec`: `tokenizers = op_sqlite_config["tokenizers"] || []` (63), then
///   `tokenizers.any?` (123). `null` and `false` give `[]`; a list is on when one item is neither `null` nor
///   `false` (so `[null]` is off); an object is on when it is not empty; any other value has no `any?`, so
///   `pod install` fails.
/// - Android, `android/build.gradle`: `opsqliteConfig["tokenizers"] ? opsqliteConfig["tokenizers"] : []`
///   (103), then `!tokenizers.isEmpty()` (134, 198). Groovy truth: `null`, `false`, `0`, `""`, `[]`, `{}` are
///   off; a non-empty string, list (also `[null]`) or object is on; another number or `true` has no
///   `isEmpty`, so the Gradle build fails.
///
/// # Errors
///
/// A `BuildError::Fingerprint` for a value that makes the platform's build fail.
fn tokenizers_on(value: &serde_json::Value, platform: Platform) -> Result<bool, BuildError> {
    use serde_json::Value;
    let fails = || {
        fail(format!(
            "package.json: op-sqlite.tokenizers is {value}, which the {platform} build of op-sqlite cannot read; give a list of names"
        ))
    };
    match platform {
        Platform::Ios => match value {
            Value::Null | Value::Bool(false) => Ok(false),
            Value::Array(items) => Ok(items.iter().any(|item| !matches!(item, Value::Null | Value::Bool(false)))),
            Value::Object(map) => Ok(!map.is_empty()),
            Value::Bool(true) | Value::Number(_) | Value::String(_) => Err(fails()),
        },
        Platform::Android => match value {
            Value::Null | Value::Bool(false) => Ok(false),
            Value::String(text) => Ok(!text.is_empty()),
            Value::Array(items) => Ok(!items.is_empty()),
            Value::Object(map) => Ok(!map.is_empty()),
            Value::Number(number) if number.as_f64() == Some(0.0) => Ok(false),
            Value::Bool(true) | Value::Number(_) => Err(fails()),
        },
    }
}

/// The canonical root of the package `name` as Node finds it from the directory `from` (the first
/// `<ancestor>/node_modules/<name>/package.json` that is a file, as [`sources::node_package_root`]), with each
/// part of `node_modules/<name>/package.json` in the case of the name on the disk ([`exact`]): on a file system
/// that ignores case, `node_modules/React-Native` is not `react-native`, as on Linux. `None` when no ancestor has it.
///
/// # Errors
///
/// A `BuildError::Fingerprint` when a place cannot be read (an error other than not-found), named as
/// the app shows it.
fn package_root(app: &Path, from: &Path, name: &str) -> Result<Option<PathBuf>, BuildError> {
    let rel = Path::new("node_modules").join(name).join("package.json");
    for dir in from.ancestors() {
        if metadata(app, &dir.join(&rel))?.is_some_and(|m| m.is_file()) && exact(app, dir, &rel)? {
            let candidate = dir.join("node_modules").join(name);
            let root =
                candidate.canonicalize().map_err(|error| fail(format!("cannot read {}: {error}", sources::display(app, &candidate))))?;
            return Ok(Some(root));
        }
    }
    Ok(None)
}

fn version(app: &Path, root: &Path) -> Result<String, BuildError> {
    let file = root.join("package.json");
    read_json(app, &file)?
        .get("version")
        .and_then(serde_json::Value::as_str)
        .filter(|v| !v.is_empty())
        .map(String::from)
        .ok_or_else(|| fail(format!("{} has no version", sources::display(app, &file))))
}

fn hermes_version(app: &Path, react_native: &Path) -> Result<String, BuildError> {
    const VERSION_FILE: &str = "sdks/hermes-engine/version.properties";
    let file = react_native.join(VERSION_FILE);
    let text = String::from_utf8(read_exact(app, react_native, VERSION_FILE)?)
        .map_err(|_| fail(format!("{} is not UTF-8", sources::display(app, &file))))?;
    text.lines()
        .find_map(|line| line.trim().strip_prefix("HERMES_VERSION_NAME="))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| fail(format!("{} has no HERMES_VERSION_NAME", sources::display(app, &file))))
}

/// A file of the app that the fingerprint reads, under the read rule of the web build: its canonical
/// path and its bytes. `import` names it as `package.json` (or the config) lists it.
fn read_app_file(app: &Path, import: &str, path: &Path) -> Result<(PathBuf, Vec<u8>), BuildError> {
    let canonical = sources::check_app_read(app, path).map_err(|refusal| BuildError::FileRefused {
        importer: "package.json".into(),
        import: import.into(),
        path: refusal.path,
        reason: refusal.reason,
    })?;
    if !canonical.is_file() {
        return Err(fail(format!("{} is not a file", sources::display(app, &canonical))));
    }
    let bytes = read(app, &canonical)?;
    Ok((canonical, bytes))
}

/// Each file below the app directory `dir` (links followed), by its path in the app, sorted, with its
/// bytes. Skipped: [`MACHINE`] names, hidden names (no native build reads a dot-file of these directories),
/// `node_modules` (the read rule refuses it) and a tagged cache directory (`CACHEDIR.TAG`: the React Compiler
/// cache, whose entries change with each build). A `build/` directory is not skipped: here it is the app's
/// source. Each file is read under the read rule of the web build.
fn app_tree(app: &Path, import: &str, dir: &Path) -> Result<Vec<(String, Vec<u8>)>, BuildError> {
    let walker = walkdir::WalkDir::new(dir).follow_links(true).into_iter().filter_entry(|entry| {
        let name = entry.file_name().to_string_lossy();
        entry.depth() == 0
            || (!MACHINE.contains(&name.as_ref())
                && name != "node_modules"
                && !name.starts_with('.')
                && !(entry.file_type().is_dir() && crate::react_compiler::cache::is_tagged(entry.path())))
    });
    let mut files = vec![];
    for entry in walker {
        let entry = entry.map_err(|error| walk_error(app, &error))?;
        if entry.file_type().is_file() {
            let (canonical, bytes) = read_app_file(app, import, entry.path())?;
            files.push((sources::display(app, &canonical), bytes));
        }
    }
    files.sort();
    Ok(files)
}

/// The paths of `ferrobase.nativeFiles.<platform>` in the app's `package.json`; none when it is absent.
fn native_files(package: &serde_json::Value, platform: Platform) -> Result<Vec<String>, BuildError> {
    let Some(config) = package.get("ferrobase") else { return Ok(vec![]) };
    let wrong = || fail("package.json: ferrobase.nativeFiles must be { \"ios\": [\"<path in the app>\", …], \"android\": […] }");
    let Some(files) = config.as_object().ok_or_else(wrong)?.get("nativeFiles") else { return Ok(vec![]) };
    let Some(list) = files.as_object().ok_or_else(wrong)?.get(platform.as_str()) else { return Ok(vec![]) };
    list.as_array().ok_or_else(wrong)?.iter().map(|item| item.as_str().map(String::from).ok_or_else(wrong)).collect()
}

/// `listed` as a path below `base` (the app, or the workspace root), or an error when it is no relative path.
fn relative_path(base: &Path, listed: &str, field: &str) -> Result<PathBuf, BuildError> {
    if listed.is_empty() || Path::new(listed).is_absolute() || listed.chars().any(char::is_control) {
        return Err(fail(format!("{field}: {listed:?} is not a path in the app")));
    }
    Ok(base.join(listed))
}

/// The files of one listed native path (a file, or each file below a directory): the name in the input
/// line and the bytes.
fn listed_files(app: &Path, platform: Platform, listed: &str) -> Result<Vec<(String, Vec<u8>)>, BuildError> {
    let field = format!("package.json: ferrobase.nativeFiles.{platform}");
    let path = relative_path(app, listed, &field)?;
    if !path.exists() || !exact(app, app, Path::new(listed))? {
        return Err(fail(format!("{field} lists {listed}, which does not exist")));
    }
    let canonical = sources::check_app_read(app, &path).map_err(|refusal| BuildError::FileRefused {
        importer: "package.json".into(),
        import: listed.into(),
        path: refusal.path,
        reason: refusal.reason,
    })?;
    if canonical.is_dir() {
        return app_tree(app, listed, &canonical);
    }
    let (canonical, bytes) = read_app_file(app, listed, &path)?;
    Ok(vec![(sources::display(app, &canonical), bytes)])
}

/// The pnpm patches of the app: (patched package name, patch file as listed), from `pnpm.patchedDependencies`
/// of `package.json` and `patchedDependencies` of `pnpm-workspace.yaml`.
fn patches(app: &Path, package: &serde_json::Value) -> Result<Vec<Patch>, BuildError> {
    let mut found: Vec<(String, String, Option<PathBuf>)> = vec![];
    for (key, file) in package_patches(package)? {
        found.push((key, file, None));
    }
    let root = workspace_root(app)?;
    if root.as_deref() == Some(app) {
        let workspace = app.join("pnpm-workspace.yaml");
        let (_, bytes) = read_app_file(app, "pnpm-workspace.yaml", &workspace)?;
        let text = String::from_utf8(bytes).map_err(|_| fail("pnpm-workspace.yaml is not UTF-8"))?;
        found.extend(workspace_patches(&text)?.into_iter().map(|(key, file)| (key, file, None)));
    } else if let Some(root) = root {
        // Exactly these two files of the root are read; nothing else outside the app.
        let yaml = root.join("pnpm-workspace.yaml");
        let shown = sources::display(app, &yaml);
        let text = String::from_utf8(read(app, &yaml)?).map_err(|_| fail(format!("{shown} is not UTF-8")))?;
        found.extend(workspace_patches(&text)?.into_iter().map(|(key, file)| (key, file, Some(root.clone()))));
        let manifest = root.join("package.json");
        if entry_exists(app, &manifest)? && exact(app, &root, Path::new("package.json"))? {
            for (key, file) in package_patches(&read_json(app, &manifest)?)? {
                found.push((key, file, Some(root.clone())));
            }
        }
    }
    found
        .into_iter()
        .map(|(key, file, root)| {
            let name = patched_name(&key).ok_or_else(|| fail(format!("patchedDependencies: {key:?} names no package")))?;
            Ok(Patch { name: name.to_string(), file, root })
        })
        .collect()
}

/// One pnpm patch: the patched package's name, the patch file as listed, and the workspace root that
/// lists it (`None`: the app lists it, and the path is in the app).
struct Patch {
    name: String,
    file: String,
    root: Option<PathBuf>,
}

/// The entries of `pnpm.patchedDependencies` of a `package.json`.
fn package_patches(package: &serde_json::Value) -> Result<Vec<(String, String)>, BuildError> {
    let Some(map) = package.get("pnpm").and_then(|pnpm| pnpm.get("patchedDependencies")) else { return Ok(vec![]) };
    let wrong = || fail("package.json: pnpm.patchedDependencies must map package names to patch files");
    map.as_object().ok_or_else(wrong)?.iter().map(|(key, file)| Ok((key.clone(), file.as_str().ok_or_else(wrong)?.to_string()))).collect()
}

/// The pnpm workspace root of the app (canonical), whose `pnpm-workspace.yaml` holds the workspace's
/// `patchedDependencies`: as pnpm finds it, the nearest directory with a `pnpm-workspace.yaml`, from the
/// app directory itself up to the file system root. A `.git` (a nested repository or a submodule) does not
/// stop the search, so the value does not depend on how the code was checked out. `None` when there is none.
fn workspace_root(app: &Path) -> Result<Option<PathBuf>, BuildError> {
    for dir in app.ancestors() {
        if entry_exists(app, &dir.join("pnpm-workspace.yaml"))? && exact(app, dir, Path::new("pnpm-workspace.yaml"))? {
            return Ok(Some(dir.to_path_buf()));
        }
    }
    Ok(None)
}

/// The package name of a `patchedDependencies` key: `name`, `name@version`, `@scope/name@version`.
fn patched_name(key: &str) -> Option<&str> {
    let at = key.char_indices().skip(1).find(|(_, c)| *c == '@').map_or(key.len(), |(i, _)| i);
    let name = &key[..at];
    (sources::package_name(name) == Some(name)).then_some(name)
}

/// The entries of the top-level map `patchedDependencies` of a `pnpm-workspace.yaml`, read with an exact
/// parser of the one form pnpm writes: the key alone on its line, then one `key: value` line for each
/// entry, indented, with plain or quoted scalars. Blank lines and comment lines are allowed. Any other
/// form inside the map is an error.
fn workspace_patches(text: &str) -> Result<Vec<(String, String)>, BuildError> {
    let wrong = |line: &str| {
        fail(format!(
            "pnpm-workspace.yaml: cannot read the patchedDependencies line {:?}; write one `name@version: path` line for each patch",
            line.trim()
        ))
    };
    let mut found = vec![];
    let mut inside = false;
    for line in text.lines() {
        let content = line.trim();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        if !line.starts_with([' ', '\t']) {
            inside = false;
            let key = ["patchedDependencies:", "\"patchedDependencies\":", "'patchedDependencies':"]
                .iter()
                .find_map(|key| line.strip_prefix(key));
            if let Some(rest) = key {
                let rest = rest.trim();
                if !(rest.is_empty() || rest.starts_with('#') || rest == "{}") {
                    return Err(wrong(line));
                }
                inside = rest.is_empty() || rest.starts_with('#');
            }
            continue;
        }
        if !inside {
            continue;
        }
        if line.starts_with('\t') {
            return Err(wrong(line));
        }
        let (key, rest) = yaml_scalar(content).ok_or_else(|| wrong(line))?;
        let value = rest.trim_start().strip_prefix(':').ok_or_else(|| wrong(line))?.trim();
        let (file, tail) = yaml_scalar(value).ok_or_else(|| wrong(line))?;
        if file.is_empty() || !tail.trim().is_empty() {
            return Err(wrong(line));
        }
        found.push((key, file));
    }
    Ok(found)
}

/// One YAML scalar at the start of `text`: quoted ('…' or "…" with no escape), or plain up to `: ` or the
/// end. Returns the scalar and the rest.
fn yaml_scalar(text: &str) -> Option<(String, &str)> {
    let first = text.chars().next()?;
    if first == '\'' || first == '"' {
        let end = text[1..].find(first)? + 1;
        let inner = &text[1..end];
        if first == '"' && inner.contains('\\') {
            return None;
        }
        return Some((inner.to_string(), &text[end + 1..]));
    }
    if "{[&*!|>%@`".contains(first) {
        return None;
    }
    let end = text.find(": ").or_else(|| text.ends_with(':').then(|| text.len() - 1)).unwrap_or(text.len());
    let plain = text[..end].trim_end();
    if plain.contains(" #") {
        return None;
    }
    Some((plain.to_string(), &text[end..]))
}

/// The candidate packages that are installed, by name, with their canonical roots: the app's
/// dependencies, then One's bundled native packages (which win).
fn candidates(app: &Path, package: &serde_json::Value) -> Result<BTreeMap<String, PathBuf>, BuildError> {
    let mut found = BTreeMap::new();
    for field in ["dependencies", "peerDependencies", "devDependencies"] {
        if let Some(deps) = package.get(field).and_then(serde_json::Value::as_object) {
            for name in deps.keys() {
                if let Some(root) = package_root(app, app, name)? {
                    found.insert(name.clone(), root);
                }
            }
        }
    }
    if let Some(one) = package_root(app, app, "one")? {
        for name in bundled_native_packages(app, &one)? {
            let root = package_root(app, &one, &name)?
                .ok_or_else(|| fail(format!("{name}, a native package of One, is not installed; run pnpm install")))?;
            found.insert(name, root);
        }
    }
    Ok(found)
}

/// The names in `const bundledNativePackages = [ '…', … ]` of One's `react-native-config.cjs`, read as
/// text (no JavaScript runs). Any whitespace may stand around `=` and `[`; each item must be a quoted name.
fn bundled_native_packages(app: &Path, one: &Path) -> Result<Vec<String>, BuildError> {
    const NAME: &str = "bundledNativePackages";
    let file = one.join("react-native-config.cjs");
    let shown = sources::display(app, &file);
    let text = String::from_utf8(read_exact(app, one, "react-native-config.cjs")?).map_err(|_| fail(format!("{shown} is not UTF-8")))?;
    let wrong = || fail(format!("{shown} has no list `bundledNativePackages = ['…', …]` of quoted package names; check the One version"));
    // The first place where the name is assigned a list literal.
    let start = text
        .match_indices(NAME)
        .find_map(|(at, _)| {
            let rest = text[at + NAME.len()..].trim_start().strip_prefix('=')?.trim_start();
            rest.strip_prefix('[').map(|list| text.len() - list.len())
        })
        .ok_or_else(wrong)?;
    let end = text[start..].find(']').ok_or_else(wrong)? + start;
    let mut names = vec![];
    for item in text[start..end].split(',').map(str::trim).filter(|item| !item.is_empty()) {
        let quote = item.chars().next().filter(|c| *c == '\'' || *c == '"').ok_or_else(wrong)?;
        let name = item.strip_prefix(quote).and_then(|rest| rest.strip_suffix(quote)).ok_or_else(wrong)?;
        if sources::package_name(name) != Some(name) {
            return Err(wrong());
        }
        names.push(name.to_string());
    }
    Ok(names)
}

/// The regular files directly in a package root (links followed), by name.
fn root_files(app: &Path, root: &Path) -> Result<Vec<(String, PathBuf)>, BuildError> {
    let unreadable = |error: std::io::Error| fail(format!("cannot read {}: {error}", sources::display(app, root)));
    let mut files = vec![];
    for entry in std::fs::read_dir(root).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if metadata(app, &entry.path())?.is_some_and(|m| m.is_file()) {
            files.push((entry.file_name().to_string_lossy().into_owned(), entry.path()));
        }
    }
    Ok(files)
}

fn has_native_code(app: &Path, root: &Path, platform: Platform) -> Result<bool, BuildError> {
    match platform {
        Platform::Ios => Ok(root_files(app, root)?.iter().any(|(name, _)| name.ends_with(".podspec"))),
        Platform::Android => {
            for name in ["android/build.gradle", "android/build.gradle.kts"] {
                if exact_metadata(app, root, name)?.is_some_and(|m| m.is_file()) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

/// The platform that alone builds the files below the top directory `name` of a package ([`PLATFORM_DIRS`], in any
/// case); `None` for another directory.
fn platform_dir(name: &str) -> Option<Platform> {
    PLATFORM_DIRS.iter().find(|(dir, _)| name.eq_ignore_ascii_case(dir)).map(|(_, platform)| *platform)
}

/// The path of a file in a package as an input line names it: relative to the root, with `/`.
fn package_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// The `codegenConfig` of the package in `root` (React Native's codegen reads it): the object as canonical JSON, and
/// the directory of its specs, `jsSrcsDir` without a leading `./` and a trailing `/`. `None` when the package has no
/// `codegenConfig`.
///
/// # Errors
///
/// A `BuildError::Fingerprint` when `jsSrcsDir` is no text, is no relative path below the package (empty, absolute,
/// `..`, a control character), or names no directory with each name in the case of the disk ([`exact`]).
fn codegen_config(app: &Path, root: &Path) -> Result<Option<(String, Option<String>)>, BuildError> {
    let file = root.join("package.json");
    let shown = sources::display(app, &file);
    let Some(config) = read_json(app, &file)?.get("codegenConfig").cloned() else {
        return Ok(None);
    };
    let text = canonical_json(&config);
    let Some(value) = config.get("jsSrcsDir") else {
        return Ok(Some((text, None)));
    };
    let listed = value.as_str().ok_or_else(|| fail(format!("{shown}: codegenConfig.jsSrcsDir is not a text")))?;
    let dir = listed.trim_start_matches("./").trim_end_matches('/');
    let inside = !dir.is_empty()
        && !dir.chars().any(char::is_control)
        && Path::new(dir).components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if !inside {
        return Err(fail(format!("{shown}: codegenConfig.jsSrcsDir {listed:?} is not a path in the package")));
    }
    if !exact_metadata(app, root, dir)?.is_some_and(|m| m.is_dir()) {
        return Err(fail(format!("{shown}: codegenConfig.jsSrcsDir lists {dir}, which does not exist")));
    }
    Ok(Some((text, Some(dir.to_string()))))
}

/// Refuses a symlink of a package whose target is outside the workspace (`workspace`: the pnpm workspace root, or
/// the app): the fingerprint reads no file outside it.
fn check_link(app: &Path, workspace: &Path, link: &Path) -> Result<(), BuildError> {
    let target = link.canonicalize().map_err(|error| fail(format!("cannot read {}: {error}", sources::display(app, link))))?;
    if target.starts_with(workspace) {
        return Ok(());
    }
    Err(fail(format!(
        "{} is a symlink to {}, which is outside the workspace {}; the fingerprint reads no file there",
        sources::display(app, link),
        target.display(),
        workspace.display()
    )))
}

/// The SHA-256 over the native files of a package for the platform, in the order of their paths in the
/// package (each: the path, a zero byte, the SHA-256 of the contents), and the number of files.
fn native_hash(app: &Path, workspace: &Path, package: &str, root: &Path, platform: Platform) -> Result<(String, usize), BuildError> {
    // op-sqlite's Gradle build copies the app's `c_sources/` here when tokenizers are on
    // (`android/build.gradle` 199-205: `destDir = file("$buildscript.sourceFile.parentFile/c_sources")`). The
    // files are inputs already as the app's `c_sources` lines; the copy exists only after a Gradle build.
    let gradle_copy = (package == "@op-engineering/op-sqlite").then(|| root.join("android/c_sources"));
    let codegen = codegen_config(app, root)?;
    let codegen_dir = codegen.as_ref().and_then(|(_, dir)| dir.as_deref()).map(|dir| format!("{dir}/"));

    // Each file of the package, links followed (walkdir stops a link loop with an error), by its path in the package.
    let mut files: Vec<(String, PathBuf)> = vec![];
    let walker = walkdir::WalkDir::new(root)
        .min_depth(1)
        .follow_links(true)
        .into_iter()
        .filter_entry(|entry| !skipped(root, entry.path()) && gradle_copy.as_deref() != Some(entry.path()));
    for entry in walker {
        let entry = entry.map_err(|error| walk_error(app, &error))?;
        if entry.path_is_symlink() {
            check_link(app, workspace, entry.path())?;
        }
        if entry.file_type().is_file() {
            files.push((package_path(root, entry.path()), entry.into_path()));
        }
    }
    // A JSON or properties file is a native input only beside native files (a config that the native build reads).
    let native_parents: BTreeSet<&str> = files
        .iter()
        .filter(|(name, _)| native_kind(file_name(name)).is_some())
        .map(|(name, _)| name.rsplit_once('/').map_or("", |(parent, _)| parent))
        .collect();
    let mut named: Vec<&(String, PathBuf)> = vec![];
    for file in &files {
        let name = file.0.as_str();
        let (parent, base) = name.rsplit_once('/').unwrap_or(("", name));
        let only = if codegen_dir.as_deref().is_some_and(|dir| name.starts_with(dir)) {
            // React Native's codegen writes native code for both platforms from these specs.
            None
        } else if let Some(kind) = native_kind(base) {
            kind
        } else {
            let config = Path::new(base).extension().is_some_and(|x| x == "json" || x == "properties")
                && native_parents.contains(parent)
                && !(parent.is_empty() && base == "package.json")
                && !base.starts_with("tsconfig");
            if !config {
                continue;
            }
            None
        };
        // A file below a platform's own directory belongs to that platform, whatever its kind.
        let top = name.split_once('/').map(|(top, _)| top);
        let only = top.and_then(platform_dir).or(only);
        if only.is_none_or(|p| p == platform) {
            named.push(file);
        }
    }
    // The order of a directory read depends on the file system (APFS sorts, ext4 does not): sort by the path.
    named.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (name, path) in &named {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(read(app, path)?));
    }
    // The `codegenConfig` object of `package.json` (codegen reads its name, type and options): not a file of its own.
    if let Some((config, _)) = &codegen {
        hasher.update("package.json#codegenConfig");
        hasher.update([0]);
        hasher.update(Sha256::digest(config.as_bytes()));
    }
    let hash: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((hash, named.len()))
}

/// The last part of a path in a package.
fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}
