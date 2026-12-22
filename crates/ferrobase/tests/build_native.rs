//! The `build-native` command, run as the real binary: bytecode from the embedded Hermes compiler,
//! `--plain-js`, the JSON result and the JSON error with its code, and the exit codes.
use crate::generate_app;

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::OnceLock,
};

use serde_json::Value;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// One empty directory for the `PATH` of every command: the build needs no program on the machine.
fn empty_path_dir() -> &'static Path {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(ferrobase_testlog::private_tempdir).path()
}

/// A generated app with its `node_modules`, in `work/app`.
fn app(work: &Path) -> PathBuf {
    let app = work.join("app");
    generate_app::generate_app(&app, &generate_app::Spec { routes: generate_app::KIND_ROUTES, seed: 1 }).unwrap();
    generate_app::link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });
    app
}

/// An app in `work/app` with the `package.json` of the native e2e fixture and its `node_modules` (One with the
/// launcher patch), and no `ios/` files. The fixture holds the lock of its `node_modules`: keep it while the app is used.
fn patched_app(work: &Path) -> (PathBuf, ferrobase_build::fixture_lock::NativeFixture) {
    let fixture = ferrobase_build::fixture_lock::native_fixture();
    let app = work.join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::copy(fixture.join("package.json"), app.join("package.json")).unwrap();
    std::os::unix::fs::symlink(fixture.join("node_modules").canonicalize().unwrap(), app.join("node_modules")).unwrap();
    (app, fixture)
}

/// `ferrobase build-native --app <app> --out <out>` with more arguments, an empty environment and an empty `PATH`.
fn build_native(app: &Path, out: &Path, more: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ferrobase"))
        .arg("build-native")
        .arg("--app")
        .arg(app)
        .arg("--out")
        .arg(out)
        .args(more)
        .env_clear()
        .env("PATH", empty_path_dir())
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The one JSON object on stdout.
fn json(output: &Output) -> Value {
    let text = stdout(output);
    assert_eq!(text.lines().count(), 1, "stdout must be one line: {text:?}\nstderr: {}", stderr(output));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {text:?}"))
}

/// The bytecode version of a compiled file: the little-endian u32 at byte offset 8.
fn bytecode_version(file: &Path) -> u32 {
    let bytes = std::fs::read(file).unwrap();
    u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]])
}

