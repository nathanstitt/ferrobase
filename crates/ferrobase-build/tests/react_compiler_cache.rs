//! The disk cache of React Compiler (D9, D10): a build with no cache, a build with an empty cache, a build from
//! the warm cache and a build after one changed file give equal bytes and equal reports (but for the two cache
//! counts), on the web and on native; the counts are exact. A damaged entry is a miss, a cache that cannot be
//! written is one warning, and a cache directory in a wrong place is refused before the build writes. The last
//! test records the hash of the build step's code for each `STEP_VERSION`.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use ferrobase_build::{
    BuildOptions, Bytecode, Cancel, Diagnostic, NativeOptions, NativeOutput, Platform, ReactCompiler, ReactCompilerReport, SourceMaps,
    WebOutput, build_native, build_web,
};
use sha2::{Digest, Sha256};

use crate::generate_app;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn write(root: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, bytes).unwrap();
}

/// Copies `from` to `to`, without any `node_modules` directory.
fn copy_tree(from: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(from).into_iter().filter_entry(|e| e.file_name() != "node_modules") {
        let entry = entry.unwrap();
        let target = to.join(entry.path().strip_prefix(from).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// The example's `node_modules`, which the fixtures use.
fn example_modules() -> PathBuf {
    let modules = repo().join("example/node_modules");
    assert!(modules.join("react/package.json").is_file(), "run pnpm install --frozen-lockfile in example/");
    modules
}

/// A copy of the fixture `name` at `to`, with the example's `node_modules`.
fn fixture_app(name: &str, to: &Path) {
    let modules = example_modules();
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(name), to);
    std::os::unix::fs::symlink(modules, to.join("node_modules")).unwrap();
}

/// Each file below `dir` with its bytes (`crates/ferrobase/tests/build_numbers.rs`).
fn read_tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files.insert(path.strip_prefix(dir).unwrap().to_string_lossy().into_owned(), std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

/// The number of entry files of the cache `cache` (0 when it does not exist): the files below `react-compiler/`.
fn entries(cache: &Path) -> usize {
    walkdir::WalkDir::new(cache.join("react-compiler")).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file()).count()
}

fn with_cache(cache: &Path) -> BuildOptions {
    BuildOptions { minify: true, source_maps: SourceMaps::Served, cache: Some(cache.to_path_buf()), ..Default::default() }
}

fn no_cache() -> BuildOptions {
    BuildOptions { cache: None, ..with_cache(Path::new("unused")) }
}

/// The options of `tests/native.rs` (plain JavaScript, no minify), with the cache `cache`.
fn native_options(platform: Platform, cache: Option<&Path>) -> NativeOptions {
    NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ReactCompiler::FromApp,
        cache: cache.map(Path::to_path_buf),
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

/// The report with the two cache counts at 0.
fn strip(report: &ReactCompilerReport) -> ReactCompilerReport {
    ReactCompilerReport { cache_hits: 0, cache_misses: 0, ..report.clone() }
}

fn counts(report: &ReactCompilerReport) -> (u64, u64) {
    (report.cache_hits, report.cache_misses)
}

/// What a build of the web gives, but for the cache counts: the files with their bytes, the id, the warnings and the
/// report.
fn web_result(output: &WebOutput, out: &Path) -> (BTreeMap<String, Vec<u8>>, String, Vec<Diagnostic>, ReactCompilerReport) {
    (read_tree(out), output.manifest.build_id.clone(), output.warnings.clone(), strip(&output.react_compiler))
}

/// As [`web_result`], for a native build.
fn native_result(output: &NativeOutput, out: &Path) -> (BTreeMap<String, Vec<u8>>, String, Vec<Diagnostic>, ReactCompilerReport) {
    (read_tree(out), output.manifest.bundle_id.clone(), output.warnings.clone(), strip(&output.react_compiler))
}

/// Changes the text of the fixture's `app/index.tsx`.
fn change_one_file(app: &Path) {
    let index = std::fs::read_to_string(app.join("app/index.tsx")).unwrap();
    assert!(index.contains("react compiler fixture"));
    std::fs::write(app.join("app/index.tsx"), index.replace("react compiler fixture", "changed text")).unwrap();
}

/// D10 on the web: (a) no cache, (b) an empty cache, (c) the warm cache, (d) the warm cache after one changed file.
/// The four files that the compiler reads: three compiled, one unchanged.
#[tokio::test]
async fn the_web_build_gives_equal_bytes_and_reports_with_no_cache_an_empty_cache_and_a_warm_cache() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let cache = root.path().join("cache");
    let out = |name: &str| root.path().join(name);

    let none = build_web(&app, &out("a"), &no_cache()).await.unwrap();
    let cold = build_web(&app, &out("b"), &with_cache(&cache)).await.unwrap();
    let warm = build_web(&app, &out("c"), &with_cache(&cache)).await.unwrap();
    assert_eq!(none.react_compiler.state, "on");
    assert_eq!(none.react_compiler.compiled_files, 3, "{:?}", none.react_compiler);
    assert_eq!(counts(&none.react_compiler), (0, 0));
    assert_eq!(counts(&cold.react_compiler), (0, 4));
    assert_eq!(counts(&warm.react_compiler), (4, 0), "the second build did not use the cache");
    assert_eq!(entries(&cache), 4);
    let expected = web_result(&none, &out("a"));
    assert_eq!(web_result(&cold, &out("b")), expected);
    assert_eq!(web_result(&warm, &out("c")), expected);

    change_one_file(&app);
    let changed = build_web(&app, &out("d"), &with_cache(&cache)).await.unwrap();
    let fresh = build_web(&app, &out("e"), &no_cache()).await.unwrap();
    assert_eq!(counts(&changed.react_compiler), (3, 1));
    assert_eq!(entries(&cache), 5);
    assert_eq!(web_result(&changed, &out("d")), web_result(&fresh, &out("e")));
    assert_ne!(changed.manifest.build_id, warm.manifest.build_id, "the changed file did not change the output");
}

/// D10 on native, for iOS and Android: the same four cases. Then what the builds share: the options of the web and
/// the native step differ (D9), so neither reads the entries of the other; iOS and Android have equal options and
/// read equal text, so they share each entry. A native build can run its bundle two times (shimmed exports); a
/// file that the build compiled in its first run is no hit in its second: a hit is an entry from before the build.
#[tokio::test]
async fn the_native_build_gives_equal_bytes_and_reports_and_shares_entries_only_between_ios_and_android() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let out = |name: &str| root.path().join(name);
    for platform in [Platform::Ios, Platform::Android] {
        let cache = root.path().join(format!("cache-{platform}"));
        let name = |case: &str| format!("{platform}-{case}");
        let none = build_native(&app, &out(&name("a")), &native_options(platform, None)).await.unwrap();
        let cold = build_native(&app, &out(&name("b")), &native_options(platform, Some(&cache))).await.unwrap();
        let warm = build_native(&app, &out(&name("c")), &native_options(platform, Some(&cache))).await.unwrap();
        assert_eq!(none.react_compiler.compiled_files, 3, "{platform}: {:?}", none.react_compiler);
        assert_eq!(counts(&none.react_compiler), (0, 0), "{platform}");
        assert_eq!(counts(&cold.react_compiler), (0, 4), "{platform}");
        assert_eq!(counts(&warm.react_compiler), (4, 0), "{platform}: the second build did not use the cache");
        assert_eq!(entries(&cache), 4, "{platform}");
        let expected = native_result(&none, &out(&name("a")));
        assert_eq!(native_result(&cold, &out(&name("b"))), expected, "{platform}");
        assert_eq!(native_result(&warm, &out(&name("c"))), expected, "{platform}");
    }

    // One cache for all builds.
    let cache = root.path().join("shared");
    let web = build_web(&app, &out("web-1"), &with_cache(&cache)).await.unwrap();
    assert_eq!(counts(&web.react_compiler), (0, 4));
    assert_eq!(entries(&cache), 4);
    let ios = build_native(&app, &out("ios-1"), &native_options(Platform::Ios, Some(&cache))).await.unwrap();
    assert_eq!(counts(&ios.react_compiler), (0, 4), "the iOS build read the entries of the web build");
    assert_eq!(entries(&cache), 8);
    let android = build_native(&app, &out("android-1"), &native_options(Platform::Android, Some(&cache))).await.unwrap();
    assert_eq!(counts(&android.react_compiler), (4, 0), "the Android build did not read the entries of the iOS build");
    assert_eq!(entries(&cache), 8);
    let web = build_web(&app, &out("web-2"), &with_cache(&cache)).await.unwrap();
    assert_eq!(counts(&web.react_compiler), (4, 0), "the web build did not read its own entries");
    assert_eq!(entries(&cache), 8);

    change_one_file(&app);
    let android = build_native(&app, &out("android-2"), &native_options(Platform::Android, Some(&cache))).await.unwrap();
    assert_eq!(counts(&android.react_compiler), (3, 1));
    assert_eq!(entries(&cache), 9);
    let ios = build_native(&app, &out("ios-2"), &native_options(Platform::Ios, Some(&cache))).await.unwrap();
    assert_eq!(counts(&ios.react_compiler), (4, 0));
    assert_eq!(entries(&cache), 9);
    let web = build_web(&app, &out("web-3"), &with_cache(&cache)).await.unwrap();
    assert_eq!(counts(&web.react_compiler), (3, 1));
    assert_eq!(entries(&cache), 10);
    for (platform, cached, dir) in [(Platform::Ios, &ios, "ios-2"), (Platform::Android, &android, "android-2")] {
        let fresh_dir = out(&format!("{platform}-fresh"));
        let fresh = build_native(&app, &fresh_dir, &native_options(platform, None)).await.unwrap();
        assert_eq!(native_result(cached, &out(dir)), native_result(&fresh, &fresh_dir), "{platform}");
    }
}

/// A copy of the uniwind fixture (its `global.css` is at the app root, so uniwind's class scan reads the app root),
/// with its `node_modules` linked.
fn uniwind_app(to: &Path) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-uniwind");
    assert!(from.join("node_modules/uniwind").is_dir(), "run pnpm install --frozen-lockfile in {}", from.display());
    copy_tree(&from, to);
    generate_app::link_node_modules(to, &repo()).unwrap_or_else(|e| panic!("cannot link node_modules: {e}"));
}

