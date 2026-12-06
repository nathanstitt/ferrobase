//! The `build-native` command, run as the real binary: bytecode from the embedded Hermes compiler,
//! `--plain-js`, the JSON result and the JSON error with its code, and the exit codes.
#[path = "../../ferrobase-build/tests/support/generate_app.rs"]
mod generate_app;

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
    DIR.get_or_init(|| tempfile::tempdir().unwrap()).path()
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
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let out = work.path().join("native");
    let output = build_native(&app, &out, &["--platform", "ios", "--plain-js", "--no-minify", "--fingerprint", "fp-1", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let value = json(&output);
    assert_eq!(value["platform"], "ios");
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
fn unknown_platform_is_an_error_that_lists_the_platforms() {
    let work = tempfile::tempdir().unwrap();
    let output = build_native(work.path(), &work.path().join("native"), &["--platform", "windows", "--plain-js"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = stderr(&output);
    assert!(text.contains("windows") && text.contains("ios") && text.contains("android"), "{text}");
    assert!(stdout(&output).is_empty());
}

#[test]
fn json_error_has_the_code() {
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let app = work.path().join("app");
    fingerprint_app(&app);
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
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    for signal in ["INT", "TERM"] {
        let tmp = tempfile::tempdir().unwrap();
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
