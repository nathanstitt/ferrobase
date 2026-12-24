//! The runtime fingerprint of an app binary, one for each platform: what changes it and what does not.
use std::path::{Path, PathBuf};

use ferrobase_build::{
    BYTECODE_VERSION, BuildError, Bytecode, Cancel, FINGERPRINT_MAX_DEPTH, Fingerprint, IosLinkSet, NativeFingerprint, NativeOptions,
    Platform, build_native, debug_fingerprint, fingerprint, update_fingerprint,
};

const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");

fn write(root: &Path, name: &str, text: &str) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A stand-in package in `node_modules/<name>` of `root`, with these files (path, text).
fn package(root: &Path, name: &str, version: &str, files: &[(&str, &str)]) {
    let dir = root.join("node_modules").join(name);
    write(&dir, "package.json", &format!("{{\"name\":\"{name}\",\"version\":\"{version}\"}}"));
    for (path, text) in files {
        write(&dir, path, text);
    }
}

/// A stand-in app in `dir`: React Native, a package with native code for both platforms, a package with
/// JavaScript only, `vite.config.ts`, one route, and one listed native file for each platform.
fn app(dir: &Path) -> PathBuf {
    write(
        dir,
        "package.json",
        r#"{
    "name": "stand-in",
    "dependencies": { "react-native": "0.88.0", "pkg-a": "1.0.0", "js-only": "1.0.0" },
    "devDependencies": { "not-installed": "1.0.0" },
    "ferrobase": { "nativeFiles": { "ios": ["ios-extra/Extra.plist"], "android": ["android-extra/network.xml"] } }
}"#,
    );
    write(dir, "vite.config.ts", "export default {}\n");
    write(dir, "app/index.tsx", "export default function Index() { return null }\n");
    write(dir, "ios-extra/Extra.plist", "<plist/>\n");
    write(dir, "android-extra/network.xml", "<network-security-config/>\n");
    package(
        dir,
        "react-native",
        "0.88.0",
        &[("React.podspec", "Pod::Spec.new\n"), ("sdks/hermes-engine/version.properties", "HERMES_VERSION_NAME=260318099.0.4\n")],
    );
    package(
        dir,
        "pkg-a",
        "1.0.0",
        &[
            ("pkg-a.podspec", "Pod::Spec.new\n"),
            ("ios/A.m", "// ios\n"),
            ("android/build.gradle", "// gradle\n"),
            ("android/src/A.kt", "// android\n"),
            ("cpp/a.cpp", "// cpp\n"),
            ("src/index.js", "export const a = 1\n"),
        ],
    );
    package(dir, "js-only", "1.0.0", &[("index.js", "export const b = 1\n")]);
    dir.to_path_buf()
}

fn print(platform: Platform, found: &Fingerprint) -> Fingerprint {
    println!("{platform} {}", found.value);
    found.clone()
}

fn both(app: &Path) -> (Fingerprint, Fingerprint) {
    let ios = fingerprint(app, Platform::Ios, BYTECODE_VERSION).unwrap();
    let android = fingerprint(app, Platform::Android, BYTECODE_VERSION).unwrap();
    (print(Platform::Ios, &ios), print(Platform::Android, &android))
}

#[test]
fn fingerprint_is_20_hex_and_stable() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let (ios, android) = both(&app);
    for found in [&ios, &android] {
        assert_eq!(found.value.len(), 20, "{found:?}");
        assert!(found.value.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{found:?}");
        let mut sorted = found.inputs.clone();
        sorted.sort();
        assert_eq!(found.inputs, sorted, "the input lines are sorted");
        assert!(found.inputs.contains(&"hermes-bytecode-version 99".to_string()), "{:?}", found.inputs);
        assert!(found.inputs.contains(&"react-native 0.88.0".to_string()), "{:?}", found.inputs);
        assert!(found.inputs.contains(&"hermes-engine 260318099.0.4".to_string()), "{:?}", found.inputs);
        assert!(found.inputs.iter().any(|l| l.starts_with("app-config vite.config.ts ")), "{:?}", found.inputs);
        assert!(found.inputs.iter().any(|l| l.starts_with("native pkg-a 1.0.0 ")), "{:?}", found.inputs);
        assert!(!found.inputs.iter().any(|l| l.contains("js-only")), "{:?}", found.inputs);
        let root = work.path().to_string_lossy().into_owned();
        assert!(
            !found.inputs.iter().any(|l| l.contains(&root) || l.contains(" /")),
            "an input line has an absolute path: {:?}",
            found.inputs
        );
    }
    assert!(ios.inputs.contains(&"platform ios".to_string()));
    assert!(android.inputs.contains(&"platform android".to_string()));
    assert!(ios.inputs.iter().any(|l| l.starts_with("app-native-file ios-extra/Extra.plist ")), "{:?}", ios.inputs);
    assert!(android.inputs.iter().any(|l| l.starts_with("app-native-file android-extra/network.xml ")), "{:?}", android.inputs);
    assert_ne!(ios.value, android.value);
    // react-native has a root podspec and no android/build.gradle: native code for iOS only.
    assert!(ios.packages.iter().any(|p| p.name == "react-native"), "{:?}", ios.packages);
    assert!(!android.packages.iter().any(|p| p.name == "react-native"), "{:?}", android.packages);
    let a_ios = ios.packages.iter().find(|p| p.name == "pkg-a").unwrap();
    let a_android = android.packages.iter().find(|p| p.name == "pkg-a").unwrap();
    // iOS: the podspec, ios/A.m, cpp/a.cpp. Android: android/build.gradle, android/src/A.kt, cpp/a.cpp.
    assert_eq!((a_ios.version.as_str(), a_ios.native_files), ("1.0.0", 3));
    assert_eq!((a_android.version.as_str(), a_android.native_files), ("1.0.0", 3));
    assert_eq!(both(&app), (ios, android), "the same app gives the same fingerprints");
}

#[test]
fn android_only_file_changes_only_the_android_fingerprint() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let (ios, android) = both(&app);
    write(&app, "node_modules/pkg-a/android/src/A.kt", "// android, changed\n");
    let (ios2, android2) = both(&app);
    assert_eq!(ios.value, ios2.value);
    assert_ne!(android.value, android2.value);
    write(&app, "android-extra/network.xml", "<network-security-config><base-config/></network-security-config>\n");
    let (ios3, android3) = both(&app);
    assert_eq!(ios.value, ios3.value);
    assert_ne!(android2.value, android3.value);
    // And the other way: an iOS file changes only the iOS fingerprint.
    write(&app, "node_modules/pkg-a/ios/A.m", "// ios, changed\n");
    let (ios4, android4) = both(&app);
    assert_ne!(ios3.value, ios4.value);
    assert_eq!(android3.value, android4.value);
}

#[test]
fn js_only_change_does_not_change_it() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let before = both(&app);
    write(&app, "app/index.tsx", "export default function Index() { return 'changed' }\n");
    write(&app, "app/other.tsx", "export default function Other() { return null }\n");
    write(&app, "node_modules/js-only/index.js", "export const b = 2\n");
    write(&app, "node_modules/pkg-a/src/index.js", "export const a = 2\n");
    assert_eq!(both(&app), before);
}

#[test]
fn new_native_package_changes_it() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let (ios, android) = both(&app);
    // Installed but not a dependency of the app: not linked, no change.
    package(&app, "pkg-b", "2.0.0", &[("pkg-b.podspec", "Pod::Spec.new\n"), ("android/build.gradle.kts", "// kts\n")]);
    assert_eq!(both(&app), (ios.clone(), android.clone()));
    let text = std::fs::read_to_string(app.join("package.json")).unwrap();
    std::fs::write(app.join("package.json"), text.replace("\"js-only\": \"1.0.0\"", "\"js-only\": \"1.0.0\", \"pkg-b\": \"2.0.0\""))
        .unwrap();
    let (ios2, android2) = both(&app);
    assert_ne!(ios.value, ios2.value);
    assert_ne!(android.value, android2.value);
    for found in [&ios2, &android2] {
        assert!(found.inputs.iter().any(|l| l.starts_with("native pkg-b 2.0.0 ")), "{:?}", found.inputs);
        assert!(found.packages.iter().any(|p| p.name == "pkg-b" && p.native_files == 1), "{:?}", found.packages);
    }
}

#[test]
fn bytecode_version_changes_it() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    for platform in [Platform::Ios, Platform::Android] {
        let now = fingerprint(&app, platform, BYTECODE_VERSION).unwrap();
        let other = fingerprint(&app, platform, 98).unwrap();
        assert_ne!(now.value, other.value);
        assert!(other.inputs.contains(&"hermes-bytecode-version 98".to_string()), "{:?}", other.inputs);
    }
}

#[test]
fn same_app_in_two_directories_has_the_same_fingerprint() {
    let work = ferrobase_testlog::private_tempdir();
    let first = app(&work.path().join("one/app"));
    let second = app(&work.path().join("two/deeper/app"));
    assert_eq!(both(&first), both(&second));
}

#[test]
fn linked_package_is_hashed_through_its_real_directory() {
    let work = ferrobase_testlog::private_tempdir();
    let copy = app(&work.path().join("copy"));
    let linked = app(&work.path().join("linked"));
    // As pnpm links a package: node_modules/pkg-a is a symlink to a directory outside the app.
    let outside = work.path().join("store/pkg-a");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::rename(linked.join("node_modules/pkg-a"), &outside).unwrap();
    std::os::unix::fs::symlink(&outside, linked.join("node_modules/pkg-a")).unwrap();
    assert_eq!(both(&copy), both(&linked));
}

#[test]
fn listed_native_file_that_is_missing_is_an_error() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    std::fs::remove_file(app.join("android-extra/network.xml")).unwrap();
    let error = fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    let text = error.to_string();
    assert!(text.contains("android-extra/network.xml"), "{text}");
    assert!(!text.contains(&*work.path().to_string_lossy()), "an absolute path in the error: {text}");
    // iOS does not list it.
    fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap();
}

#[test]
fn listed_native_file_outside_the_app_or_hidden_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(work.path(), "secret.xml", "<secret/>\n");
    std::fs::remove_file(app.join("android-extra/network.xml")).unwrap();
    std::os::unix::fs::symlink(work.path().join("secret.xml"), app.join("android-extra/network.xml")).unwrap();
    let error = fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap_err();
    assert!(matches!(error, BuildError::FileRefused { .. }), "{error:?}");
    assert!(error.to_string().contains("android-extra/network.xml"), "{error}");

    write(&app, ".private/Extra.plist", "<plist/>\n");
    let text = std::fs::read_to_string(app.join("package.json")).unwrap();
    std::fs::write(app.join("package.json"), text.replace("ios-extra/Extra.plist", ".private/Extra.plist")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(matches!(error, BuildError::FileRefused { .. }), "{error:?}");
    assert!(error.to_string().contains(".private/Extra.plist"), "{error}");
}

#[test]
fn native_files_of_the_wrong_form_are_an_error() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let text = std::fs::read_to_string(app.join("package.json")).unwrap();
    std::fs::write(app.join("package.json"), text.replace("[\"ios-extra/Extra.plist\"]", "\"ios-extra/Extra.plist\"")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("nativeFiles"), "{error}");
}

#[test]
fn build_directories_are_not_inputs() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let before = both(&app);
    for name in [
        "android/build/out.txt",
        "android/.gradle/cache.bin",
        "android/.cxx/obj.o",
        "android/node_modules/x/index.js",
        // A copy of One's prebuild is no input of its own (beside a file it is that file's input:
        // a_prebuild_patch_of_a_native_file_does_not_change_it).
        "android/src/Gone.kt.vxrn.original",
        "ios/build/out.txt",
        "cpp/build/a.o",
        "build/x.o",
        "ReactAndroid/build/x.o",
        "apple/build/x.o",
        "android/src/main/node_modules/x/index.js",
    ] {
        write(&app.join("node_modules/pkg-a"), name, "build output\n");
    }
    let after = both(&app);
    assert_eq!(after, before);
    // A source directory named `build` below that level is no build output (React Native's
    // `ReactAndroid/src/main/java/com/facebook/react/common/build/`): a hand edit in it is an input.
    for (file, ios, android) in [
        ("ReactAndroid/src/main/java/com/facebook/react/common/build/ReactBuildConfig.kt", false, true),
        ("android/src/main/java/com/x/build/Util.kt", false, true),
        ("nitrogen/generated/build/x.hpp", true, true),
        ("cpp/core/build/x.cpp", true, true),
    ] {
        assert_eq!(hand_edit(&app, file), (ios, android), "{file}: (iOS changes, Android changes)");
    }
    // A file in a hashed directory that is not build output is an input.
    write(&app.join("node_modules/pkg-a"), "nitrogen/generated/Spec.kt", "// spec\n");
    let (ios, android) = both(&app);
    assert_ne!(ios.value, before.0.value);
    assert_ne!(android.value, before.1.value);
}