/// D10 with the cache inside the app root (`<app>/.cache`), where a class scan of the app root could read it: a
/// class that the app no longer uses must not come back from an old entry. On native (uniwind scans the directory of
/// `global.css`, the app root) and on the web, the build from the warm cache after the class went away gives the
/// bytes of a build with no cache.
#[tokio::test]
async fn a_cache_inside_the_app_root_is_no_input_of_a_class_scan() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    uniwind_app(&app);
    let index = std::fs::read_to_string(app.join("app/index.tsx")).unwrap();
    let marked = index.replace("className=\"text-white\"", "className=\"text-white tracking-[0.37em]\"");
    assert_ne!(marked, index);
    std::fs::write(app.join("app/index.tsx"), &marked).unwrap();
    // The web build scans `app/`, `lib/` and `packages/` by default; this rule makes it scan the app root too.
    let css = std::fs::read_to_string(app.join("global.css")).unwrap();
    std::fs::write(app.join("global.css"), css.replacen("@import 'uniwind';", "@import 'uniwind';\n@source './';", 1)).unwrap();
    let cache = app.join(".cache");
    let out = |name: &str| root.path().join(name);
    for platform in [Platform::Ios, Platform::Android] {
        build_native(&app, &out(&format!("{platform}-a")), &native_options(platform, Some(&cache))).await.unwrap();
    }
    build_web(&app, &out("web-a"), &with_cache(&cache)).await.unwrap();
    assert!(entries(&cache) > 0, "the builds wrote no entry");
    assert!(cache.join("CACHEDIR.TAG").is_file(), "the cache directory has no tag");
    std::fs::write(app.join("app/index.tsx"), &index).unwrap();
    let cached = build_web(&app, &out("web-b"), &with_cache(&cache)).await.unwrap();
    assert!(cached.react_compiler.cache_hits > 0, "web: {:?}", cached.react_compiler);
    let fresh = build_web(&app, &out("web-c"), &no_cache()).await.unwrap();
    assert_eq!(web_result(&cached, &out("web-b")), web_result(&fresh, &out("web-c")), "web");
    for platform in [Platform::Ios, Platform::Android] {
        let (cached_dir, fresh_dir) = (out(&format!("{platform}-b")), out(&format!("{platform}-c")));
        let cached = build_native(&app, &cached_dir, &native_options(platform, Some(&cache))).await.unwrap();
        assert!(cached.react_compiler.cache_hits > 0, "{platform}: {:?}", cached.react_compiler);
        let fresh = build_native(&app, &fresh_dir, &native_options(platform, None)).await.unwrap();
        let bundle = String::from_utf8(read_tree(&cached_dir).remove("bundle.js").unwrap_or_default()).unwrap_or_default();
        assert!(!bundle.contains("0.37em"), "{platform}: the class came back from an old entry");
        assert_eq!(native_result(&cached, &cached_dir), native_result(&fresh, &fresh_dir), "{platform}");
    }
}