#[test]
fn build_native_writes_bytecode() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let out = work.path().join("native");
    let output = build_native(&app, &out, &["--platform", "android", "--json"]);
    assert!(
        !stderr(&output).contains("has no Hermes compiler"),
        "this ferrobase binary has no Hermes compiler; run tools/build-hermesc.sh and build ferrobase again: {}",
        stderr(&output)
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let value = json(&output);
    assert_eq!(value["platform"], "android");
    assert_eq!(value["bytecodeVersion"], 99);
    assert_eq!(value["bundleId"].as_str().unwrap().len(), 20);
    let files: Vec<&str> = value["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
    assert!(files.contains(&"bundle.hbc") && files.contains(&"native.json"), "{files:?}");
    assert!(!files.contains(&"bundle.js"), "{files:?}");
    assert_eq!(bytecode_version(&out.join("bundle.hbc")), 99);
    let manifest = ferrobase_build::read_native_manifest(&out).unwrap();
    assert_eq!(manifest.bundle_id, value["bundleId"]);
    assert_eq!(manifest.launch, "bundle.hbc");
    // The generated app has no ferrobase.nativeAppName: the JSON result carries the warning.
    let warnings = value["warnings"].as_array().unwrap_or_else(|| panic!("no warnings list: {value}"));
    let name_warning = warnings.iter().find(|w| w["code"] == "native_app_name_default");
    let name_warning = name_warning.unwrap_or_else(|| panic!("no native_app_name_default warning: {warnings:?}"));
    assert_eq!(name_warning["file"], "package.json");
    assert!(name_warning["message"].as_str().unwrap().contains("ferrobase.nativeAppName"), "{name_warning}");

    // Without --json, stdout holds the output path only, and stderr the warning.
    let again = build_native(&app, &out, &["--platform", "android"]);
    assert!(again.status.success(), "{}", stderr(&again));
    assert_eq!(stdout(&again), format!("{}\n", out.display()));
    assert!(
        stderr(&again).lines().any(|line| line.starts_with("warning: ") && line.contains("ferrobase.nativeAppName")),
        "{}",
        stderr(&again)
    );
}

#[test]
fn plain_js_flag_writes_js() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let out = work.path().join("native");
    // Android: an iOS fingerprint must be the value of the app (`ios_fingerprint_is_checked`).
    let output = build_native(&app, &out, &["--platform", "android", "--plain-js", "--no-minify", "--fingerprint", "fp-1", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let value = json(&output);
    assert_eq!(value["platform"], "android");
    assert_eq!(value["bytecodeVersion"], Value::Null);
    assert!(out.join("bundle.js").is_file());
    assert!(!out.join("bundle.hbc").exists());
    let manifest = ferrobase_build::read_native_manifest(&out).unwrap();
    assert_eq!(manifest.launch, "bundle.js");
    assert_eq!(manifest.fingerprint.as_deref(), Some("fp-1"));
    // --no-minify keeps the white space of the code.
    assert!(std::fs::read_to_string(out.join("bundle.js")).unwrap().lines().count() > 1000);
}

#[test]
fn the_json_has_the_update_id_with_a_fingerprint_and_null_without() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let out = work.path().join("native");
    let output = build_native(&app, &out, &["--platform", "android", "--plain-js", "--fingerprint", "0123456789abcdef0123", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let id = json(&output)["updateId"].as_str().map_or_else(|| panic!("no updateId: {}", stdout(&output)), String::from);
    assert_eq!(id, ferrobase_build::update_id(&ferrobase_build::read_native_manifest(&out).unwrap()).unwrap());
    assert_eq!(id.len(), 32);
    // The text result is the output path only.
    let output = build_native(&app, &out, &["--platform", "android", "--plain-js", "--fingerprint", "0123456789abcdef0123"]);
    assert_eq!(stdout(&output), format!("{}\n", out.display()));
    let output = build_native(&app, &out, &["--platform", "ios", "--plain-js", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let value = json(&output);
    assert!(value.get("updateId").is_some_and(Value::is_null), "{value}");
}

/// An iOS `--fingerprint` is the value of the app's native tree with the bundle's link set: the value of the binary
/// that links the bundle's groups builds, another value is refused. The generated app has One as published, so the
/// `ferrobase fingerprint` command refuses it (`ota_patch_missing`); the value comes from the library, which does not
/// check the patch.
#[test]
fn ios_fingerprint_is_checked() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let out = work.path().join("native");
    // The bundle's own link set, written as `one prebuild` writes the binary's.
    let output = build_native(&app, &out, &["--platform", "ios", "--plain-js", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let set = ferrobase_build::read_native_manifest(&out).unwrap().ios_link_set.expect("an iOS build records its link set");
    std::fs::create_dir_all(app.join("ios")).unwrap();
    std::fs::write(app.join("ios/one-link-set.json"), serde_json::to_string(&set).unwrap()).unwrap();
    let value = ferrobase_build::fingerprint(&app, ferrobase_build::Platform::Ios, ferrobase_build::BYTECODE_VERSION).unwrap().value;
    let value = value.as_str();
    assert_eq!(value.len(), 20, "{value:?}");
    let output = build_native(&app, &out, &["--platform", "ios", "--plain-js", "--fingerprint", value, "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = build_native(&app, &out, &["--platform", "ios", "--plain-js", "--fingerprint", "0123456789abcdef0123", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(json(&output)["error"]["code"], "fingerprint_mismatch");
}

/// `--configuration debug`: a debug binary links every group, so it has its own iOS value and needs no
/// `ios/one-link-set.json` (review of Task 20a, finding 3). The app is the native fixture's `package.json` with its
/// `node_modules` (One with the launcher patch), so the command's patch check passes.
#[test]
fn a_debug_configuration_has_its_own_ios_fingerprint() {
    let work = ferrobase_testlog::private_tempdir();
    let (app, _fixture) = patched_app(work.path());
    let app_text = app.to_str().unwrap();
    let value = |output: &Output| String::from_utf8(output.stdout.clone()).unwrap().trim().to_string();
    let output = fingerprint(&["--app", app_text, "--platform", "ios", "--configuration", "debug"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let debug = value(&output);
    let expected = ferrobase_build::debug_fingerprint(&app, ferrobase_build::Platform::Ios, ferrobase_build::BYTECODE_VERSION).unwrap();
    assert_eq!(debug, expected.value);
    // A release value needs the file; then it differs from the debug value.
    let output = fingerprint(&["--app", app_text, "--platform", "ios", "--configuration", "release", "--json"]);
    assert_eq!(json(&output)["error"]["code"], "ios_link_set_missing");
    std::fs::create_dir_all(app.join("ios")).unwrap();
    std::fs::write(app.join("ios/one-link-set.json"), r#"{"groups":[],"frameworks":[]}"#).unwrap();
    let release = value(&fingerprint(&["--app", app_text, "--platform", "ios"]));
    assert_eq!(release.len(), 20, "{release:?}");
    assert_ne!(release, debug);
    assert_eq!(value(&fingerprint(&["--app", app_text, "--platform", "ios", "--configuration", "release"])), release);
    let output = fingerprint(&["--app", app_text, "--platform", "ios", "--configuration", "profile"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
}

#[test]
fn unknown_platform_is_an_error_that_lists_the_platforms() {
    let work = ferrobase_testlog::private_tempdir();
    let output = build_native(work.path(), &work.path().join("native"), &["--platform", "windows", "--plain-js"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = stderr(&output);
    assert!(text.contains("windows") && text.contains("ios") && text.contains("android"), "{text}");
    assert!(stdout(&output).is_empty());
}

#[test]
fn json_error_has_the_code() {
    let work = ferrobase_testlog::private_tempdir();
    let missing = work.path().join("no-such-app");
    let out = work.path().join("native");
    let output = build_native(&missing, &out, &["--platform", "ios", "--plain-js", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let value = json(&output);
    assert_eq!(value["error"]["code"], "app_dir_unreadable", "{value}");
    assert!(value["error"]["message"].as_str().unwrap().contains("no-such-app"), "{value}");
    assert!(stderr(&output).lines().any(|l| l.starts_with("error: ") && l.contains("no-such-app")), "{}", stderr(&output));
    assert!(!out.exists());

    // Without --json, stdout is empty.
    let output = build_native(&missing, &out, &["--platform", "ios", "--plain-js"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).is_empty());
}

/// The time limit of `build-native` gives the error code and the exit code of `ferrobase build`, and no
/// output. The compiler never ends, so the limit always fires: during the bundle step on a slow machine, or
/// while the compiler runs. Both give the same result, so the test does not depend on the speed of the
/// machine. That a stop kills a running compiler is proved in `crates/ferrobase-build/tests/native_hermes.rs`
/// (`cancel_during_compile_kills_the_compiler_and_keeps_the_last_output`), in an order that the test sets
/// with events; the time limit stops the build through that cancel.
#[test]
fn time_limit_gives_the_codes_of_build() {
    use std::os::unix::fs::PermissionsExt;
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());

    // The error code and the exit code of `ferrobase build` at its time limit.
    let web = Command::new(env!("CARGO_BIN_EXE_ferrobase"))
        .args(["build", "--time-limit", "0.001", "--json", "--app"])
        .arg(&app)
        .arg("--out")
        .arg(work.path().join("web"))
        .env_clear()
        .env("PATH", empty_path_dir())
        .output()
        .unwrap();
    let web_error = json(&web);
    assert_eq!(web_error["error"]["code"], "time_limit", "{web_error}");

    // A compiler that never ends. On most machines the bundle step ends within the limit, and the limit
    // fires while this compiler runs.
    let compiler = work.path().join("hanging-hermesc");
    std::fs::write(&compiler, "#!/bin/sh\nexec /bin/sleep 100000\n").unwrap();
    std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o755)).unwrap();
    let parent = work.path().join("site");
    let out = parent.join("native");
    let output = build_native(&app, &out, &["--platform", "ios", "--json", "--time-limit", "10", "--hermesc", compiler.to_str().unwrap()]);
    let value = json(&output);
    assert_eq!(value["error"]["code"], web_error["error"]["code"], "{value}");
    assert_eq!(output.status.code(), web.status.code(), "{}", stderr(&output));
    assert!(!out.exists());
}

/// `ferrobase fingerprint` with these arguments, an empty environment and an empty `PATH`.
fn fingerprint(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ferrobase")).arg("fingerprint").args(args).env_clear().env("PATH", empty_path_dir()).output().unwrap()
}

/// A small stand-in app in `dir`: React Native and one package with native code for both platforms.
fn fingerprint_app(dir: &Path) {
    let files = [
        ("package.json", r#"{"name":"stand-in","dependencies":{"react-native":"0.88.0","native-pkg":"1.0.0"}}"#),
        ("node_modules/react-native/package.json", r#"{"name":"react-native","version":"0.88.0"}"#),
        ("node_modules/react-native/React.podspec", "Pod::Spec.new\n"),
        ("node_modules/react-native/sdks/hermes-engine/version.properties", "HERMES_VERSION_NAME=260318099.0.4\n"),
        ("node_modules/native-pkg/package.json", r#"{"name":"native-pkg","version":"1.0.0"}"#),
        ("node_modules/native-pkg/native-pkg.podspec", "Pod::Spec.new\n"),
        ("node_modules/native-pkg/ios/A.m", "// ios\n"),
        ("node_modules/native-pkg/android/build.gradle", "// gradle\n"),
    ];
    for (name, text) in files {
        let file = dir.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
}

#[test]
fn fingerprint_command_prints_the_value() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    fingerprint_app(&app);
    // The stand-in app has no One, so the patch check of the command passes (an app with no One has no launcher).
    assert_eq!(ferrobase_build::installed_package(&app, "one").unwrap(), None);
    let app_text = app.to_str().unwrap();
    for platform in [ferrobase_build::Platform::Ios, ferrobase_build::Platform::Android] {
        let expected = ferrobase_build::fingerprint(&app, platform, ferrobase_build::BYTECODE_VERSION).unwrap();
        let output = fingerprint(&["--app", app_text, "--platform", platform.as_str()]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(stdout(&output), format!("{}\n", expected.value));
        assert!(stderr(&output).is_empty(), "{}", stderr(&output));

        let output = fingerprint(&["--app", app_text, "--platform", platform.as_str(), "--json"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let value = json(&output);
        assert_eq!(value["fingerprint"], expected.value.as_str(), "{value}");
        assert_eq!(value["platform"], platform.as_str(), "{value}");
        assert_eq!(value["bytecodeVersion"], ferrobase_build::BYTECODE_VERSION, "{value}");
        assert_eq!(value["inputs"].as_array().unwrap().len(), expected.inputs.len(), "{value}");
        let packages = value["packages"].as_array().unwrap();
        assert_eq!(packages.len(), expected.packages.len(), "{value}");
        assert!(packages.iter().any(|p| p["name"] == "native-pkg" && p["nativeFiles"].as_u64().unwrap() > 0), "{value}");
    }

    // A failure: exit 1, the error JSON with the code, and an `error:` line.
    let missing = work.path().join("no-such-app");
    let output = fingerprint(&["--app", missing.to_str().unwrap(), "--platform", "ios", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(json(&output)["error"]["code"], "app_dir_unreadable");
    assert!(stderr(&output).starts_with("error: "), "{}", stderr(&output));
    let output = fingerprint(&["--app", app_text, "--platform", "windows"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stdout(&output).is_empty());
}

/// Whether a directory below `tmp` holds the installed compiler (`<dir>/hermes/hermesc`).
fn compiler_installed(tmp: &Path) -> bool {
    std::fs::read_dir(tmp).unwrap().any(|entry| entry.unwrap().path().join("hermes/hermesc").is_file())
}

/// A SIGINT or a SIGTERM stops `build-native` as a time limit does (the code `interrupted`, the output as it was),
/// and the temporary directory of the embedded compiler goes with it. The signal comes as soon as the compiler is
/// installed; when the build has ended before it, the command ends normally, also with no directory left.
#[test]
fn a_signal_stops_the_build_and_leaves_no_temporary_compiler() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    for signal in ["INT", "TERM"] {
        let tmp = ferrobase_testlog::private_tempdir();
        let out = work.path().join(format!("native-{signal}"));
        let mut child = Command::new(env!("CARGO_BIN_EXE_ferrobase"))
            .args(["build-native", "--platform", "ios", "--json", "--app"])
            .arg(&app)
            .arg("--out")
            .arg(&out)
            .env_clear()
            .env("PATH", empty_path_dir())
            .env("TMPDIR", tmp.path())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        while !compiler_installed(tmp.path()) && child.try_wait().unwrap().is_none() {
            assert!(started.elapsed() < std::time::Duration::from_secs(60), "the compiler was not installed");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let kill = Command::new("/bin/kill").arg(format!("-{signal}")).arg(child.id().to_string()).status().unwrap();
        assert!(kill.success());
        let output = child.wait_with_output().unwrap();
        let left: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().map(|e| e.unwrap().path()).collect();
        assert!(left.is_empty(), "SIG{signal}: the command left {left:?} ({})", stderr(&output));
        if output.status.code() == Some(0) {
            continue;
        }
        assert_eq!(output.status.code(), Some(1), "SIG{signal}: {:?} {}", output.status, stderr(&output));
        let value = json(&output);
        assert_eq!(value["error"]["code"], "interrupted", "{value}");
        assert!(value["error"]["message"].as_str().unwrap().contains(&format!("SIG{signal}")), "{value}");
        assert!(!out.exists(), "SIG{signal}: an interrupted build wrote its output");
    }
}

/// A copy of the React Compiler fixture of the build crate in `work/app`, with the example's `node_modules`. The
/// compiler changes 3 of its files and reads 1 that it does not change.
fn compiler_fixture(work: &Path) -> PathBuf {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    let app = work.join("app");
    copy(&repo_root().join("crates/ferrobase-build/tests/fixture-react-compiler"), &app);
    let modules = repo_root().join("example/node_modules").canonicalize().expect("run `pnpm install --frozen-lockfile` in example/");
    std::os::unix::fs::symlink(modules, app.join("node_modules")).unwrap();
    app
}

/// `build-native --platform ios --plain-js --json` with more arguments, which must succeed: its JSON.
fn built_plain(app: &Path, out: &Path, more: &[&str]) -> Value {
    let output = build_native(app, out, &[&["--platform", "ios", "--plain-js", "--json"], more].concat());
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    json(&output)
}

#[test]
fn the_json_has_the_react_compiler_report() {
    let work = ferrobase_testlog::private_tempdir();
    let app = compiler_fixture(work.path());
    let value = built_plain(&app, &work.path().join("native"), &[]);
    let report = &value["reactCompiler"];
    assert_eq!(report["state"], "on", "{value}");
    assert_eq!(report["compiledFiles"], 3, "{value}");
    assert_eq!(report["skipped"][0]["file"], "app/memo.tsx", "{value}");
    assert!(report.get("omittedSkipped").is_none(), "{value}");
    // Without --json: the counts on stderr, the output path alone on stdout.
    let out = work.path().join("text");
    let output = build_native(&app, &out, &["--platform", "ios", "--plain-js"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), format!("{}\n", out.display()));
    let text = stderr(&output);
    assert!(text.lines().any(|l| l == "React Compiler: 3 files compiled, 1 unchanged, 0 failed, 1 functions not compiled"), "{text}");
}

#[test]
fn no_react_compiler_changes_the_bundle_id() {
    let work = ferrobase_testlog::private_tempdir();
    let app = compiler_fixture(work.path());
    let on = built_plain(&app, &work.path().join("on"), &[]);
    let off = built_plain(&app, &work.path().join("off"), &["--no-react-compiler"]);
    assert_eq!(on["reactCompiler"]["state"], "on", "{on}");
    assert_eq!(off["reactCompiler"]["state"], "off (option)", "{off}");
    assert_ne!(on["bundleId"], off["bundleId"]);
    let text = build_native(&app, &work.path().join("off-text"), &["--platform", "ios", "--plain-js", "--no-react-compiler"]);
    assert_eq!(text.status.code(), Some(0), "{}", stderr(&text));
    assert!(!stderr(&text).contains("React Compiler"), "{}", stderr(&text));
}

#[test]
fn the_cache_flag_fills_the_cache_and_the_second_build_reads_it() {
    let work = ferrobase_testlog::private_tempdir();
    let app = compiler_fixture(work.path());
    let cache = work.path().join("c");
    let cache = cache.to_str().unwrap();
    let out = work.path().join("native");
    let counts = |value: &Value| (value["reactCompiler"]["cacheHits"].as_u64(), value["reactCompiler"]["cacheMisses"].as_u64());
    let cold = built_plain(&app, &out, &["--cache", cache]);
    assert_eq!(counts(&cold), (Some(0), Some(4)), "{cold}");
    let warm = built_plain(&app, &out, &["--cache", cache]);
    assert_eq!(counts(&warm), (Some(4), Some(0)), "{warm}");
    assert_eq!(cold["bundleId"], warm["bundleId"]);
    let strip = |mut value: Value| {
        let report = value["reactCompiler"].as_object_mut().unwrap();
        report.remove("cacheHits").unwrap();
        report.remove("cacheMisses").unwrap();
        value
    };
    assert_eq!(strip(cold), strip(warm));
}

/// With the compiler off, by the flag or by the key of `package.json`, the build does not touch the `--cache`
/// directory: it does not check it, create it or tag it. With both, the state is the one of the flag.
#[test]
fn with_the_compiler_off_the_cache_is_not_touched() {
    let work = ferrobase_testlog::private_tempdir();
    let app = compiler_fixture(work.path());
    let out = work.path().join("native");
    // A file is a place that the build refuses with the compiler on.
    let file = work.path().join("file");
    std::fs::write(&file, "not a directory").unwrap();
    let file = file.to_str().unwrap();
    let refused = build_native(&app, &out, &["--platform", "ios", "--plain-js", "--json", "--cache", file]);
    assert_eq!(refused.status.code(), Some(1), "{}", stderr(&refused));
    assert_eq!(json(&refused)["error"]["code"], "cache_dir_invalid", "{}", stdout(&refused));
    let new = work.path().join("new");
    let new = new.to_str().unwrap();
    for cache in [file, new] {
        let off = built_plain(&app, &out, &["--no-react-compiler", "--cache", cache]);
        assert_eq!(off["reactCompiler"]["state"], "off (option)", "{off}");
    }
    assert!(!work.path().join("new").exists());
    let package = app.join("package.json");
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(&package).unwrap()).unwrap();
    value["ferrobase"] = serde_json::json!({ "reactCompiler": false });
    std::fs::write(&package, value.to_string()).unwrap();
    for cache in [file, new] {
        let off = built_plain(&app, &out, &["--cache", cache]);
        assert_eq!(off["reactCompiler"]["state"], "off (package.json)", "{off}");
    }
    assert!(!work.path().join("new").exists());
    assert_eq!(std::fs::read_to_string(file).unwrap(), "not a directory");
    let both = built_plain(&app, &out, &["--no-react-compiler"]);
    assert_eq!(both["reactCompiler"]["state"], "off (option)", "{both}");
}

/// A bundle step that fails after React Compiler ran keeps the report and the warnings in the JSON error.
#[test]
fn a_failed_build_keeps_the_react_compiler_report_and_the_warnings() {
    let work = ferrobase_testlog::private_tempdir();
    let app = compiler_fixture(work.path());
    std::fs::write(app.join("app/index.tsx"), "export default function Home() {\n    return <View>\n}\n").unwrap();
    let out = work.path().join("native");
    let output = build_native(&app, &out, &["--platform", "ios", "--plain-js", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(!out.exists());
    let value = json(&output);
    assert_eq!(value["error"]["file"], "app/index.tsx", "{value}");
    let report = &value["reactCompiler"];
    assert_eq!(report["state"], "on", "{value}");
    assert_eq!(report["failedFiles"], 1, "{value}");
    assert_eq!(report["failed"][0]["file"], "app/index.tsx", "{value}");
    assert_eq!(report["skipped"][0]["file"], "app/memo.tsx", "{value}");
    let warnings = value["warnings"].as_array().unwrap_or_else(|| panic!("no warnings: {value}"));
    assert!(warnings.iter().any(|w| w["code"] == "react_compiler_failed" && w["file"] == "app/index.tsx"), "{value}");
}
