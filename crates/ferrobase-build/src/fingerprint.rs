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
//!   covers each file of the package that is not on the deny list (JavaScript, `package.json`, Markdown, licence
//!   text), its codegen specs and its `codegenConfig` (see [`fingerprint`]);
//! - `native-app-name <name as JSON>`: the name under which the bundle registers the app, from the function
//!   that `build-native` uses. The binary starts the component of that name, so a new name needs a new binary;
//! - iOS, when the app's One has a catalog of feature groups: `ios-link-set groups=[…] frameworks=[…]` (each list
//!   as JSON), One's iOS link set (`native::link_set`). In a release binary One's pod links only these groups. For
//!   the binary ([`fingerprint`]) the set is the app's `ios/one-link-set.json`, which `one prebuild` writes and the
//!   pod reads; with no file the value is not known ([`BuildError::IosLinkSetMissing`]). A debug binary
//!   ([`debug_fingerprint`]) links every group: its line is `ios-link-set all`. For an update
//!   ([`update_fingerprint`]) it is the set of its own bundle. So an update that uses another set of groups than the
//!   binary links has another value. Android has no link set.
//!
//! No line holds an absolute path, a time or a fact of the machine.
//!
//! Known gaps: a package's own `react-native.config.js` is not read (it is JavaScript, and the build runs
//! none). Such a file can turn the linking of a platform off, or point it at other source directories;
//! the fingerprint then still follows the rules above. A JavaScript file that a native build script reads is not an
//! input; a new version of the package, or a pnpm patch of it, changes the value.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::BuildError;
use crate::native::link_set::{IosLinkSet, OneLinkFiles, binary_link_set};
use crate::native::{self, Platform};
use crate::sources;

/// The most directories below a package root that the walk of a package enters (links included).
pub const FINGERPRINT_MAX_DEPTH: usize = 64;

/// The most entries (files and links) that the walk of one package reads. One 2.24.0, the largest package of the
/// fixture, has about 16 000 files.
pub const FINGERPRINT_MAX_FILES: usize = 50_000;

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

/// A package that Node finds from the app ([`installed_package`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPackage {
    /// The canonical root of the package.
    pub root: PathBuf,
    /// The version in its `package.json`.
    pub version: String,
}

/// The root and the version of the package `name` as Node finds it from `app` (the first
/// `<ancestor>/node_modules/<name>/package.json` that is a file); `None` when it is not installed.
///
/// # Errors
///
/// A [`BuildError::Io`] when a place cannot be read (an error other than not-found); a `BuildError::Fingerprint` when
/// the package's `package.json` is not JSON or has no version.
pub fn installed_package(app: &Path, name: &str) -> Result<Option<InstalledPackage>, BuildError> {
    let root = sources::node_package_root(app, name).map_err(|(path, source)| BuildError::Io { action: "read", path, source })?;
    let Some(root) = root else { return Ok(None) };
    let version = version(app, &root)?;
    Ok(Some(InstalledPackage { root, version }))
}

/// The output directories of Gradle and CocoaPods that have no dot ([`is_build_output`]). (`.cxx/`, `.gradle/` and
/// `.build/` are hidden names, skipped anywhere; `DerivedData/` is skipped anywhere. The app's own trees keep build
/// names: op-sqlite compiles every `*.cpp` and `*.h` below `c_sources/`.)
const BUILD_OUTPUT: [&str; 2] = ["build", "Pods"];

/// The state of editors, IDEs and the machine that has no dot: never inputs, anywhere (a hidden name is skipped too).
const MACHINE: [&str; 2] = ["xcuserdata", "local.properties"];

/// The Vite config files that One reads.
const VITE_CONFIGS: [&str; 6] =
    ["vite.config.ts", "vite.config.mts", "vite.config.cts", "vite.config.js", "vite.config.mjs", "vite.config.cjs"];

/// The app's own React Native config files, which React Native's autolinking reads.
const REACT_NATIVE_CONFIGS: [&str; 4] =
    ["react-native.config.js", "react-native.config.cjs", "react-native.config.mjs", "react-native.config.ts"];

/// Extensions (in any case) of files that only the iOS build reads, outside a platform directory.
const IOS_EXTENSIONS: [&str; 13] =
    ["swift", "m", "mm", "podspec", "rb", "xcprivacy", "plist", "xib", "storyboard", "metal", "modulemap", "xcconfig", "pbxproj"];