/// A damaged entry is a miss with no warning, and the build gives the bytes of a build with no cache; the next
/// build replaces it.
#[tokio::test]
async fn damaged_entries_are_misses_and_the_bytes_are_those_of_no_cache() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let cache = root.path().join("cache");
    build_web(&app, &root.path().join("a"), &with_cache(&cache)).await.unwrap();
    let files: Vec<PathBuf> = walkdir::WalkDir::new(cache.join("react-compiler"))
        .sort_by_file_name()
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.path().to_path_buf())
        .collect();
    assert_eq!(files.len(), 4);
    // Empty, cut in the middle (a write that a full disk stopped), not JSON, and a whole entry of another key.
    let original = std::fs::read(&files[1]).unwrap();
    std::fs::write(&files[0], "").unwrap();
    std::fs::write(&files[1], &original[..original.len() / 2]).unwrap();
    std::fs::write(&files[2], [0xff, 0x00, 0x13]).unwrap();
    std::fs::write(&files[3], &original).unwrap();
    let second = build_web(&app, &root.path().join("b"), &with_cache(&cache)).await.unwrap();
    assert_eq!(counts(&second.react_compiler), (0, 4));
    assert!(second.warnings.iter().all(|w| w.code != "react_compiler_cache"), "{:?}", second.warnings);
    let fresh = build_web(&app, &root.path().join("c"), &no_cache()).await.unwrap();
    assert_eq!(web_result(&second, &root.path().join("b")), web_result(&fresh, &root.path().join("c")));
    // The damaged entries were replaced: the next build has four hits.
    assert_eq!(counts(&build_web(&app, &root.path().join("d"), &with_cache(&cache)).await.unwrap().react_compiler), (4, 0));
    assert_eq!(entries(&cache), 4);
}