/// The native file that One 2.24.0's prebuild patches in place (its built-in dependency patch of `react-native`).
const TURBO_MODULE: &str = "ReactCommon/react/nativemodule/core/platform/ios/ReactCommon/RCTTurboModule.mm";

/// The table of published files that the fingerprint trusts (`src/depfix/one-dep-patches-published.lock`).
const PUBLISHED: &str = include_str!("../src/depfix/one-dep-patches-published.lock");

/// The bytes of `RCTTurboModule.mm` as react-native 0.88.0 publishes it: from the clean install of the native
/// fixture, under the lock of its `node_modules`.
fn published_turbo_module() -> Vec<u8> {
    let fixture = ferrobase_build::fixture_lock::native_fixture();
    std::fs::read(fixture.join("node_modules/react-native").join(TURBO_MODULE)).unwrap()
}

/// The path of the `.vxrn.original` copy of `file`.
fn original_of(file: &Path) -> PathBuf {
    let mut original = file.as_os_str().to_owned();
    original.push(".vxrn.original");
    PathBuf::from(original)
}

/// The stand-in app with One 2.24.0 and react-native's `RCTTurboModule.mm` as published; returns the path of that
/// file.
fn with_turbo_module(app: &Path) -> PathBuf {
    one_version(app, "2.24.0");
    let file = app.join("node_modules/react-native").join(TURBO_MODULE);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, published_turbo_module()).unwrap();
    file
}

/// A stand-in One of this version in the app's `node_modules`, with no bundled native package.
fn one_version(app: &Path, version: &str) {
    package(app, "one", version, &[("react-native-config.cjs", "const bundledNativePackages = []\nmodule.exports = {}\n")]);
}

/// vxrn's built-in patch of `RCTTurboModule.mm` in One 2.24.0 (`vxrn/src/patches/builtInDepPatches.ts`, the entry
/// of `react-native`): the same replacement, so that the test has the bytes that One's prebuild writes.
fn vxrn_patch(original: &[u8]) -> Vec<u8> {
    let text = std::str::from_utf8(original).unwrap();
    let from = "    @try {
      [inv invokeWithTarget:strongModule];
    } @catch (NSException *exception) {
      // Void methods are always async, re-throw instead of converting to
      // JSError, same as the async branch in performMethodInvocation.
      @throw addModuleIdentityToException(exception, std::string{moduleName}, methodNameStr);
    } @finally {";
    let to = "    @try {
      [inv invokeWithTarget:strongModule];
    } @catch (NSException *exception) {
      RCTLogError(@\"Exception in %s.%s: %@\", moduleName, methodNameStr.c_str(), exception.reason);
    } @finally {";
    assert!(text.contains(from), "the published file has the text that vxrn replaces");
    text.replace(from, to).into_bytes()
}

/// The SHA-256 of `bytes`, in lower-case hex.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// One's prebuild patches native files of the installed packages in place and keeps each original as
/// `<file>.vxrn.original` (React Native's `RCTTurboModule.mm` in One 2.24.0). When the original has the bytes of the
/// published file and the file has the bytes of vxrn's patch of it (the table of `one-dep-patches-published.lock`),
/// the value is that of the clean install, so a fingerprint after the prebuild (`ota embed`, after the binary build)
/// equals the binary's runtimeVersion, which the build computed before the prebuild.
#[test]
fn a_prebuild_patch_of_a_published_native_file_does_not_change_it() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let file = with_turbo_module(&app);
    let before = both(&app);
    let published = published_turbo_module();
    std::fs::write(original_of(&file), &published).unwrap();
    std::fs::write(&file, vxrn_patch(&published)).unwrap();
    assert_eq!(both(&app), before, "the patched file with its published original gives the value of the clean install");
}

/// Review 20, item 1, probe V1: a published original next to a file that is not vxrn's patch of it (an edit by hand)
/// is not trusted: the file counts with its own bytes.
#[test]
fn a_published_original_does_not_hide_an_edit_that_is_not_the_patch() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let file = with_turbo_module(&app);
    let clean = both(&app);
    std::fs::write(&file, "int evil(void) { return 1; }\n").unwrap();
    let edited = both(&app);
    assert_ne!(edited.0.value, clean.0.value);
    std::fs::write(original_of(&file), published_turbo_module()).unwrap();
    assert_eq!(both(&app), edited, "the file is not vxrn's patch: the original is not trusted");
}

/// Review 20, item 1, probe V2: an original that is a symlink (here to a file outside the package with the published
/// bytes) is not trusted, also when the file is vxrn's patch.
#[test]
fn a_symlink_original_is_not_trusted() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let file = with_turbo_module(&app);
    let clean = both(&app);
    let published = published_turbo_module();
    std::fs::write(&file, vxrn_patch(&published)).unwrap();
    let patched = both(&app);
    assert_ne!(patched.0.value, clean.0.value);
    let outside = work.path().join("outside/RCTTurboModule.mm");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, &published).unwrap();
    std::os::unix::fs::symlink(&outside, original_of(&file)).unwrap();
    let found = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap();
    assert_eq!(found.value, patched.0.value, "a symlink original is not trusted: the file counts with its own bytes");
}

/// A published original and vxrn's patch, but another One version than the table's: not trusted.
#[test]
fn an_original_of_another_one_version_is_not_trusted() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let file = with_turbo_module(&app);
    one_version(&app, "2.25.0");
    let published = published_turbo_module();
    std::fs::write(&file, vxrn_patch(&published)).unwrap();
    let patched = both(&app);
    std::fs::write(original_of(&file), &published).unwrap();
    assert_eq!(both(&app), patched, "the table has no line for One 2.25.0");
}

/// Review of Task 20, ruling 1: a `.vxrn.original` is trusted only when its bytes equal the published file. A package
/// with no entry in the table has no known published bytes, so a hand-made original next to an edited native file
/// does not hide the edit: the value is that of the edited file, as if no original were there.
#[test]
fn a_hand_made_original_does_not_hide_an_edit() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let clean = both(&app);
    let pkg = app.join("node_modules/pkg-a");
    write(&pkg, "ios/A.m", "// ios, edited by hand\n");
    let edited = both(&app);
    assert_ne!(edited.0.value, clean.0.value);
    // The original has the bytes of the clean install, but pkg-a has no published entry.
    write(&pkg, "ios/A.m.vxrn.original", "// ios\n");
    assert_eq!(both(&app), edited, "the original of a package with no published entry is not trusted");
}

/// Review of Task 20, ruling 1: an original with other bytes than the published file is not trusted; the native file
/// counts as edited, so the value is that of the file as it is.
#[test]
fn a_hand_made_original_with_other_bytes_changes_the_fingerprint() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let file = with_turbo_module(&app);
    let clean = both(&app);
    std::fs::write(&file, "// edited by hand\n").unwrap();
    let edited = both(&app);
    assert_ne!(edited.0.value, clean.0.value);
    std::fs::write(original_of(&file), "// a hand-made original\n").unwrap();
    let found = both(&app);
    assert_ne!(found.0.value, clean.0.value, "a hand-made original must change the value");
    assert_eq!(found, edited, "the native file counts as edited: its own bytes are the input");
}

/// The table: a line `one <version>`, then for each patched file of that One version its package, version, path, the
/// SHA-256 of the published file and the SHA-256 of vxrn's patch of it. The react-native line must have the bytes of
/// the fixture's clean install (pnpm checked the tarball against the integrity of the lockfile) and of the patch.
#[test]
fn the_published_table_has_the_bytes_of_the_clean_install_and_of_the_patch() {
    let lines: Vec<&str> = PUBLISHED.lines().filter(|line| !line.starts_with('#') && !line.is_empty()).collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], "one 2.24.0");
    let fields: Vec<&str> = lines[1].split('\t').collect();
    let published = published_turbo_module();
    assert_eq!(fields, ["react-native", "0.88.0", TURBO_MODULE, &sha256_hex(&published), &sha256_hex(&vxrn_patch(&published))]);
}

#[test]
fn bundled_native_packages_of_one_are_candidates() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let text = std::fs::read_to_string(app.join("package.json")).unwrap();
    std::fs::write(app.join("package.json"), text.replace("\"js-only\": \"1.0.0\"", "\"js-only\": \"1.0.0\", \"one\": \"2.24.0\""))
        .unwrap();
    package(
        &app,
        "one",
        "2.24.0",
        &[
            ("One.podspec", "Pod::Spec.new\n"),
            ("android/build.gradle", "// one\n"),
            ("react-native-config.cjs", "const bundledNativePackages = [\n  '@scope/sqlite',\n  \"nitro\",\n]\nmodule.exports = {}\n"),
        ],
    );
    // `@scope/sqlite` resolves from One's own node_modules, `nitro` from the app's.
    package(
        &app.join("node_modules/one"),
        "@scope/sqlite",
        "3.0.0",
        &[("sqlite.podspec", "Pod::Spec.new\n"), ("android/build.gradle", "//\n")],
    );
    package(&app, "nitro", "0.1.0", &[("nitro.podspec", "Pod::Spec.new\n"), ("android/build.gradle", "//\n")]);
    let (ios, android) = both(&app);
    for found in [&ios, &android] {
        let names: Vec<&str> = found.packages.iter().map(|p| p.name.as_str()).collect();
        for name in ["one", "@scope/sqlite", "nitro", "pkg-a"] {
            assert!(names.contains(&name), "{name} is not in {names:?}");
        }
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted, "the packages are sorted by name");
        assert!(found.inputs.iter().any(|l| l.starts_with("native @scope/sqlite 3.0.0 ")), "{:?}", found.inputs);
    }

    // A config whose list does not have the expected form is an error, not an empty list.
    write(&app.join("node_modules/one"), "react-native-config.cjs", "const bundledNativePackages = require('./list')\n");
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("bundledNativePackages"), "{error}");
    write(&app.join("node_modules/one"), "react-native-config.cjs", "const bundledNativePackages = [ name ]\n");
    assert_eq!(fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err().code(), "fingerprint");
    std::fs::remove_file(app.join("node_modules/one/react-native-config.cjs")).unwrap();
    assert_eq!(fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap_err().code(), "fingerprint");
}

#[test]
fn missing_react_native_is_an_error() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    std::fs::remove_dir_all(app.join("node_modules/react-native")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("react-native"), "{error}");
}

#[test]
fn example_app_lists_react_native() {
    let example = Path::new(EXAMPLE);
    assert!(
        example.join("node_modules/react-native/package.json").is_file(),
        "example/node_modules is not installed; run `pnpm install --frozen-lockfile` in example/"
    );
    // The example has no iOS binary and so no ios/one-link-set.json: its iOS value is that of an update with no group.
    assert_eq!(fingerprint(example, Platform::Ios, BYTECODE_VERSION).unwrap_err().code(), "ios_link_set_missing");
    for platform in [Platform::Ios, Platform::Android] {
        let found = update_fingerprint(example, platform, BYTECODE_VERSION, &IosLinkSet::default()).unwrap();
        println!("{platform}: {} ({} packages)", found.value, found.packages.len());
        for line in &found.inputs {
            println!("  {line}");
        }
        for package in &found.packages {
            println!("  package {} {} {} files", package.name, package.version, package.native_files);
        }
        assert!(!found.packages.is_empty());
        let names: Vec<&str> = found.packages.iter().map(|p| p.name.as_str()).collect();
        for name in ["one", "react-native-screens", "@op-engineering/op-sqlite", "react-native-nitro-modules"] {
            assert!(names.contains(&name), "{platform}: {name} is not in {names:?}");
        }
        assert!(found.inputs.iter().any(|l| l.starts_with("react-native 0.88.0")), "{:?}", found.inputs);
        if platform == Platform::Ios {
            assert!(names.contains(&"react-native"), "{names:?}");
        }
        assert!(!found.inputs.iter().any(|l| l.contains(".pnpm") || l.contains(" /")), "{:?}", found.inputs);
    }
}

/// Sets the top-level key `key` of the app's `package.json` (`None` removes it).
fn set_key(app: &Path, key: &str, value: Option<serde_json::Value>) {
    let file = app.join("package.json");
    let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let object = json.as_object_mut().unwrap();
    match value {
        Some(value) => object.insert(key.to_string(), value),
        None => object.remove(key),
    };
    std::fs::write(file, serde_json::to_string_pretty(&json).unwrap()).unwrap();
}