/// Extensions (in any case) of files that only the Android build reads, outside a platform directory.
const ANDROID_EXTENSIONS: [&str; 9] = ["kt", "kts", "java", "gradle", "aar", "jar", "so", "aidl", "pro"];

/// Extensions (in any case) of JavaScript and TypeScript sources, their maps and Flow declarations: no inputs, except
/// the codegen specs.
const SCRIPT_EXTENSIONS: [&str; 10] = ["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "map", "flow"];
/// Extensions (in any case) of Markdown text: no inputs.
const MARKDOWN_EXTENSIONS: [&str; 3] = ["md", "markdown", "mdx"];
/// The names (in any case) of licence and document texts: no inputs. A name matches when its part before the first
/// `.`, `-` or `_` is one of these (`LICENSE`, `LICENSE.txt`, `LICENSE-THIRD-PARTY.txt`, `README`, `CHANGELOG`; not
/// `LicenseChecker.java`).
const TEXT_NAMES: [&str; 5] = ["LICENSE", "LICENCE", "COPYING", "README", "CHANGELOG"];

/// Directories of native sources in which a `build` or `Pods` directory is source, not build output: Java and Kotlin
/// package names, and C and C++ trees (`src/main/cpp/build/`, `src/main/jni/build/`, `ios/vendor/build/`).
const SOURCE_ROOTS: [&str; 5] = ["java", "kotlin", "cpp", "jni", "vendor"];

/// The top directories of each package whose files only one platform builds, whatever their kind (a `.cpp` file
/// below `android/` is an Android source). A name matches in any case, read from the disk.
const PLATFORM_DIRS: [(&str, Platform); 4] =
    [("ios", Platform::Ios), ("apple", Platform::Ios), ("android", Platform::Android), ("ReactAndroid", Platform::Android)];
/// The top directories that are iOS directories in `react-native` itself only: in another package such a name holds
/// code of both platforms.
const REACT_NATIVE_IOS_DIRS: [&str; 3] = ["React", "ReactApple", "Libraries"];

/// Whether a name is skipped wherever it is: a hidden name (`.gradle`, `.cxx`, `.idea`, `.project`, `.settings`,
/// `.externalNativeBuild`, `.DS_Store`, a `.*.swp` file), a [`MACHINE`] name, `node_modules`, `DerivedData`, an IDE
/// module file (`*.iml`), an editor or patch copy (`*~`, `*.orig`, `*.bak`, `*.rej`) and a `.vxrn.original` copy.
fn skipped_name(name: &str) -> bool {
    name.starts_with('.')
        || MACHINE.contains(&name)
        || name == "node_modules"
        || name == "DerivedData"
        || name.ends_with(".iml")
        || name.ends_with('~')
        || [".orig", ".bak", ".rej", ".vxrn.original"].iter().any(|end| name.ends_with(end))
}

/// The extension of a name, in lower case (`None` for no extension).
fn lower_extension(name: &str) -> Option<String> {
    Path::new(name).extension().and_then(|x| x.to_str()).map(str::to_ascii_lowercase)
}

/// What the walk of one package needs to know of it.
struct PackageRules<'a> {
    /// The package is `react-native` ([`REACT_NATIVE_IOS_DIRS`]).
    react_native: bool,
    /// The codegen directories (`""` for the package root); empty with no `codegenConfig`.
    codegen: &'a [String],
}