/// A cache whose entries cannot be written (the directory of the entries is a file) gives one warning
/// `react_compiler_cache`, and the bytes of a build with no cache.
#[tokio::test]
async fn a_cache_that_cannot_be_written_gives_one_warning_and_the_bytes_of_no_cache() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let cache = root.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("react-compiler"), "not a directory").unwrap();
    let output = build_web(&app, &root.path().join("a"), &with_cache(&cache)).await.unwrap();
    let warnings: Vec<&Diagnostic> = output.warnings.iter().filter(|w| w.code == "react_compiler_cache").collect();
    assert_eq!(warnings.len(), 1, "{:?}", output.warnings);
    assert!(!warnings[0].message.contains(&root.path().display().to_string()), "an absolute path: {}", warnings[0].message);
    assert_eq!(counts(&output.react_compiler), (0, 4));
    let fresh = build_web(&app, &root.path().join("b"), &no_cache()).await.unwrap();
    let (files, id, mut warnings, report) = web_result(&output, &root.path().join("a"));
    warnings.retain(|w| w.code != "react_compiler_cache");
    assert_eq!((files, id, warnings, report), web_result(&fresh, &root.path().join("b")));
}

/// A cache directory that the build may not write (read-only) gives one warning, and the build goes on with the
/// bytes of a build with no cache; the entries that it can read are still hits.
#[tokio::test]
async fn a_read_only_cache_gives_one_warning_and_its_entries_are_still_read() {
    use std::os::unix::fs::PermissionsExt;
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let cache = root.path().join("cache");
    build_web(&app, &root.path().join("a"), &with_cache(&cache)).await.unwrap();
    change_one_file(&app);
    let dirs: Vec<PathBuf> = walkdir::WalkDir::new(&cache)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_dir())
        .map(|e| e.path().to_path_buf())
        .collect();
    let mode = |mode: u32| {
        for dir in &dirs {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    };
    mode(0o555);
    if std::fs::create_dir(cache.join("probe")).is_ok() {
        mode(0o755);
        eprintln!("SKIPPED: this user (root) can write a directory with mode 555, so the cache is not read-only");
        return;
    }
    let output = build_web(&app, &root.path().join("b"), &with_cache(&cache)).await;
    mode(0o755);
    let output = output.unwrap();
    assert_eq!(output.warnings.iter().filter(|w| w.code == "react_compiler_cache").count(), 1, "{:?}", output.warnings);
    assert_eq!(counts(&output.react_compiler), (3, 1));
    assert_eq!(entries(&cache), 4, "an entry was written into a read-only directory");
    let fresh = build_web(&app, &root.path().join("c"), &no_cache()).await.unwrap();
    let (files, id, mut warnings, report) = web_result(&output, &root.path().join("b"));
    warnings.retain(|w| w.code != "react_compiler_cache");
    assert_eq!((files, id, warnings, report), web_result(&fresh, &root.path().join("c")));
}

