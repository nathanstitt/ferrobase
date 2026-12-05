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

    // Without --json, stdout holds the output path only.
    let again = build_native(&app, &out, &["--platform", "android"]);
    assert!(again.status.success(), "{}", stderr(&again));
    assert_eq!(stdout(&again), format!("{}\n", out.display()));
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