impl PackageRules<'_> {
    /// The platform whose own top directory holds the entry `rel`, if any.
    fn platform_dir(&self, rel: &str) -> Option<Platform> {
        let top = rel.split_once('/').map(|(top, _)| top)?;
        if self.react_native && REACT_NATIVE_IOS_DIRS.iter().any(|dir| top.eq_ignore_ascii_case(dir)) {
            return Some(Platform::Ios);
        }
        PLATFORM_DIRS.iter().find(|(dir, _)| top.eq_ignore_ascii_case(dir)).map(|(_, platform)| *platform)
    }

    /// Whether the directory `rel` is build output of Gradle or CocoaPods: a [`BUILD_OUTPUT`] name at the package root
    /// or one level below it (`build/`, `android/build/`, `cpp/build/`: where Gradle, CMake and CocoaPods write for the
    /// package), or at any depth below a platform directory (`android/app/build/`, `ReactAndroid/hermes-engine/build/`)
    /// but not inside a native source root ([`SOURCE_ROOTS`]), where it is a package name or a source directory (React
    /// Native's `ReactAndroid/src/main/java/com/facebook/react/common/build/`). Elsewhere deeper down such a name is a
    /// source directory (`nitrogen/generated/build/`).
    fn is_build_output(&self, rel: &str) -> bool {
        let parts: Vec<&str> = rel.split('/').collect();
        let Some((name, above)) = parts.split_last() else { return false };
        if !BUILD_OUTPUT.contains(name) {
            return false;
        }
        parts.len() <= 2 || (self.platform_dir(rel).is_some() && !above.iter().any(|part| SOURCE_ROOTS.contains(part)))
    }

    /// Whether the script `rel` is a codegen source: below the codegen directory, and a script
    /// ([`SCRIPT_EXTENSIONS`]; codegen reads only those). Such a file is an input of both platforms.
    fn is_codegen_source(&self, rel: &str) -> bool {
        let below =
            self.codegen.iter().any(|dir| dir.is_empty() || rel.strip_prefix(dir.as_str()).is_some_and(|rest| rest.starts_with('/')));
        below
            && lower_extension(rel.rsplit_once('/').map_or(rel, |(_, name)| name)).is_some_and(|x| SCRIPT_EXTENSIONS.contains(&x.as_str()))
    }

    /// Whether the directory `rel` is a codegen directory, is below one, or is on the way to one. The walk enters such a
    /// directory also when its name is one that it skips elsewhere (hidden, `node_modules`, build output): codegen reads
    /// the specs there, so they are inputs ("when in doubt, an input").
    fn toward_codegen(&self, rel: &str) -> bool {
        self.codegen.iter().any(|dir| {
            !dir.is_empty()
                && (dir == rel
                    || dir.strip_prefix(rel).is_some_and(|rest| rest.starts_with('/'))
                    || rel.strip_prefix(dir.as_str()).is_some_and(|rest| rest.starts_with('/')))
        })
    }

    /// Whether the file `rel` is on the deny list: a script ([`SCRIPT_EXTENSIONS`]) that is not a codegen source, a
    /// `package.json` (its version and its `codegenConfig` are inputs of their own), Markdown, or a licence or document
    /// text ([`TEXT_NAMES`]).
    fn denied(&self, rel: &str) -> bool {
        if self.is_codegen_source(rel) {
            return false;
        }
        let name = rel.rsplit_once('/').map_or(rel, |(_, name)| name);
        let extension = lower_extension(name);
        let has = |list: &[&str]| extension.as_deref().is_some_and(|x| list.contains(&x));
        let stem = name.split(['.', '-', '_']).next().unwrap_or(name).to_ascii_uppercase();
        name == "package.json" || has(&SCRIPT_EXTENSIONS) || has(&MARKDOWN_EXTENSIONS) || TEXT_NAMES.contains(&stem.as_str())
    }

    /// The one platform whose build reads the entry `rel`, or `None` for both: a codegen source wherever it is (both:
    /// React Native's codegen writes native code of each platform from it, also from a spec below `ios/`), else its
    /// platform directory, else its kind ([`IOS_EXTENSIONS`], `Podfile`, [`ANDROID_EXTENSIONS`]).
    fn platform(&self, rel: &str) -> Option<Platform> {
        if self.is_codegen_source(rel) {
            return None;
        }
        if let Some(platform) = self.platform_dir(rel) {
            return Some(platform);
        }
        let name = rel.rsplit_once('/').map_or(rel, |(_, name)| name);
        let extension = lower_extension(name);
        let has = |list: &[&str]| extension.as_deref().is_some_and(|x| list.contains(&x));
        if name == "Podfile" || has(&IOS_EXTENSIONS) {
            Some(Platform::Ios)
        } else if has(&ANDROID_EXTENSIONS) {
            Some(Platform::Android)
        } else {
            None
        }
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
/// A package's hash covers every file of the package, wherever it is, unless the deny list names it
/// ([`PackageRules::denied`]): JavaScript and TypeScript sources and their maps (not the codegen specs),
/// `package.json`, Markdown, and licence and document texts (`LICENSE*`, `README*`, …). When in doubt, a file is an
/// input. Skipped too: hidden names, editor, IDE and patch copies, `node_modules`, `DerivedData` ([`skipped_name`])
/// and Gradle and CocoaPods build output ([`PackageRules::is_build_output`]). A file below a platform's own top
/// directory (`ios/`, `apple/`, `android/`, `ReactAndroid/`, and in `react-native` itself `React/`, `ReactApple/`,
/// `Libraries/`; in any case) is an input of that platform only; elsewhere a file of an iOS or Android kind
/// (`*.swift`, `Podfile`, `*.plist`, …; `*.kt`, `*.gradle`, `*.aar`, `*.pro`, …) is an input of that platform, and any
/// other file of both. The `codegenConfig` object and each script below `codegenConfig.jsSrcsDir` (the package root
/// when it has none) are inputs of both platforms (React Native's codegen writes native code from these specs).
///
/// Links: the target of a link is read under the link's path, by the rules of that path (a file as that file; a
/// directory's files below the link's path, also when its real path is hidden or build output). A link target must be
/// in the workspace or in the package's own tree. A link whose target does not exist is an error only where the file
/// would be an input. A link to a directory that the walk is in is a loop, an error that names the link. The walk
/// refuses a package deeper than [`FINGERPRINT_MAX_DEPTH`] or with more than [`FINGERPRINT_MAX_FILES`] entries (a
/// fan of links is named as such).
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
///   `node_modules` or hidden (the read rule of the web build);
/// - iOS: `BuildError::IosLinkSetMissing` when the app's One has a catalog and the app has no
///   `ios/one-link-set.json`, and `BuildError::IosLinkSetInvalid` when that file, the catalog or One's SDK manifest
///   cannot be read or has another form.
pub fn fingerprint(app: &Path, platform: Platform, bytecode_version: u32) -> Result<Fingerprint, BuildError> {
    fingerprint_of(app, platform, bytecode_version, LinkSource::ReleaseBinary)
}

/// The fingerprint of a debug binary of the app. A debug pod of One compiles every feature group (One's
/// `compiledGroups`), so the iOS line is `ios-link-set all` and no `ios/one-link-set.json` is read. No update has this
/// value (an update's line lists its groups), so a debug binary gets no update; its record is `"all"`. For Android it is
/// [`fingerprint`].
///
/// # Errors
///
/// As [`fingerprint`], except that no `ios/one-link-set.json` is read.
pub fn debug_fingerprint(app: &Path, platform: Platform, bytecode_version: u32) -> Result<Fingerprint, BuildError> {
    fingerprint_of(app, platform, bytecode_version, LinkSource::DebugBinary)
}

/// The iOS link-set line of a debug binary.
const DEBUG_LINK_SET_LINE: &str = "ios-link-set all";

/// Where the iOS link-set line comes from.
enum LinkSource<'s> {
    /// The app's `ios/one-link-set.json`, which the release pod reads.
    ReleaseBinary,
    /// Every group: a debug pod.
    DebugBinary,
    /// The set of an update's bundle.
    Update(&'s IosLinkSet),
}

/// The fingerprint of the app's native tree with the iOS link set of an update's bundle (`link_set`, from the
/// bundle's `native.json`) in place of the binary's `ios/one-link-set.json`. It is the value of the binaries that the
/// update fits: equal to [`fingerprint`] only when the binary links exactly this set. For Android it is
/// [`fingerprint`].
///
/// # Errors
///
/// As [`fingerprint`], except that no `ios/one-link-set.json` is read.
pub fn update_fingerprint(app: &Path, platform: Platform, bytecode_version: u32, link_set: &IosLinkSet) -> Result<Fingerprint, BuildError> {
    fingerprint_of(app, platform, bytecode_version, LinkSource::Update(link_set))
}

fn fingerprint_of(app: &Path, platform: Platform, bytecode_version: u32, source: LinkSource<'_>) -> Result<Fingerprint, BuildError> {
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    let app = app.as_path();
    let package = parse_json(app, &app.join("package.json"), read_exact(app, app, "package.json")?)?;

    let mut inputs = BTreeSet::new();
    inputs.insert(format!("platform {platform}"));
    inputs.insert(format!("hermes-bytecode-version {bytecode_version}"));
    if platform == Platform::Ios
        && let Some(files) = OneLinkFiles::of_app(app)?
    {
        let line = match source {
            LinkSource::Update(set) => set.fingerprint_line(),
            LinkSource::ReleaseBinary => binary_link_set(app, &files.catalog)?.fingerprint_line(),
            LinkSource::DebugBinary => DEBUG_LINK_SET_LINE.to_string(),
        };
        inputs.insert(line);
    }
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
    // The files that One's prebuild of the installed One version patches in place (`<file>.vxrn.original`).
    let one = package_root(app, app, "one")?.map(|root| version(app, &root)).transpose()?;
    let originals = PrebuildOriginals::of_one(one.as_deref());
    for (name, root) in candidates(app, &package)? {
        if !has_native_code(app, &root, platform)? {
            continue;
        }
        let version = version(app, &root)?;
        let installed = Installed { package: &name, version: &version, originals: &originals };
        let (hash, native_files) = native_hash(app, &workspace, &installed, &root, platform)?;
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
    let path = error.path().map_or_default(|path| sources::display(app, path));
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
/// bytes. Skipped: [`MACHINE`] names, the names that no walk enters ([`crate::walk::NEVER_WALKED`]; the read rule
/// refuses `node_modules`), each hidden name (a superset: no native build reads a dot-file of these directories) and
/// a tagged cache directory (`CACHEDIR.TAG`: the React Compiler cache, whose entries change with each build). A
/// `build/` directory is not skipped: here it is the app's source. Each file is read under the read rule of the web
/// build.
fn app_tree(app: &Path, import: &str, dir: &Path) -> Result<Vec<(String, Vec<u8>)>, BuildError> {
    let walker = walkdir::WalkDir::new(dir).follow_links(true).into_iter().filter_entry(|entry| {
        let name = entry.file_name().to_string_lossy();
        entry.depth() == 0
            || (!MACHINE.contains(&name.as_ref())
                && !crate::walk::is_never_walked(entry.file_name())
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
    let wrong = || fail("package.json: ferrobase.nativeFiles must be { \"ios\": [\"<path in the app>\", …], \"android\": […] }");
    let Some(files) = ferrobase_config::app_key(package, ferrobase_config::AppKey::NativeFiles).map_err(|_| wrong())? else {
        return Ok(vec![]);
    };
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
        found.extend(workspace_patches("pnpm-workspace.yaml", &text)?.into_iter().map(|(key, file)| (key, file, None)));
    } else if let Some(root) = root {
        // Exactly these two files of the root are read; nothing else outside the app.
        let yaml = root.join("pnpm-workspace.yaml");
        let shown = sources::display(app, &yaml);
        let text = String::from_utf8(read(app, &yaml)?).map_err(|_| fail(format!("{shown} is not UTF-8")))?;
        found.extend(workspace_patches(&shown, &text)?.into_iter().map(|(key, file)| (key, file, Some(root.clone()))));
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

/// The entries of the top-level map `patchedDependencies` of the `pnpm-workspace.yaml` `shown`, read with the
/// YAML reader of `ota patch` (each form that pnpm reads: block or flow map, quoted keys, comments; ruling after
/// Task 18). A file that is not YAML, a map that is not of texts, or an empty patch file is an error.
fn workspace_patches(shown: &str, text: &str) -> Result<Vec<(String, String)>, BuildError> {
    let entries = crate::workspace_patched_dependencies(text).map_err(|reason| fail(format!("{shown}: {reason}")))?;
    if let Some((key, _)) = entries.iter().find(|(_, file)| file.is_empty()) {
        return Err(fail(format!("{shown}: patchedDependencies gives no patch file for {key:?}")));
    }
    Ok(entries)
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

/// The `codegenConfig` of the package in `root` (React Native's codegen reads it): the object as canonical JSON, and
/// the directories of its specs, each with its parts normalized ([`codegen_dir`]; `""` for the package root). The
/// directories: `jsSrcsDir`; else the `jsSrcsDir` of each entry of `libraries` (the form of React Native itself), the
/// root for an entry with none; else the package root (React Native's Gradle plugin, `ReactPlugin.kt`, then reads the
/// specs below the root). `None` when the package has no `codegenConfig`.
///
/// # Errors
///
/// The errors of [`codegen_dir`]; a `BuildError::Fingerprint` when `libraries` is not a list of objects.
fn codegen_config(app: &Path, root: &Path) -> Result<Option<(String, Vec<String>)>, BuildError> {
    let file = root.join("package.json");
    let shown = sources::display(app, &file);
    let Some(config) = read_json(app, &file)?.get("codegenConfig").cloned() else {
        return Ok(None);
    };
    let text = canonical_json(&config);
    if let Some(value) = config.get("jsSrcsDir") {
        return Ok(Some((text, vec![codegen_dir(app, root, &shown, "codegenConfig.jsSrcsDir", value)?])));
    }
    let Some(libraries) = config.get("libraries") else { return Ok(Some((text, vec![String::new()]))) };
    let wrong = || fail(format!("{shown}: codegenConfig.libraries is not a list of objects"));
    let mut dirs = vec![];
    for library in libraries.as_array().ok_or_else(wrong)? {
        let library = library.as_object().ok_or_else(wrong)?;
        dirs.push(match library.get("jsSrcsDir") {
            Some(value) => codegen_dir(app, root, &shown, "codegenConfig.libraries[].jsSrcsDir", value)?,
            None => String::new(),
        });
    }
    Ok(Some((text, dirs)))
}

/// One `jsSrcsDir` value (`field` names it in errors) as a directory of the package: its parts normalized (no empty
/// and no `.` part; a `..` part removes the part before it), `""` for the package root.
///
/// # Errors
///
/// A `BuildError::Fingerprint` when the value is no text, is no relative path in the package (empty, absolute, a `..`
/// that leaves the package, a control character), or names no directory with each name in the case of the disk
/// ([`exact`]).
fn codegen_dir(app: &Path, root: &Path, shown: &str, field: &str, value: &serde_json::Value) -> Result<String, BuildError> {
    let listed = value.as_str().ok_or_else(|| fail(format!("{shown}: {field} is not a text")))?;
    let outside = || fail(format!("{shown}: {field} {listed:?} is not a path in the package"));
    if listed.is_empty() || listed.starts_with('/') || listed.contains('\\') || listed.chars().any(char::is_control) {
        return Err(outside());
    }
    let mut parts: Vec<&str> = vec![];
    for part in listed.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop().ok_or_else(outside)?;
            }
            name => parts.push(name),
        }
    }
    let dir = parts.join("/");
    if !dir.is_empty() && !exact_metadata(app, root, &dir)?.is_some_and(|m| m.is_dir()) {
        return Err(fail(format!("{shown}: {field} lists {dir}, which does not exist")));
    }
    Ok(dir)
}

/// The walk of one package ([`native_hash`]).
struct Walk<'a> {
    app: &'a Path,
    /// The package name, for errors.
    package: &'a str,
    /// The pnpm workspace root, or the app: a link target may be in it.
    workspace: &'a Path,
    /// The canonical root of the package: a link target may be in it too.
    own: PathBuf,
    rules: PackageRules<'a>,
    /// op-sqlite's Gradle copy of the app's `c_sources/` (see [`native_hash`]).
    gradle_copy: Option<PathBuf>,
    /// Each input file: its path in the package (through links: the link's path) and the file to read.
    entries: Vec<(String, PathBuf)>,
    /// The entries read until now, for [`FINGERPRINT_MAX_FILES`].
    count: usize,
    /// The canonical directories that the walk is in now, to find a loop of links.
    open: Vec<PathBuf>,
    /// How many times the walk entered each canonical directory, to name a fan of links.
    visits: BTreeMap<PathBuf, usize>,
}

impl Walk<'_> {
    fn shown(&self, path: &Path) -> String {
        sources::display(self.app, path)
    }

    /// Whether `target` is a place that the fingerprint may read: in the workspace, or in the package's own tree.
    fn allowed(&self, target: &Path) -> bool {
        target.starts_with(self.workspace) || target.starts_with(&self.own)
    }

    fn outside(&self, link: &Path, target: &Path) -> BuildError {
        fail(format!(
            "{} is a symlink to {}, which is outside the workspace {} and outside its package; the fingerprint reads no file there",
            self.shown(link),
            target.display(),
            self.workspace.display()
        ))
    }

    /// Walks the directory `dir` (canonical), whose path in the package is `rel` (`""` for the root).
    fn dir(&mut self, dir: &Path, rel: &str) -> Result<(), BuildError> {
        let unreadable = |error: std::io::Error| fail(format!("cannot read {}: {error}", sources::display(self.app, dir)));
        let mut children: Vec<(String, PathBuf)> = vec![];
        for entry in std::fs::read_dir(dir).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            children.push((entry.file_name().to_string_lossy().into_owned(), entry.path()));
        }
        // The order of a directory read depends on the file system (APFS sorts, ext4 does not).
        children.sort();
        for (name, path) in children {
            let rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            let codegen = self.rules.toward_codegen(&rel);
            if (skipped_name(&name) && !codegen) || self.gradle_copy.as_deref() == Some(path.as_path()) {
                continue;
            }
            self.count += 1;
            if self.count > FINGERPRINT_MAX_FILES {
                return Err(self.too_many());
            }
            if rel.split('/').count() > FINGERPRINT_MAX_DEPTH {
                return Err(fail(format!("{} is deeper than {FINGERPRINT_MAX_DEPTH} directories in its package", self.shown(&path))));
            }
            let meta = std::fs::symlink_metadata(&path).map_err(|error| fail(format!("cannot read {}: {error}", self.shown(&path))))?;
            if meta.file_type().is_symlink() {
                self.link(&path, &rel)?;
            } else if meta.is_dir() {
                if codegen || !self.rules.is_build_output(&rel) {
                    self.enter(&dir.join(&name), &rel)?;
                }
            } else if meta.is_file() && !self.rules.denied(&rel) {
                self.entries.push((rel, path));
            }
        }
        Ok(())
    }

    /// The error past [`FINGERPRINT_MAX_FILES`]: a fan of links when the walk entered one directory more than once,
    /// else a package of that size.
    fn too_many(&self) -> BuildError {
        let most = self.visits.iter().max_by_key(|(_, count)| **count);
        match most {
            Some((dir, count)) if *count > 1 => fail(format!(
                "{} has more than {FINGERPRINT_MAX_FILES} entries through its symlinks: a fan of symlinks reaches {} {count} times; \
                 the fingerprint reads each linked directory under each link's path, so remove the fan",
                self.package,
                self.shown(dir)
            )),
            _ => fail(format!(
                "{} has more than {FINGERPRINT_MAX_FILES} files; the fingerprint reads no package of that size",
                self.shown(&self.own)
            )),
        }
    }

    /// Walks the directory `dir` (canonical), whose path in the package is `rel`. A directory that the walk is in
    /// already can only be reached again through a link at `rel`: a loop, an error that names that link.
    fn enter(&mut self, dir: &Path, rel: &str) -> Result<(), BuildError> {
        if self.open.iter().any(|open| open == dir) {
            return Err(fail(format!(
                "the symlink {rel} of {} leads to {}, a directory that the walk is in: a symlink loop",
                self.package,
                sources::display(self.app, dir)
            )));
        }
        *self.visits.entry(dir.to_path_buf()).or_default() += 1;
        self.open.push(dir.to_path_buf());
        let walked = self.dir(dir, rel);
        self.open.pop();
        walked
    }

    /// The link `path`, whose path in the package is `rel`.
    fn link(&mut self, path: &Path, rel: &str) -> Result<(), BuildError> {
        let Ok(target) = path.canonicalize() else {
            // A link whose target does not exist: an error only where the file would be an input.
            if self.rules.denied(rel) {
                return Ok(());
            }
            let to = std::fs::read_link(path).map_or_default(|to| to.display().to_string());
            return Err(fail(format!("{} is a symlink to {to}, which does not exist", self.shown(path))));
        };
        let meta = std::fs::metadata(&target).map_err(|error| fail(format!("cannot read {}: {error}", self.shown(path))))?;
        if meta.is_dir() {
            // The files of the target are read under the link's path, by the rules of that path: a native build that
            // follows the link reads them there, whatever the real path of the target is (a hidden or build directory).
            if self.rules.is_build_output(rel) && !self.rules.toward_codegen(rel) {
                return Ok(());
            }
            if !self.allowed(&target) {
                return Err(self.outside(path, &target));
            }
            return self.enter(&target, rel);
        }
        // A link to a file that is no input is not read.
        if self.rules.denied(rel) {
            return Ok(());
        }
        if !self.allowed(&target) {
            return Err(self.outside(path, &target));
        }
        self.entries.push((rel.to_string(), target));
        Ok(())
    }
}

/// The table of the native files that One's prebuild patches in place, for each One version: `one <version>`, then a
/// line `<package>\t<version>\t<path>\t<SHA-256 of the published file>\t<SHA-256 of vxrn's patch of it>` for each.
const PREBUILD_ORIGINALS: &str = include_str!("depfix/one-dep-patches-published.lock");

/// One file of [`PREBUILD_ORIGINALS`]: the SHA-256 of the published file and of the patched one.
#[derive(Debug, Clone, Copy)]
struct PatchedFile<'a> {
    published: &'a str,
    patched: &'a str,
}

/// The files of [`PREBUILD_ORIGINALS`] for the installed One version, by (package, version, path in the package).
#[derive(Debug, Default)]
struct PrebuildOriginals<'a>(BTreeMap<(&'a str, &'a str, &'a str), PatchedFile<'a>>);