/// A cache directory that is a file, the output, inside the output or around it, inside a source directory of the
/// app, or inside the source map directory, is refused before the build writes anything.
#[tokio::test]
async fn a_cache_in_or_around_the_output_or_in_the_sources_is_refused_before_a_write() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let out = root.path().join("o/out");
    let maps = root.path().join("maps");
    let refused = [
        out.clone(),
        out.join("cache"),
        root.path().join("o"),
        app.join("lib/cache"),
        app.join("app/cache"),
        app.join("packages/cache"),
        app.join("public/cache"),
        app.join("node_modules/.cache/ferrobase"),
        app.join("package.json"),
        maps.join("cache"),
        root.path().join("o/../o/out/./cache"),
    ];
    for cache in refused {
        let options = BuildOptions { source_maps: SourceMaps::Directory(maps.clone()), ..with_cache(&cache) };
        let error = build_web(&app, &out, &options).await.unwrap_err();
        assert_eq!(error.code(), "cache_dir_invalid", "{}: {error}", cache.display());
        assert!(!out.exists() && !maps.exists(), "the build wrote before it refused {}", cache.display());
        assert!(!cache.join("react-compiler").exists());
        if !cache.starts_with(&maps) {
            let error = build_native(&app, &out, &native_options(Platform::Ios, Some(&cache))).await.unwrap_err();
            assert_eq!(error.code(), "cache_dir_invalid", "native: {}: {error}", cache.display());
            assert!(!out.exists(), "the native build wrote before it refused {}", cache.display());
        }
    }
    // A directory beside the app and the output is accepted, and the build makes it.
    let cache = root.path().join("cache");
    build_web(&app, &out, &with_cache(&cache)).await.unwrap();
    assert_eq!(entries(&cache), 4);
}

/// The source files of the build step whose change can change what the cache holds or which key a file gets: the
/// step (`react_compiler.rs`: the key's fields, the file test, the report), the cache (`react_compiler/cache.rs`) and
/// the native directive pass (`native/worklet_sites.rs`).
const STEP_FILES: [&str; 3] = ["src/react_compiler.rs", "src/react_compiler/cache.rs", "src/native/worklet_sites.rs"];

