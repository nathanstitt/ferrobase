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
//!   the Android manifest from it;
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
//! - `native <name> <version> <hash>` for each package that React Native autolinks for the platform;
//! - `native-app-name <name as JSON>`: the name under which the bundle registers the app, from the function
//!   that `build-native` uses. The binary starts the component of that name, so a new name needs a new binary.
//!
//! No line holds an absolute path, a time or a fact of the machine.
//!
//! Known gaps: a package's own `react-native.config.js` is not read (it is JavaScript, and the build runs
//! none). Such a file can turn the linking of a platform off, or point it at other source directories;
//! the fingerprint then still follows the rules above. A file that a build script reads from outside the
//! native directories, the codegen specs and the build files is not an input either:
//! `src/featureFlags/staticFlags.json` of react-native-worklets and react-native-reanimated (Gradle and
//! `worklets_utils.rb` read it). A new version of the package, or a pnpm patch of it, changes the value.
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

/// The output directories of Gradle, CMake, CocoaPods and SwiftPM: no inputs of a package where those tools write
/// them, directly in the package root or directly in one of its native directories (`build/`, `android/build/`,
/// `ios/build/`, `ReactAndroid/build/`). Deeper down such a name is a source directory (React Native's
/// `ReactAndroid/src/main/java/com/facebook/react/common/build/`) and its files are inputs. (The app's own trees
/// keep them: op-sqlite compiles every `*.cpp` and `*.h` below `c_sources/`.)
const BUILD_OUTPUT: [&str; 5] = ["build", ".cxx", ".gradle", ".build", "Pods"];

/// The state of editors and of the machine: never inputs, anywhere.
const MACHINE: [&str; 4] = [".DS_Store", "xcuserdata", ".idea", "local.properties"];

/// The Vite config files that One reads.
const VITE_CONFIGS: [&str; 6] =
    ["vite.config.ts", "vite.config.mts", "vite.config.cts", "vite.config.js", "vite.config.mjs", "vite.config.cjs"];

/// The native source directories at the root of a package, and the platform that compiles each (`None`: both).
/// Each file below one is an input of that platform. The names come from the podspecs (`source_files`) and the
/// Gradle and CMake files of the packages of the fixture and of the example: `ios/`, `cpp/`, `android/` (most),
/// `apple/` (react-native-worklets, react-native-reanimated, react-native-gesture-handler), `Common/` (worklets,
/// reanimated), `common/` (react-native-screens), `shared/` (gesture-handler), `nitrogen/` (Nitro modules), and
/// React Native's own `React/`, `ReactApple/`, `Libraries/` (iOS), `ReactAndroid/` and `ReactCommon/`. A name
/// matches in any case, read from the disk, on each host.
const NATIVE_DIRS: [(&str, Option<Platform>); 12] = [
    ("ios", Some(Platform::Ios)),
    ("apple", Some(Platform::Ios)),
    ("React", Some(Platform::Ios)),
    ("ReactApple", Some(Platform::Ios)),
    ("Libraries", Some(Platform::Ios)),
    ("android", Some(Platform::Android)),
    ("ReactAndroid", Some(Platform::Android)),
    ("cpp", None),
    ("common", None),
    ("shared", None),
    ("nitrogen", None),
    ("ReactCommon", None),
];

/// The entry of [`NATIVE_DIRS`] for a directory name at the root of a package, in any case.
fn native_dir(name: &str) -> Option<Option<Platform>> {
    NATIVE_DIRS.iter().find(|(dir, _)| name.eq_ignore_ascii_case(dir)).map(|(_, platform)| *platform)
}

/// Whether a file with this name, at any depth of a package outside its native directories, is a build file of
/// `platform`: CocoaPods files (`*.podspec`, `*.rb`: podspecs `require_relative` a `scripts/*.rb`), Gradle files,
/// and CMake files (both platforms compile with CMake files from other directories).
fn build_file_for(name: &str, platform: Platform) -> bool {
    let both = name == "CMakeLists.txt" || Path::new(name).extension().is_some_and(|x| x == "cmake");
    let own = match platform {
        Platform::Ios => [".podspec", ".rb"].iter().any(|x| name.ends_with(x)),
        Platform::Android => [".gradle", ".kts"].iter().any(|x| name.ends_with(x)),
    };
    both || own
}