impl PrebuildOriginals<'static> {
    /// The table of `one` (the installed One version); empty with no One, or for a version that the table has not.
    fn of_one(one: Option<&str>) -> Self {
        let mut files = BTreeMap::new();
        let Some(one) = one else { return PrebuildOriginals(files) };
        let mut section = None;
        for line in PREBUILD_ORIGINALS.lines().filter(|line| !line.starts_with('#') && !line.is_empty()) {
            if let Some(version) = line.strip_prefix("one ") {
                section = Some(version);
                continue;
            }
            if section != Some(one) {
                continue;
            }
            if let [package, version, path, published, patched] = line.split('\t').collect::<Vec<_>>()[..] {
                files.insert((package, version, path), PatchedFile { published, patched });
            }
        }
        PrebuildOriginals(files)
    }
}

/// The package whose files a walk reads, and the table of prebuild originals.
struct Installed<'a> {
    package: &'a str,
    version: &'a str,
    originals: &'a PrebuildOriginals<'a>,
}

/// The bytes of a native file as pnpm installed it. One's prebuild (vxrn's built-in dependency patches) changes some
/// native files of installed packages in place, and keeps the installed bytes as `<file>.vxrn.original` (React
/// Native's `RCTTurboModule.mm` in One 2.24.0). The original is the input only when all of these hold (review of
/// Task 20, ruling 1; review 20, item 1): the installed One version's table has the file (`name`, its path in the
/// package `own`), the original is a regular file (not a link) in the directory of the file inside the package, its
/// SHA-256 is the published file's, and the file's SHA-256 is that of vxrn's patch of it. Then the value is that of
/// the clean install whether the prebuild ran or not, so `ota embed` after the binary build computes the binary's
/// runtimeVersion, which the build computed before the prebuild. Else the file counts with its own bytes: an edit by
/// hand, with or without a hand-made original, changes the value.
fn installed_bytes(app: &Path, own: &Path, installed: &Installed<'_>, name: &str, path: &Path) -> Result<Vec<u8>, BuildError> {
    let bytes = read(app, path)?;
    let Some(file) = installed.originals.0.get(&(installed.package, installed.version, name)) else { return Ok(bytes) };
    if sha(&bytes) != file.patched {
        return Ok(bytes);
    }
    let mut original = path.as_os_str().to_owned();
    original.push(".vxrn.original");
    let original = PathBuf::from(original);
    let regular = std::fs::symlink_metadata(&original).is_ok_and(|meta| meta.file_type().is_file());
    let inside = original.parent().and_then(|dir| dir.canonicalize().ok()).is_some_and(|dir| dir.starts_with(own));
    if !regular || !inside {
        return Ok(bytes);
    }
    let original = read(app, &original)?;
    Ok(if sha(&original) == file.published { original } else { bytes })
}

