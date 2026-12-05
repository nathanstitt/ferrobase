//! The runtime fingerprint of an app binary, one for each platform: a hash of what the binary's native
//! code depends on. A bundle runs in a binary only when both have the same fingerprint (and bytecode
//! version), so the value changes on a native change and stays on a JavaScript-only change.
//!
//! The inputs are lines of text, sorted, and the value is the first 20 hex characters of the SHA-256 of
//! the lines (each with a line feed):
//!
//! - `platform <ios|android>`, `hermes-bytecode-version <n>`;
//! - `react-native <version>` and `hermes-engine <HERMES_VERSION_NAME>` (from React Native's
//!   `sdks/hermes-engine/version.properties`);
//! - `app-config vite.config.ts <sha256>`: One writes Info.plist and the Android manifest from it;
//! - `app-native-file <path in the app> <sha256>` for each file that the app's `package.json` lists in
//!   `ferrobase.nativeFiles.<platform>`;
//! - `native <name> <version> <hash>` for each package that React Native autolinks for the platform.
//!
//! No line holds an absolute path, a time or a fact of the machine.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::BuildError;
use crate::native::Platform;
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

/// Directories of build output and installs inside a package's native directories: never inputs.
const SKIPPED: [&str; 4] = ["build", ".cxx", ".gradle", "node_modules"];

/// Computes the fingerprint of the app in `app` for `platform`, with the Hermes bytecode version that the
/// binary runs.
///
/// The packages are the app's `dependencies` and `devDependencies` and the `bundledNativePackages` of
/// One's `react-native-config.cjs` (resolved from One, as React Native's autolinking does; such an entry
/// wins over the app's own), each found as Node finds it. A package has native code for iOS when it has
/// a root `*.podspec`, for Android when it has `android/build.gradle` or `android/build.gradle.kts`. A
/// dependency that is not installed is not linked, so it is no input.
///
/// # Errors
///
/// - `BuildError::AppDir` when the app directory cannot be read;
/// - `BuildError::Fingerprint` when `package.json` cannot be read or `ferrobase.nativeFiles` has
///   another form, a listed file does not exist, React Native or its Hermes version is not installed,
///   One's config does not have the expected form, a package of One's list is not installed, or a file
///   cannot be read;
/// - `BuildError::FileRefused` when `vite.config.ts` or a listed file is outside the app, under
///   `node_modules` or hidden (the read rule of the web build).
pub fn fingerprint(app: &Path, platform: Platform, bytecode_version: u32) -> Result<Fingerprint, BuildError> {
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    let package = read_json(&app, &app.join("package.json"))?;

    let mut inputs = BTreeSet::new();
    inputs.insert(format!("platform {platform}"));
    inputs.insert(format!("hermes-bytecode-version {bytecode_version}"));

    let react_native = package_root(&app, "react-native")
        .ok_or_else(|| fail("react-native is not installed in the app's node_modules; run pnpm install"))?;
    inputs.insert(format!("react-native {}", version(&app, &react_native)?));
    inputs.insert(format!("hermes-engine {}", hermes_version(&app, &react_native)?));

    let config = app.join("vite.config.ts");
    if config.symlink_metadata().is_ok() {
        let file = read_app_file(&app, "vite.config.ts", &config)?;
        inputs.insert(format!("app-config vite.config.ts {}", hex(&Sha256::digest(&file))));
    }
    for listed in native_files(&package, platform)? {
        let (name, bytes) = listed_file(&app, platform, &listed)?;
        inputs.insert(format!("app-native-file {name} {}", hex(&Sha256::digest(&bytes))));
    }

    let mut packages = vec![];
    for (name, root) in candidates(&app, &package)? {
        if !has_native_code(&root, platform) {
            continue;
        }
        let version = version(&app, &root)?;
        let (hash, native_files) = native_hash(&app, &root, platform)?;
        inputs.insert(format!("native {name} {version} {hash}"));
        packages.push(NativePackage { name, version, native_files });
    }

    let text: String = inputs.iter().map(|line| format!("{line}\n")).collect();
    let value = hex(&Sha256::digest(text.as_bytes()))[..20].to_string();
    Ok(Fingerprint { value, inputs: inputs.into_iter().collect(), packages })
}

fn fail(reason: impl Into<String>) -> BuildError {
    BuildError::Fingerprint { reason: reason.into() }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn read(app: &Path, path: &Path) -> Result<Vec<u8>, BuildError> {
    std::fs::read(path).map_err(|error| fail(format!("cannot read {}: {error}", sources::display(app, path))))
}

fn read_json(app: &Path, path: &Path) -> Result<serde_json::Value, BuildError> {
    let bytes = read(app, path)?;
    serde_json::from_slice(&bytes).map_err(|error| fail(format!("{} is not valid JSON: {error}", sources::display(app, path))))
}

/// The canonical root of the package `name` as Node finds it from the directory `from`: the first
/// `<ancestor>/node_modules/<name>` with a `package.json`.
fn package_root(from: &Path, name: &str) -> Option<PathBuf> {
    from.ancestors()
        .map(|dir| dir.join("node_modules").join(name))
        .find(|dir| dir.join("package.json").is_file())
        .and_then(|dir| dir.canonicalize().ok())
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
    let file = react_native.join("sdks/hermes-engine/version.properties");
    let text = String::from_utf8(read(app, &file)?).map_err(|_| fail(format!("{} is not UTF-8", sources::display(app, &file))))?;
    text.lines()
        .find_map(|line| line.trim().strip_prefix("HERMES_VERSION_NAME="))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| fail(format!("{} has no HERMES_VERSION_NAME", sources::display(app, &file))))
}