/// The input lines that start with `prefix`.
fn lines<'a>(found: &'a Fingerprint, prefix: &str) -> Vec<&'a str> {
    found.inputs.iter().filter(|l| l.starts_with(prefix)).map(String::as_str).collect()
}

#[test]
fn op_sqlite_config_of_the_app_is_an_input_for_both_platforms() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let (ios, android) = both(&app);
    assert!(lines(&ios, "app-package-config").is_empty(), "{:?}", ios.inputs);
    set_key(&app, "op-sqlite", Some(serde_json::json!({ "sqlcipher": true, "fts5": false })));
    let (ios2, android2) = both(&app);
    assert_ne!(ios.value, ios2.value);
    assert_ne!(android.value, android2.value);
    // Canonical JSON: the key order and the whitespace do not matter.
    let expected = {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(br#"{"fts5":false,"sqlcipher":true}"#);
        format!("app-package-config op-sqlite {}", digest.iter().map(|b| format!("{b:02x}")).collect::<String>())
    };
    assert_eq!(lines(&ios2, "app-package-config"), vec![expected.as_str()]);
    assert_eq!(lines(&android2, "app-package-config"), vec![expected.as_str()]);
    set_key(&app, "op-sqlite", Some(serde_json::json!({ "fts5": false, "sqlcipher": true })));
    assert_eq!(both(&app), (ios2.clone(), android2.clone()));

    // c_sources/ is not read without tokenizers.
    write(&app, "c_sources/my_tokenizer.cpp", "// tokenizer\n");
    assert_eq!(both(&app), (ios2, android2));
}

#[test]
fn op_sqlite_tokenizers_add_the_c_sources_of_the_app() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    set_key(&app, "op-sqlite", Some(serde_json::json!({ "tokenizers": ["my_tokenizer"] })));
    write(&app, "c_sources/my_tokenizer.cpp", "// tokenizer\n");
    write(&app, "c_sources/my_tokenizer.h", "// header\n");
    write(&app, "c_sources/.DS_Store", "finder\n");
    let (ios, android) = both(&app);
    for found in [&ios, &android] {
        let files = lines(found, "app-c-source ");
        assert_eq!(files.len(), 2, "{:?}", found.inputs);
        assert!(files[0].starts_with("app-c-source c_sources/my_tokenizer.cpp "), "{files:?}");
        assert!(files[1].starts_with("app-c-source c_sources/my_tokenizer.h "), "{files:?}");
    }
    write(&app, "c_sources/my_tokenizer.cpp", "// tokenizer, changed\n");
    let (ios2, android2) = both(&app);
    assert_ne!(ios.value, ios2.value);
    assert_ne!(android.value, android2.value);

    // A file that links out of the app is refused, as the web build refuses it.
    write(work.path(), "secret.cpp", "// secret\n");
    std::os::unix::fs::symlink(work.path().join("secret.cpp"), app.join("c_sources/secret.cpp")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(matches!(error, BuildError::FileRefused { .. }), "{error:?}");
}

#[test]
fn tokenizers_header_is_generated_on_ios_and_an_input_on_android() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    set_key(&app, "op-sqlite", Some(serde_json::json!({ "tokenizers": ["my_tokenizer"] })));
    write(&app, "c_sources/my_tokenizer.cpp", "// tokenizer\n");
    let before = both(&app);
    // What op-sqlite's podspec writes on `pod install` (generate_tokenizers_header_file.rb).
    write(
        &app,
        "c_sources/tokenizers.h",
        "#ifndef TOKENIZERS_H\n#define TOKENIZERS_H\n\n#define TOKENIZER_LIST opsqlite_my_tokenizer_init(db,&errMsg,nullptr);\n",
    );
    let after = both(&app);
    // iOS: generated from the names, so not an input.
    assert_eq!(after.0, before.0);
    assert!(lines(&after.0, "app-c-source c_sources/tokenizers.h").is_empty(), "{:?}", after.0.inputs);
    // Android: Gradle compiles the app's file as it is.
    assert_ne!(after.1.value, before.1.value);
    assert_eq!(lines(&after.1, "app-c-source c_sources/tokenizers.h").len(), 1, "{:?}", after.1.inputs);
    write(&app, "c_sources/tokenizers.h", "// edited by hand\n");
    let edited = both(&app);
    assert_eq!(edited.0, before.0);
    assert_ne!(edited.1.value, after.1.value);
    // Only that one file on iOS: a header of the same name deeper down is an input.
    write(&app, "c_sources/sub/tokenizers.h", "// own header\n");
    assert_ne!(both(&app).0.value, before.0.value);
}

#[test]
fn tokenizers_value_is_read_as_each_build_reads_it() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(&app, "c_sources/my_tokenizer.cpp", "// tokenizer\n");
    // `[null]`: Ruby's `[nil].any?` is false (iOS off); Groovy truth of a non-empty list is true (Android on).
    set_key(&app, "op-sqlite", Some(serde_json::json!({ "tokenizers": [null] })));
    let (ios, android) = both(&app);
    assert!(lines(&ios, "app-c-source ").is_empty(), "{:?}", ios.inputs);
    assert_eq!(lines(&android, "app-c-source ").len(), 1, "{:?}", android.inputs);
    // `[]`: off on both.
    set_key(&app, "op-sqlite", Some(serde_json::json!({ "tokenizers": [] })));
    let (ios, android) = both(&app);
    assert!(lines(&ios, "app-c-source ").is_empty() && lines(&android, "app-c-source ").is_empty());
    // `""`: Ruby raises (String has no `any?`), so the iOS build fails; Groovy truth of "" is false (Android off).
    set_key(&app, "op-sqlite", Some(serde_json::json!({ "tokenizers": "" })));
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("tokenizers"), "{error}");
    let android = fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap();
    assert!(lines(&android, "app-c-source ").is_empty(), "{:?}", android.inputs);
}

#[test]
fn tokenizers_on_without_c_sources_is_an_error() {
    // Both builds fail: the podspec compiles calls to tokenizer functions that no file defines, and Gradle
    // compiles with a tokenizers.h that is not there.
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    set_key(&app, "op-sqlite", Some(serde_json::json!({ "tokenizers": ["my_tokenizer"] })));
    for platform in [Platform::Ios, Platform::Android] {
        let error = fingerprint(&app, platform, BYTECODE_VERSION).unwrap_err();
        assert_eq!(error.code(), "fingerprint", "{error}");
        assert!(error.to_string().contains("c_sources"), "{error}");
    }
}

#[test]
fn build_directory_of_the_app_is_an_input_and_machine_files_are_not() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    set_key(&app, "op-sqlite", Some(serde_json::json!({ "tokenizers": ["my_tokenizer"] })));
    set_key(&app, "ferrobase", Some(serde_json::json!({ "nativeFiles": { "android": ["android-extra"] } })));
    write(&app, "c_sources/my_tokenizer.cpp", "// tokenizer\n");
    let before = both(&app);
    write(&app, "c_sources/build/generated.cpp", "// compiled by both builds\n");
    let (ios, android) = both(&app);
    assert_ne!(ios.value, before.0.value);
    assert_ne!(android.value, before.1.value);
    write(&app, "android-extra/build/values.xml", "<resources/>\n");
    let (ios2, android2) = both(&app);
    assert_eq!(ios2.value, ios.value);
    assert_ne!(android2.value, android.value);
    for name in ["c_sources/.DS_Store", "c_sources/xcuserdata/x", "android-extra/local.properties", "android-extra/.idea/x"] {
        write(&app, name, "machine state\n");
    }
    assert_eq!(both(&app), (ios2, android2));
}

#[test]
fn gradle_copy_of_c_sources_in_op_sqlite_is_not_an_input() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let text = std::fs::read_to_string(app.join("package.json")).unwrap();
    std::fs::write(
        app.join("package.json"),
        text.replace("\"js-only\": \"1.0.0\"", "\"js-only\": \"1.0.0\", \"@op-engineering/op-sqlite\": \"18.2.5\""),
    )
    .unwrap();
    package(
        &app,
        "@op-engineering/op-sqlite",
        "18.2.5",
        &[("op-sqlite.podspec", "Pod::Spec.new\n"), ("android/build.gradle", "// gradle\n"), ("android/cpp-adapter.cpp", "//\n")],
    );
    let before = both(&app);
    // What op-sqlite's Gradle build copies from the app's c_sources/.
    write(&app, "node_modules/@op-engineering/op-sqlite/android/c_sources/my_tokenizer.cpp", "// tokenizer\n");
    assert_eq!(both(&app), before);
    // The same directory of another package is an input.
    write(&app, "node_modules/pkg-a/android/c_sources/x.cpp", "// x\n");
    assert_ne!(both(&app).1.value, before.1.value);
}

#[test]
fn unreadable_package_directory_is_an_error() {
    use std::os::unix::fs::PermissionsExt;
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let dir = app.join("node_modules/pkg-a");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let permissions_apply = std::fs::read_dir(&dir).is_err();
    let result = fingerprint(&app, Platform::Android, BYTECODE_VERSION);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    if permissions_apply {
        let error = result.unwrap_err();
        assert_eq!(error.code(), "fingerprint", "{error}");
        assert!(error.to_string().contains("node_modules/pkg-a"), "{error}");
        assert!(!error.to_string().contains(&*work.path().to_string_lossy()), "{error}");
    } else {
        // Running as root: the mode does not stop a read, so the package must be found and hashed.
        let found = result.unwrap();
        assert!(found.packages.iter().any(|p| p.name == "pkg-a"), "{:?}", found.packages);
    }
}

#[test]
fn scoped_patch_keys_are_read_from_both_files() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let text = std::fs::read_to_string(app.join("package.json")).unwrap();
    std::fs::write(
        app.join("package.json"),
        text.replace("\"js-only\": \"1.0.0\"", "\"js-only\": \"1.0.0\", \"@scope/native\": \"1.2.3\""),
    )
    .unwrap();
    package(&app, "@scope/native", "1.2.3", &[("native.podspec", "Pod::Spec.new\n"), ("android/build.gradle", "//\n")]);
    let before = both(&app);
    write(&app, "patches/a.patch", "--- a/ios/A.m\n");
    set_key(&app, "pnpm", Some(serde_json::json!({ "patchedDependencies": { "@scope/native@1.2.3": "patches/a.patch" } })));
    let (ios, android) = both(&app);
    assert_ne!(ios.value, before.0.value);
    assert_ne!(android.value, before.1.value);
    assert_eq!(lines(&ios, "patch @scope/native ").len(), 1, "{:?}", ios.inputs);
    set_key(&app, "pnpm", None);
    write(&app, "patches/b.patch", "--- a/android/B.kt\n");
    write(&app, "pnpm-workspace.yaml", "patchedDependencies:\n  \"@scope/native@1.2.3\": patches/b.patch\n");
    let (ios2, android2) = both(&app);
    assert_ne!(ios2.value, before.0.value);
    assert_ne!(android2.value, before.1.value);
    assert_eq!(lines(&android2, "patch @scope/native ").len(), 1, "{:?}", android2.inputs);
}

#[test]
fn quoted_patched_dependencies_key_is_read() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let before = both(&app);
    write(&app, "patches/rn.patch", "--- a/React/y.mm\n");
    for yaml in
        ["\"patchedDependencies\":\n  react-native: patches/rn.patch\n", "'patchedDependencies':\n  react-native: patches/rn.patch\n"]
    {
        write(&app, "pnpm-workspace.yaml", yaml);
        let found = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap();
        assert_ne!(found.value, before.0.value, "{yaml}");
        assert_eq!(lines(&found, "patch react-native ").len(), 1, "{yaml}: {:?}", found.inputs);
    }
}

