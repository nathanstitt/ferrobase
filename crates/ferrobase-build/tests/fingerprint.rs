//! The runtime fingerprint of an app binary, one for each platform: what changes it and what does not.
use std::path::{Path, PathBuf};

use ferrobase_build::{BYTECODE_VERSION, BuildError, Fingerprint, Platform, fingerprint};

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
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let first = app(&work.path().join("one/app"));
    let second = app(&work.path().join("two/deeper/app"));
    assert_eq!(both(&first), both(&second));
}

#[test]
fn linked_package_is_hashed_through_its_real_directory() {
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let app = app(&work.path().join("app"));
    let text = std::fs::read_to_string(app.join("package.json")).unwrap();
    std::fs::write(app.join("package.json"), text.replace("[\"ios-extra/Extra.plist\"]", "\"ios-extra/Extra.plist\"")).unwrap();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "fingerprint", "{error}");
    assert!(error.to_string().contains("nativeFiles"), "{error}");
}

#[test]
fn build_directories_are_not_inputs() {
    let work = tempfile::tempdir().unwrap();
    let app = app(&work.path().join("app"));
    let before = both(&app);
    for name in [
        "android/build/out.txt",
        "android/.gradle/cache.bin",
        "android/.cxx/obj.o",
        "android/node_modules/x/index.js",
        "android/src/A.kt.vxrn.original",
        "ios/build/out.txt",
        "cpp/build/a.o",
        "nitrogen/generated/build/x",
    ] {
        write(&app.join("node_modules/pkg-a"), name, "build output\n");
    }
    let after = both(&app);
    assert_eq!(after, before);
    // A file in a hashed directory that is not build output is an input.
    write(&app.join("node_modules/pkg-a"), "nitrogen/generated/Spec.kt", "// spec\n");
    let (ios, android) = both(&app);
    assert_ne!(ios.value, before.0.value);
    assert_ne!(android.value, before.1.value);
}

#[test]
fn bundled_native_packages_of_one_are_candidates() {
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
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
    for platform in [Platform::Ios, Platform::Android] {
        let found = fingerprint(example, platform, BYTECODE_VERSION).unwrap();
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