/// The bytes of a file of the app that the fingerprint reads, under the read rule of the web build.
fn read_app_file(app: &Path, import: &str, path: &Path) -> Result<Vec<u8>, BuildError> {
    let canonical = sources::check_app_read(app, path).map_err(|refusal| BuildError::FileRefused {
        importer: "package.json".into(),
        import: import.into(),
        path: refusal.path,
        reason: refusal.reason,
    })?;
    if !canonical.is_file() {
        return Err(fail(format!("{} is not a file", sources::display(app, &canonical))));
    }
    read(app, &canonical)
}

/// The paths of `ferrobase.nativeFiles.<platform>` in the app's `package.json`; none when it is absent.
fn native_files(package: &serde_json::Value, platform: Platform) -> Result<Vec<String>, BuildError> {
    let Some(config) = package.get("ferrobase") else { return Ok(vec![]) };
    let wrong = || fail("package.json: ferrobase.nativeFiles must be { \"ios\": [\"<path in the app>\", …], \"android\": […] }");
    let Some(files) = config.as_object().ok_or_else(wrong)?.get("nativeFiles") else { return Ok(vec![]) };
    let Some(list) = files.as_object().ok_or_else(wrong)?.get(platform.as_str()) else { return Ok(vec![]) };
    list.as_array().ok_or_else(wrong)?.iter().map(|item| item.as_str().map(String::from).ok_or_else(wrong)).collect()
}

/// The name in the input line and the bytes of one listed native file.
fn listed_file(app: &Path, platform: Platform, listed: &str) -> Result<(String, Vec<u8>), BuildError> {
    let field = format!("package.json: ferrobase.nativeFiles.{platform}");
    if listed.is_empty() || Path::new(listed).is_absolute() || listed.chars().any(char::is_control) {
        return Err(fail(format!("{field}: {listed:?} is not a path in the app")));
    }
    let path = app.join(listed);
    if !path.exists() {
        return Err(fail(format!("{field} lists {listed}, which does not exist")));
    }
    let bytes = read_app_file(app, listed, &path)?;
    let canonical = path.canonicalize().map_err(|error| fail(format!("cannot read {listed}: {error}")))?;
    Ok((sources::display(app, &canonical), bytes))
}

/// The candidate packages that are installed, by name, with their canonical roots: the app's
/// dependencies, then One's bundled native packages (which win).
fn candidates(app: &Path, package: &serde_json::Value) -> Result<BTreeMap<String, PathBuf>, BuildError> {
    let mut found = BTreeMap::new();
    for field in ["dependencies", "devDependencies"] {
        if let Some(deps) = package.get(field).and_then(serde_json::Value::as_object) {
            for name in deps.keys() {
                if let Some(root) = package_root(app, name) {
                    found.insert(name.clone(), root);
                }
            }
        }
    }
    if let Some(one) = package_root(app, "one") {
        for name in bundled_native_packages(app, &one)? {
            let root = package_root(&one, &name)
                .ok_or_else(|| fail(format!("{name}, a native package of One, is not installed; run pnpm install")))?;
            found.insert(name, root);
        }
    }
    Ok(found)
}

/// The names in `const bundledNativePackages = [ '…', … ]` of One's `react-native-config.cjs`, read as
/// text (no JavaScript runs). Each item must be a quoted name.
fn bundled_native_packages(app: &Path, one: &Path) -> Result<Vec<String>, BuildError> {
    let file = one.join("react-native-config.cjs");
    let shown = sources::display(app, &file);
    let text = String::from_utf8(read(app, &file)?).map_err(|_| fail(format!("{shown} is not UTF-8")))?;
    let wrong = || fail(format!("{shown} has no list `bundledNativePackages = ['…', …]` of quoted package names; check the One version"));
    let start = text.find("bundledNativePackages = [").ok_or_else(wrong)? + "bundledNativePackages = [".len();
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

fn has_native_code(root: &Path, platform: Platform) -> bool {
    match platform {
        Platform::Ios => root_podspecs(root).is_ok_and(|specs| !specs.is_empty()),
        Platform::Android => root.join("android/build.gradle").is_file() || root.join("android/build.gradle.kts").is_file(),
    }
}

fn root_podspecs(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut specs = vec![];
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.path().extension().is_some_and(|x| x == "podspec") {
            specs.push(entry.path());
        }
    }
    Ok(specs)
}

/// The SHA-256 over the native files of a package for the platform, in the order of their paths in the
/// package (each: the path, a zero byte, the SHA-256 of the contents), and the number of files.
fn native_hash(app: &Path, root: &Path, platform: Platform) -> Result<(String, usize), BuildError> {
    let unreadable = |error: &dyn std::fmt::Display| fail(format!("cannot read {}: {error}", sources::display(app, root)));
    let (mut files, dirs) = match platform {
        Platform::Ios => (root_podspecs(root).map_err(|e| unreadable(&e))?, ["ios", "cpp", "common", "nitrogen"]),
        Platform::Android => (vec![], ["android", "cpp", "common", "nitrogen"]),
    };
    for dir in dirs {
        let top = root.join(dir);
        if !top.is_dir() {
            continue;
        }
        let walker = walkdir::WalkDir::new(&top).into_iter().filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            !SKIPPED.contains(&name.as_ref()) && !name.ends_with(".vxrn.original")
        });
        for entry in walker {
            let entry = entry.map_err(|e| unreadable(&e))?;
            if entry.file_type().is_file() {
                files.push(entry.into_path());
            }
        }
    }
    let mut named: Vec<(String, PathBuf)> =
        files.into_iter().map(|path| (path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/"), path)).collect();
    named.sort();
    let mut hasher = Sha256::new();
    for (name, path) in &named {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(read(app, path)?));
    }
    Ok((hex(&hasher.finalize()), named.len()))
}