/// A workspace root above the app: `pnpm-workspace.yaml` with `yaml`, and the app in `apps/app`.
fn workspace(root: &Path, yaml: &str) -> PathBuf {
    write(root, "pnpm-workspace.yaml", yaml);
    write(root, "package.json", r#"{"name":"monorepo","private":true}"#);
    app(&root.join("apps/app"))
}

#[test]
fn patch_listed_in_a_workspace_root_above_the_app_changes_both_fingerprints() {
    let work = ferrobase_testlog::private_tempdir();
    let plain = workspace(&work.path().join("plain"), "packages:\n  - apps/*\n");
    let patched = workspace(
        &work.path().join("patched"),
        "packages:\n  - apps/*\npatchedDependencies:\n  react-native@0.88.0: patches/react-native.patch\n",
    );
    write(&work.path().join("patched"), "patches/react-native.patch", "--- a/ReactCommon/x.cpp\n");
    let (ios, android) = both(&plain);
    let (ios2, android2) = both(&patched);
    assert_ne!(ios.value, ios2.value);
    assert_ne!(android.value, android2.value);
    assert_eq!(lines(&ios2, "patch react-native ").len(), 1, "{:?}", ios2.inputs);
    let root = work.path().to_string_lossy().into_owned();
    assert!(!ios2.inputs.iter().any(|l| l.contains(&root) || l.contains("patches/")), "{:?}", ios2.inputs);

    // The root's package.json counts too.
    write(&work.path().join("plain"), "patches/rn.patch", "--- a/React/y.mm\n");
    write(
        &work.path().join("plain"),
        "package.json",
        r#"{"name":"monorepo","pnpm":{"patchedDependencies":{"react-native":"patches/rn.patch"}}}"#,
    );
    let (ios3, android3) = both(&plain);
    assert_ne!(ios.value, ios3.value);
    assert_ne!(android.value, android3.value);
}

#[test]
fn app_that_is_its_own_repository_gets_the_patches_of_the_workspace_root() {
    let work = ferrobase_testlog::private_tempdir();
    let plain = app(&work.path().join("plain/app"));
    let app = app(&work.path().join("outer/repo/app"));
    write(work.path(), "outer/pnpm-workspace.yaml", "patchedDependencies:\n  react-native: patches/rn.patch\n");
    write(work.path(), "outer/patches/rn.patch", "--- a/React/y.mm\n");
    let patched = both(&app);
    assert_ne!(patched, both(&plain));
    assert_eq!(lines(&patched.0, "patch react-native ").len(), 1, "{:?}", patched.0.inputs);
    // A nested repository (`.git` a directory) and a submodule (`.git` a file), at the app and above it:
    // pnpm finds the root all the same, and so does the fingerprint.
    for (place, as_file) in
        [("outer/repo/app/.git", false), ("outer/repo/.git", false), ("outer/repo/app/.git", true), ("outer/repo/.git", true)]
    {
        let git = work.path().join(place);
        if as_file {
            write(work.path(), place, "gitdir: ../.git/modules/app\n");
        } else {
            std::fs::create_dir_all(&git).unwrap();
        }
        assert_eq!(both(&app), patched, "{place} (file: {as_file})");
        if as_file { std::fs::remove_file(&git).unwrap() } else { std::fs::remove_dir_all(&git).unwrap() }
    }
}

#[test]
fn workspace_patch_path_out_of_the_workspace_root_is_an_error() {
    let work = ferrobase_testlog::private_tempdir();
    let app = workspace(&work.path().join("ws"), "patchedDependencies:\n  react-native: ../outside.patch\n");
    write(work.path(), "outside.patch", "--- a/React/y.mm\n");
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("../outside.patch"), "{error}");
    assert!(!error.to_string().contains(&*work.path().to_string_lossy()), "{error}");
}

#[test]
fn patch_of_react_native_changes_both_fingerprints() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let (ios, android) = both(&app);
    write(&app, "patches/react-native.patch", "--- a/React/Base/RCTBridge.mm\n+++ b/React/Base/RCTBridge.mm\n");
    set_key(&app, "pnpm", Some(serde_json::json!({ "patchedDependencies": { "react-native@0.88.0": "patches/react-native.patch" } })));
    let (ios2, android2) = both(&app);
    assert_ne!(ios.value, ios2.value);
    assert_ne!(android.value, android2.value);
    assert_eq!(lines(&android2, "patch ").len(), 1, "{:?}", android2.inputs);
    assert!(lines(&android2, "patch ")[0].starts_with("patch react-native "), "{:?}", android2.inputs);
    write(&app, "patches/react-native.patch", "--- a/ReactAndroid/x\n+++ b/ReactAndroid/x\n");
    let (ios3, android3) = both(&app);
    assert_ne!(ios2.value, ios3.value);
    assert_ne!(android2.value, android3.value);
}

#[test]
fn patch_of_a_js_only_package_changes_nothing() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let before = both(&app);
    write(&app, "patches/js-only.patch", "--- a/index.js\n+++ b/index.js\n");
    set_key(&app, "pnpm", Some(serde_json::json!({ "patchedDependencies": { "js-only": "patches/js-only.patch" } })));
    assert_eq!(both(&app), before);
}

#[test]
fn patches_of_the_workspace_file_count_and_a_missing_patch_is_an_error() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let (ios, android) = both(&app);
    write(&app, "patches/pkg-a@1.0.0.patch", "--- a/android/src/A.kt\n");
    write(
        &app,
        "pnpm-workspace.yaml",
        "nodeLinker: hoisted\npatchedDependencies:\n  # a comment\n  \"pkg-a@1.0.0\": 'patches/pkg-a@1.0.0.patch'\nallowBuilds:\n  esbuild: false\n",
    );
    let (ios2, android2) = both(&app);
    assert_ne!(ios.value, ios2.value);
    assert_ne!(android.value, android2.value);
    assert!(lines(&ios2, "patch pkg-a ").len() == 1, "{:?}", ios2.inputs);

    write(&app, "pnpm-workspace.yaml", "patchedDependencies:\n  pkg-a@1.0.0: patches/missing.patch\n");
    let error = fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("patches/missing.patch"), "{error}");

    // Ruling after Task 18: the file is read with the YAML reader of `ota patch`, so a flow map gives the same inputs
    // as the block form.
    for yaml in [
        "patchedDependencies: { pkg-a@1.0.0: patches/pkg-a@1.0.0.patch }\n",
        "patchedDependencies: {\n  \"pkg-a@1.0.0\": patches/pkg-a@1.0.0.patch\n}\n",
        "\"patchedDependencies\": {pkg-a@1.0.0: patches/pkg-a@1.0.0.patch} # the patches\n",
    ] {
        write(&app, "pnpm-workspace.yaml", yaml);
        let (ios3, android3) = both(&app);
        assert_eq!((&ios3.value, &android3.value), (&ios2.value, &android2.value), "{yaml}");
    }
    // A file that is not YAML, or a map that is not of texts, is an error, not an empty list.
    for yaml in ["patchedDependencies: { pkg-a: x.patch\n", "patchedDependencies:\n  - pkg-a\n", "patchedDependencies:\n  pkg-a: [a]\n"] {
        write(&app, "pnpm-workspace.yaml", yaml);
        let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
        assert_eq!(error.code(), "fingerprint", "{yaml}");
        assert!(error.to_string().contains("pnpm-workspace.yaml"), "{error}");
    }
}

#[test]
fn root_build_files_of_a_package_are_inputs_of_their_platform() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let pkg = app.join("node_modules/pkg-a");
    let mut last = both(&app);
    // (file, changes iOS, changes Android)
    for (file, ios_changes, android_changes) in [
        ("helper.rb", true, false),
        ("settings.gradle", false, true),
        ("settings.gradle.kts", false, true),
        ("CMakeLists.txt", true, true),
        ("flags.cmake", true, true),
        ("schema.json", true, true),
        // Not on the deny list: when in doubt, a file is an input.
        ("tsconfig.json", true, true),
        ("tsconfig.build.json", true, true),
        ("README.md", false, false),
    ] {
        write(&pkg, file, "x\n");
        let now = both(&app);
        assert_eq!(now.0.value != last.0.value, ios_changes, "{file}: iOS");
        assert_eq!(now.1.value != last.1.value, android_changes, "{file}: Android");
        last = now;
    }
    // package.json is not hashed as a file (its version is an input of its own).
    let text = std::fs::read_to_string(pkg.join("package.json")).unwrap();
    std::fs::write(pkg.join("package.json"), text.replace('}', ",\"description\":\"x\"}")).unwrap();
    assert_eq!(both(&app), last);
}

/// react-native-worklets and react-native-reanimated keep their shared C++ in `Common/`. On a file system that
/// ignores case (macOS) a lookup of `common` finds it, on Linux it does not: the fingerprint of one app was not
/// equal on the two hosts (fact N4). A native directory is found by its name in any case, and its files are
/// named with the name on the disk, on each host.
#[test]
fn a_native_directory_is_found_in_any_case_with_its_name_on_the_disk() {
    let work = ferrobase_testlog::private_tempdir();
    let upper = app(&work.path().join("upper"));
    let lower = app(&work.path().join("lower"));
    write(&upper.join("node_modules/pkg-a"), "Common/shared.cpp", "// shared\n");
    write(&lower.join("node_modules/pkg-a"), "common/shared.cpp", "// shared\n");
    let (ios, android) = both(&upper);
    for found in [&ios, &android] {
        assert!(found.packages.iter().any(|p| p.name == "pkg-a" && p.native_files == 4), "{:?}", found.packages);
    }
    // The name on the disk is part of the hash: `Common` and `common` are two inputs on each host.
    let (lower_ios, lower_android) = both(&lower);
    assert_ne!(ios.value, lower_ios.value);
    assert_ne!(android.value, lower_android.value);
    write(&upper.join("node_modules/pkg-a"), "Common/shared.cpp", "// changed\n");
    let (ios2, android2) = both(&upper);
    assert_ne!(ios.value, ios2.value);
    assert_ne!(android.value, android2.value);
}

/// Writes `file` in pkg-a, then changes it by hand: whether each change moves the iOS and the Android value.
fn hand_edit(app: &Path, file: &str) -> (bool, bool) {
    let pkg = app.join("node_modules/pkg-a");
    write(&pkg, file, "// first\n");
    let before = both(app);
    write(&pkg, file, "// edited by hand\n");
    let after = both(app);
    (after.0.value != before.0.value, after.1.value != before.1.value)
}

/// Each native source directory that the packages of the fixture and of the example use (their podspecs'
/// `source_files`, their Gradle and CMake files): a hand edit of a file in it changes the value of the platforms
/// that compile it.
#[test]
fn a_hand_edit_in_each_native_directory_changes_its_platforms() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    // (file, iOS changes, Android changes)
    for (file, ios, android) in [
        ("ios/Extra.m", true, false),
        // react-native-worklets, react-native-reanimated, react-native-gesture-handler.
        ("apple/worklets/Extra.mm", true, false),
        // React Native's own `React/`, `ReactApple/` and `Libraries/`: see
        // `react_native_directories_are_ios_directories_only_in_react_native`.
        ("React/Base/Extra.mm", true, false),
        ("android/src/main/Extra.kt", false, true),
        ("ReactAndroid/src/main/Extra.java", false, true),
        ("cpp/extra.cpp", true, true),
        ("common/cpp/extra.cpp", true, true),
        ("shared/extra.cpp", true, true),
        ("nitrogen/generated/shared/extra.hpp", true, true),
        ("ReactCommon/extra.cpp", true, true),
    ] {
        assert_eq!(hand_edit(&app, file), (ios, android), "{file}: (iOS changes, Android changes)");
    }
}

/// Writes pkg-a's `package.json` with this `codegenConfig` (`None`: without one).
fn set_codegen(app: &Path, config: Option<serde_json::Value>) {
    let mut json = serde_json::json!({ "name": "pkg-a", "version": "1.0.0" });
    if let Some(config) = config {
        json["codegenConfig"] = config;
    }
    write(&app.join("node_modules/pkg-a"), "package.json", &serde_json::to_string(&json).unwrap());
}

/// React Native's codegen writes native code (iOS and Android) from the specs below `codegenConfig.jsSrcsDir`:
/// a hand edit of a spec changes both values; a file outside that directory does not.
#[test]
fn the_codegen_specs_of_a_package_are_inputs_of_both_platforms() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(&app.join("node_modules/pkg-a"), "src/specs/NativeA.ts", "export interface Spec {}\n");
    let without = both(&app);
    set_codegen(&app, Some(serde_json::json!({ "name": "ASpec", "type": "modules", "jsSrcsDir": "./src/specs" })));
    let with = both(&app);
    assert_ne!(with.0.value, without.0.value);
    assert_ne!(with.1.value, without.1.value);
    let a = with.0.packages.iter().find(|p| p.name == "pkg-a").unwrap();
    // The podspec, ios/A.m, cpp/a.cpp, and the spec.
    assert_eq!(a.native_files, 4, "{:?}", with.0.packages);
    for (file, ios, android) in
        [("src/specs/NativeA.ts", true, true), ("src/specs/sub/NativeB.ts", true, true), ("src/other.ts", false, false)]
    {
        assert_eq!(hand_edit(&app, file), (ios, android), "{file}: (iOS changes, Android changes)");
    }
}