/// The SHA-256 over the input files of a package for the platform, in the order of their paths in the package (each:
/// the path, a zero byte, the SHA-256 of the contents), and the number of files.
fn native_hash(
    app: &Path,
    workspace: &Path,
    installed: &Installed<'_>,
    root: &Path,
    platform: Platform,
) -> Result<(String, usize), BuildError> {
    let package = installed.package;
    let own = root.canonicalize().map_err(|error| fail(format!("cannot read {}: {error}", sources::display(app, root))))?;
    // op-sqlite's Gradle build copies the app's `c_sources/` here when tokenizers are on
    // (`android/build.gradle` 199-205: `destDir = file("$buildscript.sourceFile.parentFile/c_sources")`). The
    // files are inputs already as the app's `c_sources` lines; the copy exists only after a Gradle build.
    let gradle_copy = (package == "@op-engineering/op-sqlite").then(|| own.join("android/c_sources"));
    let codegen = codegen_config(app, root)?;
    let rules =
        PackageRules { react_native: package == "react-native", codegen: codegen.as_ref().map_or(&[], |(_, dirs)| dirs.as_slice()) };
    let mut walk = Walk {
        app,
        package,
        workspace,
        own: own.clone(),
        rules,
        gradle_copy,
        entries: vec![],
        count: 0,
        open: vec![own.clone()],
        visits: BTreeMap::new(),
    };
    walk.dir(&own, "")?;
    let mut named: Vec<(String, PathBuf)> =
        walk.entries.into_iter().filter(|(name, _)| walk.rules.platform(name).is_none_or(|p| p == platform)).collect();
    named.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (name, path) in &named {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(installed_bytes(app, &own, installed, name, path)?));
    }
    let files = named.len();
    // The `codegenConfig` object of `package.json` (codegen reads its name, type and options): not a file of its own.
    if let Some((config, _)) = &codegen {
        hasher.update("package.json#codegenConfig");
        hasher.update([0]);
        hasher.update(Sha256::digest(config.as_bytes()));
    }
    let hash: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((hash, files))
}
