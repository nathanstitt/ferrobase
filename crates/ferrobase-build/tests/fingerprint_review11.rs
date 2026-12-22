//! The review of Task 11 (the probes of `probes11.rs`, kept as tests): which files of a native package change which
//! fingerprint, links, the limits of the walk, codegen sources wherever they are, the grammar of manifest paths, a build
//! that cannot be an update, and the bytecode that a build takes from an earlier build.
use crate::generate_app;

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use ferrobase_build::{
    BYTECODE_VERSION, Bytecode, Cancel, Fingerprint, HermesCompiler, KnownBytecode, NativeOptions, Platform, build_native,
    check_update_fields, fingerprint, read_native_manifest_allowing,
};
use generate_app::{KIND_ROUTES, Spec, generate_app as write_app, link_node_modules};
use sha1::Digest;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write(root: &Path, name: &str, text: &str) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

fn package(root: &Path, name: &str, version: &str, files: &[(&str, &str)]) {
    let dir = root.join("node_modules").join(name);
    write(&dir, "package.json", &format!("{{\"name\":\"{name}\",\"version\":\"{version}\"}}"));
    for (path, text) in files {
        write(&dir, path, text);
    }
}

/// A stand-in app: React Native and one package with native code for both platforms.
fn fp_app(dir: &Path) -> PathBuf {
    write(dir, "package.json", r#"{ "name": "stand-in", "dependencies": { "react-native": "0.88.0", "pkg-a": "1.0.0" } }"#);
    write(dir, "vite.config.ts", "export default {}\n");
    write(dir, "app/index.tsx", "export default function Index() { return null }\n");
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
        &[("pkg-a.podspec", "Pod::Spec.new\n"), ("ios/A.m", "// ios\n"), ("android/build.gradle", "// gradle\n"), ("cpp/a.cpp", "x")],
    );
    dir.to_path_buf()
}

fn both(app: &Path) -> Result<(Fingerprint, Fingerprint), String> {
    let ios = fingerprint(app, Platform::Ios, BYTECODE_VERSION).map_err(|e| e.to_string())?;
    let android = fingerprint(app, Platform::Android, BYTECODE_VERSION).map_err(|e| e.to_string())?;
    Ok((ios, android))
}

/// Whether `change` of the package `pkg-a` changes the iOS and the Android value.
fn changed(app: &Path, change: impl FnOnce(&Path)) -> (bool, bool) {
    let before = both(app).unwrap();
    change(&app.join("node_modules/pkg-a"));
    let after = both(app).unwrap();
    (after.0.value != before.0.value, after.1.value != before.1.value)
}

const IOS: (bool, bool) = (true, false);
const ANDROID: (bool, bool) = (false, true);
const BOTH: (bool, bool) = (true, true);
const NONE: (bool, bool) = (false, false);