#[test]
fn a_codegen_directory_that_is_not_in_the_package_is_an_error() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(&app.join("node_modules/pkg-a"), "src/specs/NativeA.ts", "export interface Spec {}\n");
    for (dir, wanted) in [
        ("src/missing", "src/missing, which does not exist"),
        // The case of each name must match the disk (macOS would open it).
        ("src/Specs", "src/Specs, which does not exist"),
        ("../outside", "is not a path in the package"),
        ("src/../../outside", "is not a path in the package"),
        ("/abs", "is not a path in the package"),
        ("", "is not a path in the package"),
    ] {
        set_codegen(&app, Some(serde_json::json!({ "jsSrcsDir": dir })));
        let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
        assert!(error.to_string().contains(wanted), "{dir:?}: {error}");
    }
    set_codegen(&app, Some(serde_json::json!({ "jsSrcsDir": 7 })));
    let error = fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("codegenConfig.jsSrcsDir"), "{error}");
}

/// The parts of `jsSrcsDir` are normalized as codegen reads the path: `.` (the package root), `./`, `src/./specs`
/// and `src//specs` name the specs too.
#[test]
fn the_codegen_directory_is_read_with_normalized_parts() {
    for (dir, spec) in [
        (".", "NativeRoot.ts"),
        ("./", "NativeRoot.ts"),
        ("src/./specs", "src/specs/NativeA.ts"),
        ("src//specs", "src/specs/NativeA.ts"),
        ("src/specs", "src/specs/NativeA.ts"),
        ("src/../src/specs", "src/specs/NativeA.ts"),
    ] {
        let work = ferrobase_testlog::private_tempdir();
        let app = app(&work.path().join("app"));
        write(&app.join("node_modules/pkg-a"), "src/specs/NativeA.ts", "export interface Spec {}\n");
        write(&app.join("node_modules/pkg-a"), "NativeRoot.ts", "export interface Spec {}\n");
        set_codegen(&app, Some(serde_json::json!({ "name": "A", "type": "modules", "jsSrcsDir": dir })));
        assert_eq!(hand_edit(&app, spec), (true, true), "{dir:?}: {spec}");
    }
}

/// Build files at any depth of a package: CocoaPods loads `scripts/*.rb` (`require_relative` in the podspecs of
/// worklets and gesture-handler), Gradle and CMake include files from other directories.
#[test]
fn a_hand_edit_of_a_build_file_at_any_depth_changes_its_platforms() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    for (file, ios, android) in [
        ("scripts/worklets_utils.rb", true, false),
        ("third-party-podspecs/extra.podspec", true, false),
        ("gradle/extra.gradle", false, true),
        ("gradle/extra.gradle.kts", false, true),
        ("native-core/rn-core.cmake", true, true),
        ("native-core/CMakeLists.txt", true, true),
        // In android/: an Android input only (android/ is the Android tree).
        ("android/CMakeLists.txt", false, true),
        // JavaScript and JSON below the root are no build files.
        ("src/index.js", false, false),
        ("lib/module/package.json", false, false),
    ] {
        assert_eq!(hand_edit(&app, file), (ios, android), "{file}: (iOS changes, Android changes)");
    }
}

/// Each fixed name is looked up with the case of the name on the disk, so that a file system that ignores case
/// (macOS) gives the value of one that does not (Linux). Each part of this test fails on a file system that ignores
/// case when a lookup is not exact.
#[test]
fn each_name_lookup_is_exact_on_each_file_system() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let before = both(&app);

    // `Android/build.gradle` is no `android/build.gradle`: no native code for Android.
    package(&app, "pkg-c", "1.0.0", &[("Android/build.gradle", "// gradle\n")]);
    set_key(&app, "devDependencies", Some(serde_json::json!({ "pkg-c": "1.0.0" })));
    let (ios, android) = both(&app);
    assert!(!android.packages.iter().any(|p| p.name == "pkg-c"), "{:?}", android.packages);
    assert_eq!((ios.value.as_str(), android.value.as_str()), (before.0.value.as_str(), before.1.value.as_str()));

    // A dependency `pkg-d` whose directory is `Pkg-D` is not installed.
    package(&app, "Pkg-D", "1.0.0", &[("pkg-d.podspec", "Pod::Spec.new\n"), ("android/build.gradle", "// gradle\n")]);
    set_key(&app, "devDependencies", Some(serde_json::json!({ "pkg-d": "1.0.0" })));
    let (ios, android) = both(&app);
    for found in [&ios, &android] {
        assert!(!found.packages.iter().any(|p| p.name.eq_ignore_ascii_case("pkg-d")), "{:?}", found.packages);
    }

    // `Vite.config.ts` is no Vite config file.
    std::fs::rename(app.join("vite.config.ts"), app.join("Vite.config.ts")).unwrap();
    let (ios, _) = both(&app);
    assert!(lines(&ios, "app-config ").is_empty(), "{:?}", ios.inputs);
    std::fs::rename(app.join("Vite.config.ts"), app.join("vite.config.ts")).unwrap();

    // A listed native file in another case does not exist.
    set_key(&app, "ferrobase", Some(serde_json::json!({ "nativeFiles": { "ios": ["IOS-extra/Extra.plist"] } })));
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("IOS-extra/Extra.plist, which does not exist"), "{error}");
    set_key(&app, "ferrobase", None);

    // React Native's Hermes version file in another case does not exist.
    let sdks = app.join("node_modules/react-native/sdks");
    std::fs::rename(sdks.join("hermes-engine"), sdks.join("Hermes-engine")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("sdks/hermes-engine/version.properties"), "{error}");
}

#[test]
fn peer_dependencies_of_the_app_are_candidates() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    package(&app, "peer-native", "1.0.0", &[("peer.podspec", "Pod::Spec.new\n"), ("android/build.gradle", "//\n")]);
    let before = both(&app);
    set_key(&app, "peerDependencies", Some(serde_json::json!({ "peer-native": "*" })));
    let (ios, android) = both(&app);
    assert_ne!(ios.value, before.0.value);
    assert_ne!(android.value, before.1.value);
    assert!(ios.packages.iter().any(|p| p.name == "peer-native"), "{:?}", ios.packages);
}

#[test]
fn editor_and_install_files_are_not_inputs() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let before = both(&app);
    for name in [
        "ios/.DS_Store",
        "ios/A.xcodeproj/xcuserdata/me.xcuserdatad/x.plist",
        "ios/.build/x",
        "ios/Pods/x",
        "android/.idea/x.xml",
        "android/local.properties",
    ] {
        write(&app.join("node_modules/pkg-a"), name, "machine state\n");
    }
    assert_eq!(both(&app), before);
}

#[test]
fn listed_directory_is_hashed_file_by_file() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    set_key(&app, "ferrobase", Some(serde_json::json!({ "nativeFiles": { "android": ["android-extra"] } })));
    write(&app, "android-extra/values/strings.xml", "<resources/>\n");
    write(&app, "android-extra/.DS_Store", "finder\n");
    let (ios, android) = both(&app);
    let files = lines(&android, "app-native-file ");
    assert_eq!(files.len(), 2, "{:?}", android.inputs);
    assert!(files[0].starts_with("app-native-file android-extra/network.xml "), "{files:?}");
    assert!(files[1].starts_with("app-native-file android-extra/values/strings.xml "), "{files:?}");
    write(&app, "android-extra/values/strings.xml", "<resources><string name=\"a\">b</string></resources>\n");
    let (ios2, android2) = both(&app);
    assert_eq!(ios.value, ios2.value);
    assert_ne!(android.value, android2.value);
}

#[test]
fn listed_path_out_of_the_app_or_absolute_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(work.path(), "outside.xml", "<x/>\n");
    set_key(&app, "ferrobase", Some(serde_json::json!({ "nativeFiles": { "android": ["../outside.xml"] } })));
    let error = fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap_err();
    assert!(matches!(error, BuildError::FileRefused { .. }), "{error:?}");
    assert!(!error.to_string().contains(&*work.path().to_string_lossy()), "{error}");

    let absolute = work.path().join("outside.xml").to_string_lossy().into_owned();
    set_key(&app, "ferrobase", Some(serde_json::json!({ "nativeFiles": { "android": [absolute] } })));
    let error = fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("is not a path in the app"), "{error}");
}

#[test]
fn bundled_package_of_one_that_is_not_installed_is_an_error() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    package(&app, "one", "2.24.0", &[("react-native-config.cjs", "const bundledNativePackages = ['missing-native']\n")]);
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("missing-native"), "{error}");
}

#[test]
fn bundled_list_may_have_line_breaks_around_the_equals_sign() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    package(&app, "one", "2.24.0", &[("react-native-config.cjs", "const bundledNativePackages\n  =\n  [\n 'nitro' ,\n]\n")]);
    package(&app, "nitro", "0.1.0", &[("nitro.podspec", "Pod::Spec.new\n")]);
    let found = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap();
    assert!(found.packages.iter().any(|p| p.name == "nitro"), "{:?}", found.packages);
    write(&app.join("node_modules/one"), "react-native-config.cjs", "const bundledNativePackages == ['nitro']\n");
    assert_eq!(fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err().code(), "fingerprint");
}

#[test]
fn other_vite_config_names_are_inputs() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let mut last = both(&app);
    for name in ["vite.config.mts", "vite.config.cts", "vite.config.js", "vite.config.mjs", "vite.config.cjs"] {
        write(&app, name, "export default {}\n");
        let now = both(&app);
        assert_ne!(now.0.value, last.0.value, "{name}");
        assert_ne!(now.1.value, last.1.value, "{name}");
        assert_eq!(lines(&now.0, &format!("app-config {name} ")).len(), 1, "{:?}", now.0.inputs);
        last = now;
    }
}

#[test]
fn an_unreadable_native_directory_is_an_error() {
    use std::os::unix::fs::PermissionsExt;
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let ios = app.join("node_modules/pkg-a/ios");
    std::fs::set_permissions(&ios, std::fs::Permissions::from_mode(0o000)).unwrap();
    let result = fingerprint(&app, Platform::Ios, BYTECODE_VERSION);
    std::fs::set_permissions(&ios, std::fs::Permissions::from_mode(0o755)).unwrap();
    let error = result.unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("node_modules/pkg-a/ios"), "{error}");
    assert!(!error.to_string().contains(&*work.path().to_string_lossy()), "{error}");
}