/// Each `STEP_VERSION` and the hash of [`STEP_FILES`] at that version, oldest first. Add a line for each new version;
/// do not change a line.
const STEP_RECORDED: &[(u32, &str)] = &[
    (1, "b47c3e6cdbed01fc445d9aa23827ba2e4f40645f033195742988ec70a88a17b7"),
    (2, "3d67d5da097dd7921df199adbd53b464f90b27cd8bae414ee6f1f0a055e9c1b6"),
    (3, "a5ccaa32c52972aa663a43bbe05474d2bffcb71bf6aafb25d6e5349f5224cc15"),
    // 4: the bounds of the real counters in place of the byte budget; a cache path with the names on disk; no lock
    // support and own temporary files; tests of `original_column`.
    (4, "c814a6d6099b9191ee3b2cd1d2a817658729c442b8152b5341ece430221ad4f8"),
    // 5: no cache when React Compiler is off (`Cache::open`); the bounds of a step from `compiler_bounds` with the
    // feature `test-support`.
    (5, "260c9cfd253600e025ccbae909a978a425c3c7225cd751956fe2bd1f38990463"),
    // 6: the compile watch (the files that compile now, the line of a slow compile).
    (6, "d175fa8ac45097e5db6bddf7ba95ccfbd30365c595c854fcf450aa40c5cb3d63"),
    // 7: the web build reads JSX in `.js` (`jsx_in_js` on in both builds).
    (7, "8be3632b35685e3e517ae77441fe57cd14cea06f777072ea77846c27e1539a35"),
    // 8: the module doc of slow compiles.
    (8, "83952dabd3a100c31afb2500165f9cc18bc7ee1bda456c173cd2464d5ec2fcf7"),
    // 9: long doc lines wrapped.
    (9, "6d9edf9bb2d31760c172abbfa9e7337d926b9e5f79a09a31306f9433d9708c35"),
    // 10: the step takes its extensions and `jsx_in_js` from `crate::syntax`; a long doc line wrapped.
    (10, "2a6227d03ab58a29b18424b4b50d975c5a1d1781b1472655da4893b9346cfe3a"),
    // 11: `is_source` and `source_packages` are free functions, so that the dev footer uses the step's source test.
    (11, "c9d5a15b3fec1364313b44093e874dffc746d0ddee9e3fcfd7aecad2345f85d0"),
    // 12: the report counts a module that one window reads again with the same text once (a dev task reads each
    // changed module two times).
    (12, "f1d053359e9fd014797635dfd734ec3b0038152ae8bc86c3b95e57c5b152b31e"),
    // 13: `Build::WebDev`, the dev build, with the options and the key text of the web build.
    (13, "1b3dc376b6e86dff6a5e43c3b717ae4553a4d93f9fbe8db6bc2e560e1ffd6da1"),
    // 14: the package directories come from `crate::schema_bundle` (the merge of part 3a, which removed the thin
    // slice's server bundle).
    (14, "ecf69117ed3a7ae8c90da1be1dbd3a24443df0b7e7567f5b0230c9f891f27354"),
    // 15: `Build::NativeDev`, the native dev build, with the options of the native build and a key text of its own.
    (15, "93b9fbdcd62a0cac91f8ca6fd5d76e746221100bfe7da0c791d998a85e3aa4e1"),
    // 16: the client packages of the watch are source (a companion under `node_modules` included), and a file of a
    // companion is named through its link (4e).
    (16, "a050170d03f632d08d6aeefe63d0ea14facbb0c26b7601c0979294216813f2e9"),
    // 17: a companion hoisted above the app is source by its link form and by its normalized path (4e final pass).
    (17, "5552211bf667d10fc4c686cde780f57e6884de2f1928bd04928aa19126b31b0a"),
    (18, "2f38269e42bef726bdeb8317c4aef5a2efac86139ad30d18a8e2f74ecd1c9a8e"),
    // 19: the threads and the blocking tasks of the step start through the span helpers of `ferrobase_log` (plan 9-1,
    // Task 4b).
    (19, "bd4bbbb00877b4fcdbb5e104b77743a91246c4431c062a51b0a0c16bc3aa193f"),
    // 20: the step reads `ferrobase` of package.json through the `AppKey` registry (fix G).
    (20, "7f7c23e6b503171bca78e5c5dff874c32fa4709dc57f3ffea30a64b6276dfadb"),
    // 21: the temporary directories of the step's tests come from `ferrobase-testlog` (mode 0700); the step is the same.
    (21, "f2c667b72453a083d0e192d6a84be0603a69f155b75f87ea221e71525584dc5e"),
    // 22: the worklets gate of the native build reads the tables of worklet_sites.rs (G43).
    (22, "23054568ad27d1b11271c93e848ae5d6eb3ba92c8a10a969d6aa75b465904edb"),
    // 23: one `map(..).unwrap_or_default()` became `map_or_default(..)` for the Rust 1.98 lints (merge of main into
    // mail-2); the step is the same.
    (23, "68ea78d8aae1e087344edd4db0083fead0cb2c3db2067bae13a50efab9948340"),
    // 24: the web build writes the worklet directives before the compiler too (G52): its key text has
    // `worklet-directives=on`.
    (24, "e379c7fb3497065bc08a20d8bc365d43ba7ce16ee7d8bfe83bcbcee0ac590449"),
    // 25: `ClientPackage` has slot types, slot entries and optional peers (G32): a test literal of react_compiler.rs
    // changed; the step is the same.
    (25, "5c8ecb19e874d9550981aa5b3c4d266ba381aca272e239dae8632b1925cb893c"),
    // 26: one tag writer (`write_tag`) for every cache directory, with a generic tag text (G83); the step is the same.
    (26, "b5712c11b13c8a568b92295219d0afa2d0afe3281b5f8e2588c87ad825b466e1"),
    // 27: doc comments (rustdoc warnings); the step is the same.
    (27, "7c758773659ddfaf12b96014577809d01a1b36790f98cbf8bf6fea26e890b6b3"),
    // 28: ClientPackage has public_routes (G33): a test literal of react_compiler.rs changed; the step is the same.
    (28, "81b754cf34c6e5c8bc842c7adf3f50e848e1fa1c9b19380eb1b95f34decc26f9"),
    // 29: only the number changed (nb-g38 Task 6, the class-field rule of plain scripts of `node_modules`): the bump
    // invalidates the old entries. The cache does not hold the class-field step, which runs after the compiler.
    (29, "9d54c5e71ce2217293dea901518189df05486a5b718cbe3c9ab297deaaa8e0ca"),
    // 30: the JSON parses of the step go through ferrobase_json.
    (30, "78d61e8a3836118e67f5ce51b2985d7eca0043625502b0a2e17af592064a31fd"),
];