#[test]
fn each_added_file_changes_the_fingerprints_of_its_platforms() {
    for (file, wanted) in [
        ("README", NONE),
        ("CHANGELOG", NONE),
        ("src/data.json", BOTH),
        ("tsconfig.json", BOTH),
        ("tsconfig.build.json", BOTH),
        ("src/__tests__/__snapshots__/a.test.tsx.snap", BOTH),
        ("src/__tests__/a.test.ts", NONE),
        ("src/types.d.ts", NONE),
        ("yarn.lock", BOTH),
        ("src/logo.png", BOTH),
        ("docs/guide.mdx", NONE),
        ("example/App.tsx", NONE),
        ("example/ios/Podfile", IOS),
        ("android/src/test/java/a/ATest.kt", ANDROID),
        ("android/src/androidTest/java/a/AT.java", ANDROID),
        ("ios/Tests/ATests.swift", IOS),
        ("CMakeLists.txt", BOTH),
        ("cpp/x.h", BOTH),
        ("cpp/x.cmake", BOTH),
        ("scripts/gen.sh", BOTH),
        ("scripts/gen.py", BOTH),
        ("ios/Strings.xcstrings", IOS),
        ("ios/en.lproj/Localizable.strings", IOS),
        ("ios/Assets.xcassets/Contents.json", IOS),
        ("fonts/A.ttf", BOTH),
        ("Package.swift", IOS),
        ("gradle.properties", BOTH),
        ("src/nested/package.json", NONE),
        ("app.plugin.js", NONE),
        ("plugin/build/index.js", NONE),
        ("expo-module.config.json", BOTH),
        ("react-native.config.js", NONE),
        ("src/specs/NativeA.ts", NONE),
        ("LICENSE-THIRD-PARTY.txt", NONE),
        ("licenses/apache.txt", BOTH),
        ("Gemfile", BOTH),
        ("Gemfile.lock", BOTH),
        (".npmignore", NONE),
        ("android/src/main/cpp/build/gen.cpp", ANDROID),
        ("android/src/main/cpp/Pods/x.h", ANDROID),
        ("ios/vendor/build/lib.a", IOS),
        ("cpp/build/x.cpp", NONE),
        ("common/cpp/build/x.cpp", BOTH),
        ("src/build/x.cpp", NONE),
        ("android/src/main/jni/build/x.cpp", ANDROID),
        ("android/src/main/kotlin/a/build/B.kt", ANDROID),
        ("android/src/main/java/a/build/B.java", ANDROID),
        ("android/build/generated/x.java", NONE),
        ("android/app/build.gradle", ANDROID),
    ] {
        let work = ferrobase_testlog::private_tempdir();
        let app = fp_app(&work.path().join("app"));
        assert_eq!(changed(&app, |pkg| write(pkg, file, "added\n")), wanted, "{file}");
    }
}

#[test]
fn an_edit_behind_a_link_changes_the_value_of_the_links_path() {
    // (target file, link target, link path, edited file, wanted)
    let cases = [
        (
            ".prebuilt/X.xcframework/ios-arm64/X.framework/X",
            "../.prebuilt",
            "ios/Frameworks",
            ".prebuilt/X.xcframework/ios-arm64/X.framework/X",
            IOS,
        ),
        ("build/native/X.m", "../build/native", "ios/Gen", "build/native/X.m", IOS),
        ("node_modules/dep/ios/D.m", "../node_modules/dep/ios", "ios/Dep", "node_modules/dep/ios/D.m", IOS),
        ("shared/Real.kt", "../shared/Real.kt", "android/Real.kt", "shared/Real.kt", ANDROID),
    ];
    for (file, target, link, edited, wanted) in cases {
        let work = ferrobase_testlog::private_tempdir();
        let app = fp_app(&work.path().join("app"));
        let pkg = app.join("node_modules/pkg-a");
        write(&pkg, file, "v1");
        symlink(target, pkg.join(link)).unwrap();
        assert_eq!(changed(&app, |pkg| write(pkg, edited, "v2")), wanted, "{link} -> {target}");
    }
}

#[test]
fn the_limits_of_the_walk_and_links_out_of_place_are_errors() {
    let error = |app: &Path| both(app).err().unwrap_or_default();
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    let deep: String = (0..64).map(|i| format!("d{i}/")).collect();
    write(&app.join("node_modules/pkg-a"), &format!("{deep}x.cpp"), "x");
    assert!(error(&app).contains("deeper than 64 directories"), "{}", error(&app));
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    let deep: String = (0..63).map(|i| format!("d{i}/")).collect();
    write(&app.join("node_modules/pkg-a"), &format!("{deep}x.cpp"), "x");
    both(&app).unwrap();
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    let many = app.join("node_modules/pkg-a/many");
    std::fs::create_dir_all(&many).unwrap();
    for i in 0..50_000 {
        std::fs::write(many.join(format!("f{i}.js")), "").unwrap();
    }
    assert!(error(&app).contains("more than 50000 files"), "{}", error(&app));
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    write(work.path(), "ext/a/x.cpp", "x");
    symlink(work.path().join("ext/a"), app.join("node_modules/pkg-a/ext")).unwrap();
    assert!(error(&app).contains("outside the workspace"), "{}", error(&app));
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    write(&app, "pnpm-workspace.yaml", "packages: []\n");
    write(&app, "other/x.cpp", "x");
    symlink(app.join("other"), app.join("other/loop")).unwrap();
    symlink(app.join("other"), app.join("node_modules/pkg-a/o")).unwrap();
    assert!(error(&app).contains("symlink loop"), "{}", error(&app));
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    write(&app, "pnpm-workspace.yaml", "packages: []\n");
    write(&app, "fan/d0/x.cpp", "x");
    for i in 1..=20 {
        std::fs::create_dir_all(app.join(format!("fan/d{i}"))).unwrap();
        symlink(app.join(format!("fan/d{}", i - 1)), app.join(format!("fan/d{i}/a"))).unwrap();
        symlink(app.join(format!("fan/d{}", i - 1)), app.join(format!("fan/d{i}/b"))).unwrap();
    }
    symlink(app.join("fan/d20"), app.join("node_modules/pkg-a/fan")).unwrap();
    assert!(error(&app).contains("a fan of symlinks"), "{}", error(&app));
}