/// The native binary starts the component of its native app name, and the bundle registers the app under
/// `ferrobase.nativeAppName` (else the package name). A new name needs a new binary: the fingerprint changes.
#[test]
fn native_app_name_is_an_input_of_both_platforms() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    // The stand-in app has no nativeAppName: the package name counts.
    let (ios, android) = both(&app);
    assert_eq!(lines(&ios, "native-app-name"), vec![r#"native-app-name "stand-in""#]);
    assert_eq!(lines(&android, "native-app-name"), vec![r#"native-app-name "stand-in""#]);
    set_key(&app, "name", Some(serde_json::json!("renamed")));
    let (ios_renamed, android_renamed) = both(&app);
    assert_ne!(ios.value, ios_renamed.value);
    assert_ne!(android.value, android_renamed.value);

    let mut config = serde_json::json!({ "nativeFiles": { "ios": ["ios-extra/Extra.plist"], "android": ["android-extra/network.xml"] } });
    config["nativeAppName"] = serde_json::json!("Fixture");
    set_key(&app, "ferrobase", Some(config.clone()));
    let (ios_key, android_key) = both(&app);
    assert_eq!(lines(&ios_key, "native-app-name"), vec![r#"native-app-name "Fixture""#]);
    assert_ne!(ios_renamed.value, ios_key.value);
    assert_ne!(android_renamed.value, android_key.value);
    // With the key, the package name no longer counts.
    set_key(&app, "name", Some(serde_json::json!("stand-in")));
    assert_eq!(both(&app), (ios_key.clone(), android_key.clone()));
    config["nativeAppName"] = serde_json::json!("Other");
    set_key(&app, "ferrobase", Some(config.clone()));
    let (ios_other, android_other) = both(&app);
    assert_ne!(ios_key.value, ios_other.value);
    assert_ne!(android_key.value, android_other.value);

    // A key of a wrong form is the error of build-native.
    config["nativeAppName"] = serde_json::json!("");
    set_key(&app, "ferrobase", Some(config));
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "native_app_name", "{error}");
}

#[test]
fn the_debug_network_file_is_not_an_input_of_the_release_fingerprint() {
    // The e2e fixture keeps the release config at e2e-network/network_security_config.xml (listed) and the debug
    // overlay under e2e-network/debug/ (not listed): the overlay only reaches the debug build type.
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(&app, "android-extra/debug/network_security_config.xml", "<network-security-config/>\n");
    let before = both(&app);
    write(
        &app,
        "android-extra/debug/network_security_config.xml",
        "<network-security-config><base-config cleartextTrafficPermitted=\"true\"/></network-security-config>\n",
    );
    write(&app, "android-extra/debug/AndroidManifest.xml", "<manifest/>\n");
    assert_eq!(both(&app), before);

    // The real fixture lists the one release file and no directory that holds the debug overlay.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2e-native/fixture/package.json");
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
    assert_eq!(json["ferrobase"]["nativeFiles"]["android"], serde_json::json!(["e2e-network/network_security_config.xml"]));
}

/// Writes `file` in pkg-a and gives whether the write moved the iOS and the Android value.
fn added(app: &Path, file: &str) -> (bool, bool) {
    let before = both(app);
    write(&app.join("node_modules/pkg-a"), file, "added\n");
    let after = both(app);
    (after.0.value != before.0.value, after.1.value != before.1.value)
}

/// The value does not depend on the order in which a directory read gives the files (APFS sorts the names, ext4
/// and tmpfs do not): two apps whose native files were made in other orders have one value.
#[test]
fn the_order_of_a_directory_read_does_not_change_it() {
    let work = ferrobase_testlog::private_tempdir();
    let first = app(&work.path().join("first"));
    let second = app(&work.path().join("second"));
    let files: Vec<String> = (0..40).map(|i| format!("Core/f{i:02}.cpp")).collect();
    for file in &files {
        write(&first.join("node_modules/pkg-a"), file, file);
    }
    for file in files.iter().rev() {
        write(&second.join("node_modules/pkg-a"), file, file);
    }
    assert_eq!(both(&first), both(&second));
}

/// The files of editors and IDEs are no inputs, at any depth, as in the app's own trees.
#[test]
fn editor_and_ide_files_are_not_inputs() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    for file in [
        "android/.project",
        "android/.classpath",
        "android/.settings/org.eclipse.buildship.core.prefs",
        "android/pkg-a.iml",
        "android/.externalNativeBuild/cmake/x.cpp",
        "ios/A.m~",
        "ios/.A.m.swp",
        "cpp/.cache/a.cpp",
        ".vscode/settings.json",
    ] {
        assert_eq!(added(&app, file), (false, false), "{file}");
    }
}

/// Every file of a native package is an input wherever it is, unless the deny list names it: JavaScript and
/// TypeScript sources and their maps (not codegen specs), `package.json`, Markdown and licence text. A file of an
/// iOS-only or Android-only kind is an input of that platform only; any other file outside a platform directory is
/// an input of both.
#[test]
fn every_file_of_a_native_package_is_an_input_unless_the_deny_list_names_it() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    for (file, ios, android) in [
        ("Core/MMKV.cpp", true, true),
        ("Core/MMKV.h", true, true),
        ("Core/aes/aes.c", true, true),
        ("Core/aes/aes.cc", true, true),
        ("Core/MMKV.hpp", true, true),
        ("Core/config.json", true, true),
        ("Core/flags.properties", true, true),
        ("Sources/Thing.swift", true, false),
        ("Sources/Thing.m", true, false),
        ("Sources/Thing.mm", true, false),
        ("Podfile", true, false),
        ("java/Thing.kt", false, true),
        ("java/Thing.java", false, true),
        // A file that a build script reads by name (react-native-worklets' `staticFlags.json`).
        ("src/featureFlags/staticFlags.json", true, true),
        ("docs/notes.json", true, true),
        ("docs/notes.properties", true, true),
        ("Libraries/Image/Image.ios.js", false, false),
        ("Libraries/Image/Image.d.ts", false, false),
        ("lib/index.mjs", false, false),
        ("lib/index.cjs", false, false),
        ("lib/index.jsx", false, false),
        ("lib/index.tsx", false, false),
        ("lib/index.js.map", false, false),
        ("lib/index.js.flow", false, false),
        ("lib/module/package.json", false, false),
        ("README.md", false, false),
        ("docs/guide.markdown", false, false),
        ("LICENSE", false, false),
        ("LICENSE.txt", false, false),
        ("LICENCE.md", false, false),
        ("COPYING", false, false),
    ] {
        assert_eq!(added(&app, file), (ios, android), "{file}: (iOS changes, Android changes)");
    }
}

/// The review of the fingerprint round (probe `probe_files`): native inputs that a list of extensions missed. Each
/// is an input of the platforms that build it; build output, JavaScript and editor copies are not.
#[test]
fn native_inputs_of_each_kind_are_inputs_of_their_platforms() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let mut wrong = vec![];
    for (file, want) in [
        ("android/src/main/AndroidManifest.xml", (false, true)),
        ("android/src/main/res/values/strings.xml", (false, true)),
        ("android/src/main/res/xml/file_paths.xml", (false, true)),
        ("android/proguard-rules.pro", (false, true)),
        ("android/consumer-rules.pro", (false, true)),
        ("android/libs/x.aar", (false, true)),
        ("android/libs/x.jar", (false, true)),
        ("android/src/main/jniLibs/arm64-v8a/libx.so", (false, true)),
        ("android/src/main/aidl/x/I.aidl", (false, true)),
        ("ios/PrivacyInfo.xcprivacy", (true, false)),
        ("ios/Info.plist", (true, false)),
        ("ios/X.xcframework/ios-arm64/X.framework/X", (true, false)),
        ("ios/libx.a", (true, false)),
        ("ios/View.xib", (true, false)),
        ("ios/module.modulemap", (true, false)),
        ("ios/Shaders.metal", (true, false)),
        ("ios/X.xcodeproj/project.pbxproj", (true, false)),
        ("cpp/x.hh", (true, true)),
        ("cpp/x.hxx", (true, true)),
        ("cpp/x.inl", (true, true)),
        ("cpp/x.ipp", (true, true)),
        ("cpp/x.cxx", (true, true)),
        ("cpp/x.S", (true, true)),
        ("cpp/x.inc", (true, true)),
        ("cpp/x.CPP", (true, true)),
        ("Libraries/shared.cpp", (true, true)),
        ("React/shared.cpp", (true, true)),
        ("Libraries/Foo.js", (false, false)),
        ("ReactAndroid/hermes-engine/build/gen/x.cpp", (false, false)),
        ("android/app/build/generated/x.java", (false, false)),
        ("ios/DerivedData/x.o", (false, false)),
        ("DerivedData/x.o", (false, false)),
        ("ios/A.m.orig", (false, false)),
        ("ios/A.m.bak", (false, false)),
        ("ios/A.m.rej", (false, false)),
        ("android/.idea/x.xml", (false, false)),
        ("expo-module.config.json", (true, true)),
    ] {
        let got = added(&app, file);
        if got != want {
            wrong.push(format!("{file}: got {got:?}, want {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A linked package with Nitro modules, as `native/` (`@ferrobase/native`) is: no `codegenConfig`, specs and getters
/// in TypeScript, nitrogen's output committed. Nitrogen's shared output is an input of both platforms. The TypeScript
/// below `src/` (the specs and the getters) is not: the bundle has it, and its native output is the input.
#[test]
fn a_nitro_package_hashes_its_generated_code_and_not_its_typescript() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    package(
        &app,
        "@ferrobase/native",
        "0.0.0",
        &[
            ("FerrobaseNative.podspec", "Pod::Spec.new\n"),
            ("nitro.json", "{\"cxxNamespace\": [\"ferrobase\"]}\n"),
            ("android/build.gradle", "// gradle\n"),
            ("android/CMakeLists.txt", "add_library(FerrobaseNative)\n"),
            ("ios/download/HybridFerrobaseDownload.swift", "// swift\n"),
            ("nitrogen/generated/shared/c++/HybridFerrobaseDownloadSpec.hpp", "// hpp\n"),
            ("nitrogen/generated/shared/c++/HybridFerrobaseDownloadSpec.cpp", "// cpp\n"),
            ("src/index.ts", "export const ferrobaseDownloadApiVersion = 1\n"),
            ("src/specs/FerrobaseDownload.nitro.ts", "export interface FerrobaseDownload {}\n"),
        ],
    );
    let text = std::fs::read_to_string(app.join("package.json")).unwrap();
    let listed = text.replace("\"js-only\": \"1.0.0\"", "\"js-only\": \"1.0.0\", \"@ferrobase/native\": \"0.0.0\"");
    std::fs::write(app.join("package.json"), listed).unwrap();
    let (ios, android) = both(&app);
    for found in [&ios, &android] {
        assert!(found.packages.iter().any(|p| p.name == "@ferrobase/native"), "{:?}", found.packages);
    }

    write(&app, "node_modules/@ferrobase/native/nitrogen/generated/shared/c++/HybridFerrobaseDownloadSpec.hpp", "// hpp, changed\n");
    let (ios2, android2) = both(&app);
    assert_ne!(ios.value, ios2.value, "a change of nitrogen's shared output changes the iOS value");
    assert_ne!(android.value, android2.value, "a change of nitrogen's shared output changes the Android value");

    write(&app, "node_modules/@ferrobase/native/src/index.ts", "export const ferrobaseDownloadApiVersion = 2\n");
    write(&app, "node_modules/@ferrobase/native/src/specs/FerrobaseDownload.nitro.ts", "export interface FerrobaseDownload { a: 1 }\n");
    let (ios3, android3) = both(&app);
    assert_eq!(ios2.value, ios3.value, "a change of the TypeScript below src/ keeps the iOS value");
    assert_eq!(android2.value, android3.value, "a change of the TypeScript below src/ keeps the Android value");
}

/// `Libraries/`, `React/` and `ReactApple/` are iOS directories in React Native itself only: in another package such
/// a directory holds code of both platforms.
#[test]
fn react_native_directories_are_ios_directories_only_in_react_native() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(&app.join("node_modules/react-native"), "android/build.gradle", "// gradle\n");
    let rn = app.join("node_modules/react-native");
    for file in ["Libraries/Image/Extra.mm", "React/Base/Extra.cpp", "ReactApple/Extra.cpp"] {
        let before = both(&app);
        write(&rn, file, "// added\n");
        let after = both(&app);
        assert_eq!((after.0.value != before.0.value, after.1.value != before.1.value), (true, false), "{file}");
    }
    for file in ["Libraries/Extra.cpp", "React/Extra.cpp", "ReactApple/Extra.cpp"] {
        assert_eq!(added(&app, file), (true, true), "pkg-a {file}");
    }
}

/// A symlink in a package is followed: its target's content is hashed under the link's path.
#[test]
fn a_symlink_in_a_package_is_followed() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(&app, "shared-src/Real.mm", "// real\n");
    let before = both(&app);
    std::os::unix::fs::symlink(app.join("shared-src/Real.mm"), app.join("node_modules/pkg-a/ios/Linked.mm")).unwrap();
    let linked = both(&app);
    assert_ne!(linked.0.value, before.0.value, "a new link is an input");
    write(&app, "shared-src/Real.mm", "// real, changed\n");
    let changed = both(&app);
    assert_ne!(changed.0.value, linked.0.value, "a change of the link's target is an input");
    // A linked directory too.
    write(&app, "shared-dir/Extra.mm", "// extra\n");
    std::os::unix::fs::symlink(app.join("shared-dir"), app.join("node_modules/pkg-a/ios/Shared")).unwrap();
    let with_dir = both(&app);
    assert_ne!(with_dir.0.value, changed.0.value, "a linked directory is an input");
}

#[test]
fn a_symlink_out_of_the_workspace_or_a_loop_is_an_error() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(work.path(), "outside/Secret.mm", "// secret\n");
    let link = app.join("node_modules/pkg-a/ios/Secret.mm");
    std::os::unix::fs::symlink(work.path().join("outside/Secret.mm"), &link).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("outside the workspace"), "{error}");
    std::fs::remove_file(&link).unwrap();
    // A loop through directories outside the package: the walk enters `shared/` again by `shared/back`.
    write(&app, "shared/Extra.mm", "// extra\n");
    std::os::unix::fs::symlink(app.join("shared"), app.join("shared/back")).unwrap();
    std::os::unix::fs::symlink(app.join("shared"), app.join("node_modules/pkg-a/ios/shared")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("symlink loop"), "{error}");
}

/// The link probes of the reviews: a dangling link is an error only where its file would be an input; the files of a
/// linked directory are read under the link's path; a loop is an error that names the link, and a fan of links is an
/// error that names the fan; a link out of the workspace is no error where no input is read.
#[test]
fn symlinks_in_a_package_are_read_once_and_a_dangling_input_is_an_error() {
    use std::os::unix::fs::symlink;
    let pkg = |app: &Path| app.join("node_modules/pkg-a");
    let files = |app: &Path| {
        let (ios, android) = both(app);
        let count = |found: &Fingerprint| found.packages.iter().find(|p| p.name == "pkg-a").map(|p| p.native_files);
        (count(&ios), count(&android), ios.value, android.value)
    };

    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let base = files(&app);
    symlink("nope.m", pkg(&app).join("ios/Gone.m")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("ios/Gone.m") && error.to_string().contains("does not exist"), "{error}");
    std::fs::remove_file(pkg(&app).join("ios/Gone.m")).unwrap();

    std::fs::create_dir_all(pkg(&app).join("docs")).unwrap();
    symlink("nope", pkg(&app).join("docs/x.md")).unwrap();
    write(work.path(), "out/readme.md", "x");
    symlink(work.path().join("out/readme.md"), pkg(&app).join("docs/y.md")).unwrap();
    assert_eq!(files(&app), base, "a link that is no input is not read");

    // A link to a directory of the package: its files are read under the link's path too.
    symlink("cpp", pkg(&app).join("cpp2")).unwrap();
    let linked = files(&app);
    assert_eq!((linked.0, linked.1), (base.0.map(|n| n + 1), base.1.map(|n| n + 1)), "cpp2/a.cpp is an input");
    write(&pkg(&app), "cpp/a.cpp", "// changed through cpp2 too\n");
    let edited = files(&app);
    assert_ne!((&edited.2, &edited.3), (&linked.2, &linked.3));
    std::fs::remove_file(pkg(&app).join("cpp2")).unwrap();

    // A link back to a directory that the walk is in: an error that names the link.
    symlink(".", pkg(&app).join("ios/self")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("ios/self") && error.to_string().contains("symlink loop"), "{error}");
    std::fs::remove_file(pkg(&app).join("ios/self")).unwrap();
    std::fs::create_dir_all(pkg(&app).join("A")).unwrap();
    std::fs::create_dir_all(pkg(&app).join("B")).unwrap();
    symlink("../B", pkg(&app).join("A/b")).unwrap();
    symlink("../A", pkg(&app).join("B/a")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("A/b/a") && error.to_string().contains("symlink loop"), "{error}");
    std::fs::remove_dir_all(pkg(&app).join("A")).unwrap();
    std::fs::remove_dir_all(pkg(&app).join("B")).unwrap();

    // A fan of links that doubles at each level: the error says so, not only that the package is large.
    write(&pkg(&app), "d0/x.cpp", "x");
    for i in 1..=24 {
        std::fs::create_dir_all(pkg(&app).join(format!("d{i}"))).unwrap();
        symlink(format!("../d{}", i - 1), pkg(&app).join(format!("d{i}/a"))).unwrap();
        symlink(format!("../d{}", i - 1), pkg(&app).join(format!("d{i}/b"))).unwrap();
    }
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("fan of symlinks") && error.to_string().contains("d0"), "{error}");
}