/// SHA-256 over, for each file of [`STEP_FILES`] below `root`, its path and a line end, then the SHA-256 of its bytes
/// in hex and a line end.
fn step_hash(root: &Path) -> String {
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut list = Sha256::new();
    for path in STEP_FILES {
        let bytes = std::fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        list.update(format!("{path}\n{}\n", hex(&Sha256::digest(&bytes))));
    }
    hex(&list.finalize())
}

#[test]
fn the_step_version_follows_the_source_of_the_step() {
    let versions: Vec<u32> = STEP_RECORDED.iter().map(|(version, _)| *version).collect();
    assert!(versions.windows(2).all(|pair| pair[0] < pair[1]), "the versions of STEP_RECORDED must rise: {versions:?}");
    let Some(&(version, recorded)) = STEP_RECORDED.last() else { panic!("STEP_RECORDED is empty") };
    let found = step_hash(Path::new(env!("CARGO_MANIFEST_DIR")));
    assert_eq!(
        (ferrobase_build::react_compiler_step_version_for_tests(), found.as_str()),
        (version, recorded),
        "the source of the React Compiler step changed (or STEP_VERSION did): change STEP_VERSION in \
         src/react_compiler/cache.rs to {} and re-record: add the line ({}, \"<hash>\") to STEP_RECORDED in \
         tests/react_compiler_cache.rs, with the hash that this message gives on the left after the change",
        version + 1,
        version + 1
    );
}

/// The hash is over exact bytes, so a checkout must not change line ends of the step files: `.gitattributes` gives
/// each `-text`.
#[test]
fn a_checkout_keeps_the_bytes_of_the_step_files() {
    let attributes = std::fs::read_to_string(repo().join(".gitattributes")).unwrap();
    for path in STEP_FILES {
        let line = format!("crates/ferrobase-build/{path} -text");
        assert!(attributes.lines().any(|l| l == line), ".gitattributes has no line `{line}`");
    }
}

#[test]
fn a_changed_step_file_changes_the_step_hash() {
    let root = ferrobase_testlog::private_tempdir();
    for path in STEP_FILES {
        write(root.path(), path, "a\n");
    }
    let first = step_hash(root.path());
    for path in STEP_FILES {
        write(root.path(), path, "b\n");
        assert_ne!(step_hash(root.path()), first, "{path}");
        write(root.path(), path, "a\n");
        assert_eq!(step_hash(root.path()), first);
    }
}