/// A codegen source is an input of both platforms wherever it is: below `ios/` or `android/` too (Review 11, item 2),
/// and below a directory that the walk skips elsewhere (a build, hidden or `node_modules` directory: item 5).
#[test]
fn a_codegen_source_is_an_input_of_both_platforms_wherever_it_is() {
    for (label, config, spec, wanted) in [
        ("jsSrcsDir under ios/", r#"{"name":"A","type":"modules","jsSrcsDir":"ios/specs"}"#, "ios/specs/NativeA.ts", BOTH),
        ("jsSrcsDir under android/", r#"{"name":"A","type":"modules","jsSrcsDir":"android/specs"}"#, "android/specs/NativeA.ts", BOTH),
        ("jsSrcsDir build/specs", r#"{"name":"A","type":"modules","jsSrcsDir":"build/specs"}"#, "build/specs/NativeA.ts", BOTH),
        ("libraries[] under ios/", r#"{"libraries":[{"name":"A","type":"modules","jsSrcsDir":"ios/js"}]}"#, "ios/js/NativeA.ts", BOTH),
        ("libraries[] no dir", r#"{"libraries":[{"name":"A","type":"modules"}]}"#, "src/NativeA.ts", BOTH),
        ("jsSrcsDir hidden .specs", r#"{"name":"A","type":"modules","jsSrcsDir":".specs"}"#, ".specs/NativeA.ts", BOTH),
        (
            "jsSrcsDir in node_modules",
            r#"{"name":"A","type":"modules","jsSrcsDir":"node_modules/x/specs"}"#,
            "node_modules/x/specs/NativeA.ts",
            BOTH,
        ),
        ("README.ts in jsSrcsDir", r#"{"name":"A","type":"modules","jsSrcsDir":"src"}"#, "src/README.ts", BOTH),
        ("spec .d.ts", r#"{"name":"A","type":"modules","jsSrcsDir":"src"}"#, "src/NativeA.d.ts", BOTH),
    ] {
        let work = ferrobase_testlog::private_tempdir();
        let app = fp_app(&work.path().join("app"));
        let pkg = app.join("node_modules/pkg-a");
        write(&pkg, spec, "export interface Spec { a(): void }\n");
        write(&pkg, "package.json", &format!(r#"{{"name":"pkg-a","version":"1.0.0","codegenConfig":{config}}}"#));
        assert_eq!(changed(&app, |pkg| write(pkg, spec, "export interface Spec { a(): void; b(): void }\n")), wanted, "{label}");
    }
    // A codegen directory through a link, and links of other names.
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    let pkg = app.join("node_modules/pkg-a");
    write(&pkg, "lib/NativeA.ts", "export interface Spec { a(): void }\n");
    std::fs::create_dir_all(pkg.join("src")).unwrap();
    symlink("../lib", pkg.join("src/specs")).unwrap();
    write(&pkg, "package.json", r#"{"name":"pkg-a","version":"1.0.0","codegenConfig":{"name":"A","type":"modules","jsSrcsDir":"src"}}"#);
    assert_eq!(changed(&app, |pkg| write(pkg, "lib/NativeA.ts", "export interface Spec { a(): void; b(): void }\n")), BOTH);
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    let pkg = app.join("node_modules/pkg-a");
    write(&pkg, "src/specs/NativeA.ts", "export interface Spec { a(): void }\n");
    symlink("src/specs", pkg.join("spec")).unwrap();
    write(&pkg, "package.json", r#"{"name":"pkg-a","version":"1.0.0","codegenConfig":{"name":"A","type":"modules","jsSrcsDir":"spec"}}"#);
    assert_eq!(changed(&app, |pkg| write(pkg, "src/specs/NativeA.ts", "export interface Spec { a(): void; b(): void }\n")), BOTH);
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    let pkg = app.join("node_modules/pkg-a");
    write(&pkg, "shared/impl.md", "v1");
    symlink("../shared/impl.md", pkg.join("ios/Impl.m")).unwrap();
    assert_eq!(changed(&app, |pkg| write(pkg, "shared/impl.md", "v2")), IOS);
    let work = ferrobase_testlog::private_tempdir();
    let app = fp_app(&work.path().join("app"));
    let pkg = app.join("node_modules/pkg-a");
    write(&pkg, "vendored/V.m", "v1");
    symlink("../vendored", pkg.join("ios/.v")).unwrap();
    assert_eq!(changed(&app, |pkg| write(pkg, "vendored/V.m", "v2")), IOS);
}

#[test]
fn the_rules_of_update_paths_and_extra_names() {
    let hash = "a".repeat(43);
    for (paths, wanted) in [
        (&["assets/x", "assets/x/y.png"][..], Some("assets/x/y.png")),
        (&["assets/A.png", "assets/a.png"][..], None),
        (&["assets/x", "assets/X/y.png"][..], None),
        (&["Main.jsbundle"][..], None),
        (&["main.jsbundle/x.png"][..], Some("main.jsbundle/x.png")),
        (&["assets/\u{212b}.png", "assets/\u{c5}.png"][..], Some("assets/\u{c5}.png")),
        (&["assets/\u{fb01}.png", "assets/fi.png"][..], None),
    ] {
        let assets: Vec<(&str, &str)> = paths.iter().map(|p| (*p, hash.as_str())).collect();
        let found = check_update_fields("rt", &hash, &assets).err().map(|e| format!("{e:?}"));
        match wanted {
            None => assert_eq!(found, None, "{paths:?}"),
            Some(path) => assert!(found.as_deref().is_some_and(|e| e.contains(path)), "{paths:?}: {found:?}"),
        }
    }
    let work = ferrobase_testlog::private_tempdir();
    for extra in ["a\\b", "x/", "/abs"] {
        let error = read_native_manifest_allowing(work.path(), &[extra]).unwrap_err().to_string();
        assert!(error.contains("is not a plain file name"), "{extra:?}: {error}");
    }
}

fn gen_app() -> (tempfile::TempDir, PathBuf) {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    write_app(&app, &Spec { routes: KIND_ROUTES, seed: 1 }).unwrap();
    link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });
    (work, app)
}

fn plain_options(platform: Platform, fingerprint: Option<String>) -> NativeOptions {
    NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: fingerprint.map(ferrobase_build::NativeFingerprint::Given),
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

/// A build whose fingerprint breaks the grammar of the update id fails before it writes the output.
#[tokio::test]
async fn a_build_that_cannot_be_an_update_writes_nothing() {
    let (work, app) = gen_app();
    let out = work.path().join("out");
    let error = build_native(&app, &out, &plain_options(Platform::Android, Some("ab\u{1}c".into()))).await.unwrap_err();
    assert_eq!(error.code(), "ota_bundle_invalid", "{error}");
    assert!(!out.join("native.json").exists());
}

fn hermesc() -> HermesCompiler {
    let path = repo_root().join("target/hermesc/hermesc");
    assert!(path.is_file(), "no Hermes compiler at {}; run tools/build-hermesc.sh", path.display());
    HermesCompiler { path }
}

/// The header of a Hermes bytecode file (version 99) holds the SHA-1 of its JavaScript input at bytes 12 to 31: the
/// rule by which a build takes the bytecode of an earlier build (Review 11, item 8).
#[tokio::test]
async fn the_bytecode_header_holds_the_sha1_of_its_javascript() {
    let (work, app) = gen_app();
    let plain = work.path().join("plain");
    let hermes = work.path().join("hermes");
    build_native(&app, &plain, &plain_options(Platform::Android, None)).await.unwrap();
    let options = NativeOptions { bytecode: Bytecode::Hermes(hermesc()), ..plain_options(Platform::Android, None) };
    build_native(&app, &hermes, &options).await.unwrap();
    let javascript = std::fs::read(plain.join("bundle.js")).unwrap();
    let bytecode = std::fs::read(hermes.join("bundle.hbc")).unwrap();
    assert_eq!(ferrobase_build::bytecode_version(&hermes.join("bundle.hbc")).unwrap(), 99);
    assert_eq!(bytecode[12..32], sha1::Sha1::digest(&javascript)[..]);
}

#[tokio::test]
async fn a_known_bytecode_file_is_used_only_for_its_own_javascript() {
    let compiler = hermesc();
    let (work, app) = gen_app();
    let hermes = |known: Vec<KnownBytecode>| NativeOptions {
        bytecode: Bytecode::Hermes(compiler.clone()),
        known_bytecode: known,
        minify: true,
        ..plain_options(Platform::Android, None)
    };
    let a_out = work.path().join("a");
    let a = build_native(&app, &a_out, &hermes(vec![])).await.unwrap();
    let a_file = work.path().join("a.hbc");
    std::fs::copy(a_out.join("bundle.hbc"), &a_file).unwrap();
    let a_entry = a.manifest.files["bundle.hbc"].clone();
    write(&app, "app/changed.tsx", "export default function Changed() { return 'MARKER_B' }\n");
    let b0 = build_native(&app, &work.path().join("b0"), &hermes(vec![])).await.unwrap();
    let b_id = b0.manifest.bundle_id.clone();
    let b_entry = b0.manifest.files["bundle.hbc"].clone();
    // A's file and A's entry under B's id: the header names A's JavaScript, so the build compiles.
    let wrong = KnownBytecode { bundle_id: b_id.clone(), file: a_file.clone(), entry: a_entry };
    let b = build_native(&app, &work.path().join("b"), &hermes(vec![wrong])).await.unwrap();
    assert!(!b.bytecode_reused);
    assert_eq!(std::fs::read(work.path().join("b/bundle.hbc")).unwrap(), std::fs::read(work.path().join("b0/bundle.hbc")).unwrap());
    // A truncated file and a directory are not used.
    let bytes = std::fs::read(work.path().join("b0/bundle.hbc")).unwrap();
    let truncated = work.path().join("t.hbc");
    std::fs::write(&truncated, &bytes[..bytes.len() / 2]).unwrap();
    for file in [truncated, work.path().to_path_buf(), work.path().join("gone.hbc")] {
        let known = KnownBytecode { bundle_id: b_id.clone(), file: file.clone(), entry: b_entry.clone() };
        assert!(!build_native(&app, &work.path().join("x"), &hermes(vec![known])).await.unwrap().bytecode_reused, "{}", file.display());
    }
    // A bad entry and then a good one: the good one is used.
    let good = work.path().join("good.hbc");
    std::fs::copy(work.path().join("b0/bundle.hbc"), &good).unwrap();
    let two = build_native(
        &app,
        &work.path().join("two"),
        &hermes(vec![
            KnownBytecode { bundle_id: b_id.clone(), file: work.path().join("gone.hbc"), entry: b_entry.clone() },
            KnownBytecode { bundle_id: b_id, file: good, entry: b_entry },
        ]),
    )
    .await
    .unwrap();
    assert!(two.bytecode_reused);
}