/// Whether the entry `path` of the package in `root` is skipped: a [`MACHINE`] name, a `.vxrn.original` copy and an
/// installed `node_modules` anywhere, and a [`BUILD_OUTPUT`] directory where the build tools write it.
fn skipped(root: &Path, path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    if MACHINE.contains(&name.as_ref()) || name.ends_with(".vxrn.original") || name == "node_modules" {
        return true;
    }
    if !BUILD_OUTPUT.contains(&name.as_ref()) {
        return false;
    }
    let parts: Vec<_> = path.strip_prefix(root).map(|rel| rel.components().collect()).unwrap_or_default();
    match parts.as_slice() {
        [_] => true,
        [top, _] => native_dir(&top.as_os_str().to_string_lossy()).is_some(),
        _ => false,
    }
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
/// A package's hash covers each file below its native directories of the platform ([`NATIVE_DIRS`]: for example
/// `ios/` and `apple/` for iOS, `android/` for Android, `cpp/` and `Common/` for both; a directory name matches in
/// any case, on each host), its build files at any depth ([`build_file_for`]: for iOS `*.podspec` and `*.rb`, for
/// Android `*.gradle` and `*.kts`, for both `*.cmake` and `CMakeLists.txt`), its root `*.json` files (not
/// `package.json` or `tsconfig*.json`), and for both platforms each file below `codegenConfig.jsSrcsDir` of its
/// `package.json` (React Native's codegen writes native code from these specs). Build output ([`BUILD_OUTPUT`]) is
/// skipped only directly in the package root or in a native directory.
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

    for name in VITE_CONFIGS {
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
    for (name, root) in candidates(app, &package)? {
        if !has_native_code(app, &root, platform)? {
            continue;
        }
        let version = version(app, &root)?;
        let (hash, native_files) = native_hash(app, &name, &root, platform)?;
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

/// Whether a file of a package outside its native directories is a native input for `platform`: a build file at
/// any depth ([`build_file_for`]), or a `*.json` file at the root (not `package.json` or `tsconfig*.json`).
fn package_file_for(name: &str, depth: usize, platform: Platform) -> bool {
    let root_json =
        depth == 1 && Path::new(name).extension().is_some_and(|x| x == "json") && name != "package.json" && !name.starts_with("tsconfig");
    root_json || build_file_for(name, platform)
}

/// The regular files directly in a package root, by name.
fn root_files(app: &Path, root: &Path) -> Result<Vec<(String, PathBuf)>, BuildError> {
    let unreadable = |error: std::io::Error| fail(format!("cannot read {}: {error}", sources::display(app, root)));
    let mut files = vec![];
    for entry in std::fs::read_dir(root).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if entry.file_type().map_err(unreadable)?.is_file() {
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

/// The native directories of `platform` directly in a package root (links followed), by [`NATIVE_DIRS`], with the
/// name on the disk. A lookup of `root.join("common")` finds `Common/` on a file system that ignores case (macOS)
/// and not on Linux, and it names the files `common/…` on macOS: the value then depends on the host. A read of the
/// directory gives the same entries, with the same names, on each host.
fn native_dirs(app: &Path, root: &Path, platform: Platform) -> Result<Vec<PathBuf>, BuildError> {
    let unreadable = |error: std::io::Error| fail(format!("cannot read {}: {error}", sources::display(app, root)));
    let mut dirs = vec![];
    for entry in std::fs::read_dir(root).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let wanted = native_dir(&entry.file_name().to_string_lossy()).is_some_and(|only| only.is_none_or(|p| p == platform));
        if wanted && metadata(app, &entry.path())?.is_some_and(|m| m.is_dir()) {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// The path of a file in a package as an input line names it: relative to the root, with `/`.
fn package_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// The directory of the codegen specs of the package in `root`: `codegenConfig.jsSrcsDir` of its `package.json`,
/// without a leading `./` and a trailing `/`; `None` when the package has no `codegenConfig` or no `jsSrcsDir`.
///
/// # Errors
///
/// A `BuildError::Fingerprint` when the value is no text, is no relative path below the package (empty, absolute,
/// `..`, a control character), or names no directory with each name in the case of the disk ([`exact`]).
fn codegen_dir(app: &Path, root: &Path) -> Result<Option<String>, BuildError> {
    let file = root.join("package.json");
    let shown = sources::display(app, &file);
    let Some(value) = read_json(app, &file)?.get("codegenConfig").and_then(|config| config.get("jsSrcsDir")).cloned() else {
        return Ok(None);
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
    Ok(Some(dir.to_string()))
}

/// The SHA-256 over the native files of a package for the platform, in the order of their paths in the
/// package (each: the path, a zero byte, the SHA-256 of the contents), and the number of files.
fn native_hash(app: &Path, package: &str, root: &Path, platform: Platform) -> Result<(String, usize), BuildError> {
    // op-sqlite's Gradle build copies the app's `c_sources/` here when tokenizers are on
    // (`android/build.gradle` 199-205: `destDir = file("$buildscript.sourceFile.parentFile/c_sources")`). The
    // files are inputs already as the app's `c_sources` lines; the copy exists only after a Gradle build.
    let gradle_copy = (package == "@op-engineering/op-sqlite").then(|| root.join("android/c_sources"));
    let mut named: Vec<(String, PathBuf)> = vec![];
    for top in native_dirs(app, root, platform)? {
        let walker = walkdir::WalkDir::new(&top)
            .into_iter()
            .filter_entry(|entry| !skipped(root, entry.path()) && gradle_copy.as_deref() != Some(entry.path()));
        for entry in walker {
            let entry = entry.map_err(|error| walk_error(app, &error))?;
            if entry.file_type().is_file() {
                named.push((package_path(root, entry.path()), entry.into_path()));
            }
        }
    }
    // The rest of the package, without its native directories (of each platform: a file in android/ is no iOS
    // input): build files at any depth, JSON files at the root.
    let walker = walkdir::WalkDir::new(root).min_depth(1).into_iter().filter_entry(|entry| {
        !skipped(root, entry.path()) && !(entry.depth() == 1 && native_dir(&entry.file_name().to_string_lossy()).is_some())
    });
    for entry in walker {
        let entry = entry.map_err(|error| walk_error(app, &error))?;
        if entry.file_type().is_file() && package_file_for(&entry.file_name().to_string_lossy(), entry.depth(), platform) {
            named.push((package_path(root, entry.path()), entry.into_path()));
        }
    }
    // React Native's codegen writes native code for both platforms from the specs below `codegenConfig.jsSrcsDir`.
    if let Some(dir) = codegen_dir(app, root)? {
        let walker = walkdir::WalkDir::new(root.join(&dir)).into_iter().filter_entry(|entry| !skipped(root, entry.path()));
        for entry in walker {
            let entry = entry.map_err(|error| walk_error(app, &error))?;
            if entry.file_type().is_file() {
                named.push((package_path(root, entry.path()), entry.into_path()));
            }
        }
    }
    named.sort();
    // A file can be both a build file and below the codegen directory: one input.
    named.dedup_by(|a, b| a.0 == b.0);
    let mut hasher = Sha256::new();
    for (name, path) in &named {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(read(app, path)?));
    }
    let hash: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((hash, named.len()))
}