/// The review probe `probe_admitted_files`: for each file added to pkg-a, whether the iOS and the Android value move.
#[test]
fn each_kind_of_file_is_admitted_or_denied_as_the_rules_say() {
    let mut wrong = vec![];
    for (file, want) in [
        ("README", (false, false)),
        ("CHANGELOG", (false, false)),
        ("src/data.json", (true, true)),
        ("tsconfig.json", (true, true)),
        ("src/__tests__/__snapshots__/a.test.tsx.snap", (true, true)),
        ("src/__tests__/a.test.ts", (false, false)),
        ("src/types.d.ts", (false, false)),
        ("yarn.lock", (true, true)),
        ("src/logo.png", (true, true)),
        ("docs/guide.mdx", (false, false)),
        ("example/App.tsx", (false, false)),
        ("example/ios/Podfile", (true, false)),
        ("android/src/test/java/a/ATest.kt", (false, true)),
        ("ios/Tests/ATests.swift", (true, false)),
        ("CMakeLists.txt", (true, true)),
        ("scripts/gen.sh", (true, true)),
        ("ios/en.lproj/Localizable.strings", (true, false)),
        ("ios/Assets.xcassets/Contents.json", (true, false)),
        ("fonts/A.ttf", (true, true)),
        ("Package.swift", (true, false)),
        ("gradle.properties", (true, true)),
        ("src/nested/package.json", (false, false)),
        ("app.plugin.js", (false, false)),
        ("react-native.config.js", (false, false)),
        ("LICENSE-THIRD-PARTY.txt", (false, false)),
        ("Gemfile", (true, true)),
        (".npmignore", (false, false)),
        // `build` below a native source root (`cpp`, `jni`, `vendor`, `java`, `kotlin`) is a source directory.
        ("android/src/main/cpp/build/gen.cpp", (false, true)),
        ("android/src/main/cpp/Pods/x.h", (false, true)),
        ("android/src/main/jni/build/x.cpp", (false, true)),
        ("ios/vendor/build/lib.a", (true, false)),
        ("android/src/main/kotlin/a/build/B.kt", (false, true)),
        ("android/src/main/java/a/build/B.java", (false, true)),
        ("common/cpp/build/x.cpp", (true, true)),
        // At the root or one level below it, `build` is build output.
        ("cpp/build/x.cpp", (false, false)),
        ("src/build/x.cpp", (false, false)),
        ("android/build/generated/x.java", (false, false)),
        ("android/app/build/generated/x.java", (false, false)),
        ("android/app/build.gradle", (false, true)),
    ] {
        let work = ferrobase_testlog::private_tempdir();
        let app = app(&work.path().join("app"));
        let got = added(&app, file);
        if got != want {
            wrong.push(format!("{file}: got {got:?}, want {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The review probe `probe_false_equal`: an edit behind a link or in a codegen source moves the value.
#[test]
fn an_edit_behind_a_link_or_in_a_codegen_source_changes_the_value() {
    use std::os::unix::fs::symlink;
    let edit = |setup: &dyn Fn(&Path), file: &str| {
        let work = ferrobase_testlog::private_tempdir();
        let app = app(&work.path().join("app"));
        let pkg = app.join("node_modules/pkg-a");
        setup(&pkg);
        let before = both(&app);
        write(&pkg, file, "edited\n");
        let after = both(&app);
        (after.0.value != before.0.value, after.1.value != before.1.value)
    };
    // The files of a linked directory are read under the link's path, whatever the real path of the target is.
    let hidden = |pkg: &Path| {
        write(pkg, ".prebuilt/X.xcframework/ios-arm64/X.framework/X", "v1");
        symlink("../.prebuilt", pkg.join("ios/Frameworks")).unwrap();
    };
    assert_eq!(edit(&hidden, ".prebuilt/X.xcframework/ios-arm64/X.framework/X"), (true, false), "a link to a hidden directory");
    let build = |pkg: &Path| {
        write(pkg, "build/native/X.m", "v1");
        symlink("../build/native", pkg.join("ios/Gen")).unwrap();
    };
    assert_eq!(edit(&build, "build/native/X.m"), (true, false), "a link to a build directory");
    let modules = |pkg: &Path| {
        write(pkg, "node_modules/dep/ios/D.m", "v1");
        symlink("../node_modules/dep/ios", pkg.join("ios/Dep")).unwrap();
    };
    assert_eq!(edit(&modules, "node_modules/dep/ios/D.m"), (true, false), "a link into node_modules");
    let file_link = |pkg: &Path| {
        write(pkg, "shared/Real.kt", "v1");
        symlink("../shared/Real.kt", pkg.join("android/Real.kt")).unwrap();
    };
    assert_eq!(edit(&file_link, "shared/Real.kt"), (false, true), "a link to a file");
    // `jsSrcsDir` that is a link.
    let linked_specs = |pkg: &Path| {
        write(pkg, "src/specs/NativeA.ts", "export interface Spec { a(): void }\n");
        symlink("src/specs", pkg.join("spec")).unwrap();
        write(
            pkg,
            "package.json",
            r#"{"name":"pkg-a","version":"1.0.0","codegenConfig":{"name":"A","type":"modules","jsSrcsDir":"spec"}}"#,
        );
    };
    assert_eq!(edit(&linked_specs, "src/specs/NativeA.ts"), (true, true), "jsSrcsDir is a link");
    // `codegenConfig` with no `jsSrcsDir`: codegen reads the specs below the package root (`ReactPlugin.kt`).
    let root_specs = |pkg: &Path| {
        write(pkg, "src/NativeA.ts", "export interface Spec { a(): void }\n");
        write(pkg, "package.json", r#"{"name":"pkg-a","version":"1.0.0","codegenConfig":{"name":"A","type":"modules"}}"#);
    };
    assert_eq!(edit(&root_specs, "src/NativeA.ts"), (true, true), "codegen with no jsSrcsDir");
    // Only scripts become inputs there: documents stay denied.
    assert_eq!(edit(&root_specs, "README.md"), (false, false), "codegen with no jsSrcsDir, a document");
    // The form of React Native itself: `codegenConfig.libraries[].jsSrcsDir`. Only those directories are codegen
    // sources.
    let libraries = |pkg: &Path| {
        write(pkg, "src/NativeA.ts", "export interface Spec { a(): void }\n");
        write(pkg, "lib/other.js", "export const x = 1\n");
        write(
            pkg,
            "package.json",
            r#"{"name":"pkg-a","version":"1.0.0","codegenConfig":{"libraries":[{"name":"A","type":"all","jsSrcsDir":"src"}]}}"#,
        );
    };
    assert_eq!(edit(&libraries, "src/NativeA.ts"), (true, true), "libraries[].jsSrcsDir");
    assert_eq!(edit(&libraries, "lib/other.js"), (false, false), "a script outside libraries[].jsSrcsDir");
}

/// The review probe `probe_caps_and_links`: the limits, a link out of the workspace, a loop and a fan through
/// directories outside the package.
#[test]
fn the_limits_and_links_outside_the_package_give_clear_errors() {
    use std::os::unix::fs::symlink;
    let error = |setup: &dyn Fn(&Path, &Path)| {
        let work = ferrobase_testlog::private_tempdir();
        let app = app(&work.path().join("app"));
        setup(work.path(), &app);
        fingerprint(&app, Platform::Ios, BYTECODE_VERSION).map(|found| found.value).map_err(|e| e.to_string())
    };
    let depth = |dirs: usize| {
        move |_: &Path, app: &Path| {
            let deep: String = (0..dirs).map(|i| format!("d{i}/")).collect();
            write(&app.join("node_modules/pkg-a"), &format!("{deep}x.cpp"), "x");
        }
    };
    assert!(error(&depth(FINGERPRINT_MAX_DEPTH - 1)).is_ok());
    assert!(error(&depth(FINGERPRINT_MAX_DEPTH)).unwrap_err().contains("deeper than"));
    let outside = error(&|work, app| {
        write(work, "ext/a/x.cpp", "x");
        symlink(work.join("ext/a"), app.join("node_modules/pkg-a/ext")).unwrap();
    });
    assert!(outside.unwrap_err().contains("outside the workspace"));
    let looped = error(&|_, app| {
        write(app, "pnpm-workspace.yaml", "packages: []\n");
        write(app, "other/x.cpp", "x");
        symlink(app.join("other"), app.join("other/loop")).unwrap();
        symlink(app.join("other"), app.join("node_modules/pkg-a/o")).unwrap();
    })
    .unwrap_err();
    assert!(looped.contains("o/loop") && looped.contains("symlink loop"), "{looped}");
    let fan = error(&|_, app| {
        write(app, "pnpm-workspace.yaml", "packages: []\n");
        write(app, "fan/d0/x.cpp", "x");
        for i in 1..=20 {
            std::fs::create_dir_all(app.join(format!("fan/d{i}"))).unwrap();
            symlink(app.join(format!("fan/d{}", i - 1)), app.join(format!("fan/d{i}/a"))).unwrap();
            symlink(app.join(format!("fan/d{}", i - 1)), app.join(format!("fan/d{i}/b"))).unwrap();
        }
        symlink(app.join("fan/d20"), app.join("node_modules/pkg-a/fan")).unwrap();
    })
    .unwrap_err();
    assert!(fan.contains("fan of symlinks") && fan.contains("d0"), "{fan}");
}

/// A package outside the workspace (the pnpm store of another directory, a `link:` dependency) may have links into
/// its own tree.
#[test]
fn a_package_outside_the_workspace_may_link_inside_itself() {
    use std::os::unix::fs::symlink;
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(&app, "pnpm-workspace.yaml", "packages: []\n");
    let pkg = app.join("node_modules/pkg-a");
    let real = work.path().join("store/pkg-a");
    std::fs::create_dir_all(work.path().join("store")).unwrap();
    std::fs::rename(&pkg, &real).unwrap();
    symlink(&real, &pkg).unwrap();
    let before = both(&app);
    symlink("A.m", real.join("ios/L.m")).unwrap();
    let after = both(&app);
    assert_ne!(after.0.value, before.0.value);
    // A link out of that package and out of the workspace is still an error.
    write(work.path(), "elsewhere/Secret.mm", "// secret\n");
    symlink(work.path().join("elsewhere/Secret.mm"), real.join("ios/Secret.mm")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("outside the workspace"), "{error}");
}

/// A package deeper than the limit, or with more files than the limit, is an error that says so.
#[test]
fn a_package_past_the_depth_or_file_limit_is_an_error() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    let deep: String = (0..ferrobase_build::FINGERPRINT_MAX_DEPTH).map(|i| format!("d{i}/")).collect();
    write(&app.join("node_modules/pkg-a"), &format!("{deep}x.cpp"), "x");
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("deeper than"), "{error}");
    std::fs::remove_dir_all(app.join("node_modules/pkg-a/d0")).unwrap();
    let many = app.join("node_modules/pkg-a/many");
    std::fs::create_dir_all(&many).unwrap();
    for i in 0..=ferrobase_build::FINGERPRINT_MAX_FILES {
        std::fs::write(many.join(format!("f{i}.cpp")), "").unwrap();
    }
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("more than"), "{error}");
}

/// The whole `codegenConfig` object of a package is an input of both platforms (codegen reads its name, type and
/// options).
#[test]
fn the_codegen_config_of_a_package_is_an_input() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    write(&app.join("node_modules/pkg-a"), "src/specs/NativeA.ts", "export interface Spec {}\n");
    set_codegen(&app, Some(serde_json::json!({ "name": "ASpec", "type": "modules", "jsSrcsDir": "src/specs" })));
    let first = both(&app);
    set_codegen(&app, Some(serde_json::json!({ "name": "BSpec", "type": "modules", "jsSrcsDir": "src/specs" })));
    let second = both(&app);
    assert_ne!(first.0.value, second.0.value);
    assert_ne!(first.1.value, second.1.value);
    // The same object with its keys in another order is the same input.
    set_codegen(&app, Some(serde_json::json!({ "jsSrcsDir": "src/specs", "type": "modules", "name": "BSpec" })));
    assert_eq!(both(&app), second);
}

/// The app's own `react-native.config.*` (React Native's autolinking reads it) is an input of both platforms.
#[test]
fn the_react_native_config_of_the_app_is_an_input() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(&work.path().join("app"));
    for name in ["react-native.config.js", "react-native.config.cjs", "react-native.config.mjs", "react-native.config.ts"] {
        let before = both(&app);
        write(&app, name, "module.exports = {}\n");
        let after = both(&app);
        assert_ne!(after.0.value, before.0.value, "{name}");
        assert_ne!(after.1.value, before.1.value, "{name}");
        assert!(after.0.inputs.iter().any(|l| l.starts_with(&format!("app-config {name} "))), "{:?}", after.0.inputs);
    }
}

/// More fixed names that are looked up with the case of the disk: each part fails on a file system that ignores
/// case when its lookup is not exact.
#[test]
fn more_name_lookups_are_exact_on_each_file_system() {
    let work = ferrobase_testlog::private_tempdir();

    // A listed patch file in another case does not exist.
    let app_dir = app(&work.path().join("patch"));
    write(&app_dir, "patches/react-native.patch", "--- a/x\n+++ b/x\n");
    set_key(&app_dir, "pnpm", Some(serde_json::json!({ "patchedDependencies": { "react-native@0.88.0": "patches/React-native.patch" } })));
    let error = fingerprint(&app_dir, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("which does not exist"), "{error}");

    // `PNPM-workspace.yaml` is no workspace file: its patch is not read.
    let root = work.path().join("mono");
    let app_dir = workspace(&root, "patchedDependencies:\n  react-native@0.88.0: patches/rn.patch\n");
    write(&root, "patches/rn.patch", "--- a/x\n+++ b/x\n");
    assert_eq!(lines(&both(&app_dir).0, "patch ").len(), 1);
    std::fs::rename(root.join("pnpm-workspace.yaml"), root.join("PNPM-workspace.yaml")).unwrap();
    assert!(lines(&both(&app_dir).0, "patch ").is_empty());
    std::fs::rename(root.join("PNPM-workspace.yaml"), root.join("pnpm-workspace.yaml")).unwrap();

    // The workspace root's `Package.json` is no `package.json`: its patch is not read.
    write(&root, "pnpm-workspace.yaml", "packages: []\n");
    write(&root, "package.json", r#"{"name":"monorepo","pnpm":{"patchedDependencies":{"react-native@0.88.0":"patches/rn.patch"}}}"#);
    assert_eq!(lines(&both(&app_dir).0, "patch ").len(), 1);
    std::fs::rename(root.join("package.json"), root.join("Package.json")).unwrap();
    assert!(lines(&both(&app_dir).0, "patch ").is_empty());

    // `C_sources` is no `c_sources`.
    let app_dir = app(&work.path().join("tokenizers"));
    set_key(&app_dir, "op-sqlite", Some(serde_json::json!({ "tokenizers": ["t"] })));
    write(&app_dir, "C_sources/t.cpp", "// t\n");
    let error = fingerprint(&app_dir, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("no directory c_sources/"), "{error}");

    // One's `React-native-config.cjs` is no `react-native-config.cjs`.
    let app_dir = app(&work.path().join("one"));
    let text = std::fs::read_to_string(app_dir.join("package.json")).unwrap();
    std::fs::write(app_dir.join("package.json"), text.replace("\"js-only\": \"1.0.0\"", "\"js-only\": \"1.0.0\", \"one\": \"2.24.0\""))
        .unwrap();
    package(
        &app_dir,
        "one",
        "2.24.0",
        &[("One.podspec", "Pod::Spec.new\n"), ("React-native-config.cjs", "const bundledNativePackages = []\n")],
    );
    let error = fingerprint(&app_dir, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert!(error.to_string().contains("react-native-config.cjs"), "{error}");
}

/// Debug and release binaries of the fixture (review of Task 20a, finding 3): they link other groups, so they have
/// other iOS values and each gets its own record.
#[test]
fn a_debug_binary_has_its_own_ios_value_and_the_android_value_of_release() {
    let fixture = ferrobase_build::fixture_lock::native_fixture();
    let release = fingerprint(&fixture, Platform::Ios, BYTECODE_VERSION).unwrap();
    let debug = debug_fingerprint(&fixture, Platform::Ios, BYTECODE_VERSION).unwrap();
    // A debug pod compiles every group (One's `compiledGroups`): its line says so, and only that line differs.
    assert!(debug.inputs.iter().any(|line| line == "ios-link-set all"), "{:?}", debug.inputs);
    assert_ne!(debug.value, release.value);
    let without_link_set =
        |found: &Fingerprint| found.inputs.iter().filter(|i| !i.starts_with("ios-link-set ")).cloned().collect::<Vec<_>>();
    assert_eq!(without_link_set(&debug), without_link_set(&release));
    // No update has the debug value: an update's line always lists its groups, also when it uses many of them.
    let many = IosLinkSet::new(["maps".to_string(), "media".to_string(), "web".to_string()], Vec::new());
    for set in [IosLinkSet::default(), many] {
        assert_ne!(update_fingerprint(&fixture, Platform::Ios, BYTECODE_VERSION, &set).unwrap().value, debug.value);
    }
    // A debug value reads no ios/one-link-set.json (the example app has none).
    let example = Path::new(EXAMPLE);
    assert_eq!(fingerprint(example, Platform::Ios, BYTECODE_VERSION).unwrap_err().code(), "ios_link_set_missing");
    assert!(debug_fingerprint(example, Platform::Ios, BYTECODE_VERSION).unwrap().inputs.iter().any(|line| line == "ios-link-set all"));
    // Android has no link set: debug and release binaries have one value.
    assert_eq!(
        debug_fingerprint(&fixture, Platform::Android, BYTECODE_VERSION).unwrap(),
        fingerprint(&fixture, Platform::Android, BYTECODE_VERSION).unwrap()
    );
}

/// The native e2e fixture with its committed `ios/one-link-set.json` (what `one prebuild` wrote from One's analysis of
/// the fixture's production bundle): the binary's value (`ferrobase fingerprint`) is the value of a `--fingerprint`
/// build of the same source, so the port finds the set that One found.
#[tokio::test]
async fn the_binary_and_its_bundle_have_one_fingerprint() {
    let fixture = ferrobase_build::fixture_lock::native_fixture();
    let binary = fingerprint(&fixture, Platform::Ios, BYTECODE_VERSION).unwrap();
    let line = binary.inputs.iter().find(|i| i.starts_with("ios-link-set ")).expect("the iOS value has the link set");
    assert_eq!(line, "ios-link-set groups=[\"maps\"] frameworks=[]");
    let out = ferrobase_testlog::private_tempdir();
    let options = NativeOptions {
        platform: Platform::Ios,
        minify: true,
        bytecode: Bytecode::PlainJs,
        fingerprint: Some(NativeFingerprint::Given(binary.value.clone())),
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    };
    let output = build_native(&fixture, &out.path().join("native"), &options).await.unwrap();
    let set = output.manifest.ios_link_set.expect("an iOS build records its link set");
    assert_eq!((set.groups.as_slice(), set.frameworks.as_slice()), (["maps".to_string()].as_slice(), [].as_slice()));
    assert_eq!(update_fingerprint(&fixture, Platform::Ios, BYTECODE_VERSION, &set).unwrap(), binary);
}

/// `serve --native` (Task 15): the build computes the fingerprint of the app itself, after the bundle, so that the
/// iOS value has the bundle's own link set (no `ios/one-link-set.json` is read). The value and the bundle id are those
/// of a build that is given that value.
#[tokio::test]
async fn the_fingerprint_of_the_app_is_computed_after_the_bundle() {
    let fixture = ferrobase_build::fixture_lock::native_fixture();
    let out = ferrobase_testlog::private_tempdir();
    let options = |platform, fingerprint| NativeOptions {
        platform,
        minify: true,
        bytecode: Bytecode::PlainJs,
        fingerprint: Some(fingerprint),
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    };
    for platform in [Platform::Ios, Platform::Android] {
        let computed = build_native(&fixture, &out.path().join("computed"), &options(platform, NativeFingerprint::OfApp)).await.unwrap();
        let value = computed.manifest.fingerprint.clone().expect("the build wrote the value that it computed");
        let expected = match platform {
            Platform::Ios => {
                let set = computed.manifest.ios_link_set.clone().expect("an iOS build records its link set");
                update_fingerprint(&fixture, Platform::Ios, BYTECODE_VERSION, &set).unwrap().value
            }
            _ => fingerprint(&fixture, platform, BYTECODE_VERSION).unwrap().value,
        };
        assert_eq!(value, expected, "{platform}");
        // The binary of the fixture links the bundle's set: the value is the binary's.
        assert_eq!(value, fingerprint(&fixture, platform, BYTECODE_VERSION).unwrap().value, "{platform}");
        let given = build_native(&fixture, &out.path().join("given"), &options(platform, NativeFingerprint::Given(value))).await.unwrap();
        assert_eq!(given.manifest, computed.manifest, "{platform}: a computed value is a given value");
    }
}

/// `installed_package`: the root and the version of a package as Node finds it from the app (also in an ancestor's
/// `node_modules`); `None` when no ancestor has it; an error for a `package.json` with no version.
#[test]
fn installed_package_finds_the_package_as_node_does() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("workspace/app");
    std::fs::create_dir_all(&app).unwrap();
    package(&work.path().join("workspace"), "hoisted", "1.2.3", &[]);
    package(&app, "own", "0.14.1", &[]);
    let own = ferrobase_build::installed_package(&app, "own").unwrap().unwrap();
    assert_eq!((own.root, own.version.as_str()), (app.join("node_modules/own").canonicalize().unwrap(), "0.14.1"));
    let hoisted = ferrobase_build::installed_package(&app, "hoisted").unwrap().unwrap();
    assert_eq!(hoisted.version, "1.2.3");
    assert_eq!(ferrobase_build::installed_package(&app, "absent").unwrap(), None);
    write(&app, "node_modules/bad/package.json", r#"{"name":"bad"}"#);
    assert!(ferrobase_build::installed_package(&app, "bad").is_err());
}
