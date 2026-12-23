//! The build identity of the binary (plan G85): `ferrobase build` writes the identity of the load to `build.json`, from
//! the env of the process or from the `.git` of the app; a bad env value stops the build and is never echoed; and
//! `serve --prebuilt` gives server code the identity of `build.json`, not one of its own process.
use crate::common;

use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::Path,
    process::Output,
};

use common::{Server, example_copy, ferrobase, serve_command, start_command};
use ferrobase_build::{BUILD_COMMIT_ENV, SOURCE_DATE_EPOCH_ENV};
use serde_json::{Value, json};

/// A commit of 40 lower-case hex characters.
const A: &str = "0123456789abcdef0123456789abcdef01234567";

/// The server code of `notes` for the serve test: a public route that gives the `build` of `ferrobase:server`.
const BUILD_ROUTE: &str =
    "import { build, routes } from 'ferrobase:server'\nroutes.get('/build', async () => Response.json(build), { public: true })\n";

/// `ferrobase build --app <app> --out <out>` with `more` arguments and the env `env`.
fn build(app: &Path, out: &Path, env: &[(&str, &str)], more: &[&str]) -> Output {
    let mut command = ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.to_str().unwrap()]);
    command.args(more);
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().unwrap()
}

/// The JSON of `build.json` in `out`.
fn build_json(out: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(out.join("build.json")).unwrap()).unwrap()
}

/// The `build` field of the `build.json` of a build of `app` with `env`, which must succeed.
fn identity_of(app: &Path, env: &[(&str, &str)]) -> Value {
    let root = ferrobase_testlog::private_tempdir();
    let out = root.path().join("web");
    let output = build(app, &out, env, &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    build_json(&out)["build"].clone()
}

/// The version of the manifest of `notes` in the example.
const NOTES_VERSION: &str = "1.0.0";

/// A copy of the example with a `.git` that is a link: the reader stops there (a link gives no commit), so a
/// repository above the temporary directory cannot give the app or its packages a commit.
fn example_with_no_repository() -> tempfile::TempDir {
    let app = example_copy();
    std::os::unix::fs::symlink("nowhere", app.path().join(".git")).unwrap();
    app
}

#[test]
fn build_json_holds_the_env_commit_the_time_and_each_package() {
    let app = example_with_no_repository();
    let manifest = std::fs::read_to_string(app.path().join("packages/notes/manifest.ts")).unwrap();
    assert!(manifest.contains(&format!("version: '{NOTES_VERSION}'")), "the example's notes changed its version: {manifest}");
    let build = identity_of(app.path(), &[(BUILD_COMMIT_ENV, A), (SOURCE_DATE_EPOCH_ENV, "1700000000")]);
    assert_eq!(build["app"], json!({"builtAt": 1_700_000_000_000u64, "commit": A}), "{build}");
    assert_eq!(build["server"], json!({"version": env!("CARGO_PKG_VERSION")}), "{build}");
    let keys: BTreeSet<&str> = build["packages"].as_object().unwrap().keys().map(String::as_str).collect();
    // The example's `packages/` holds `drive` and `notes`; its `package.json` names no npm package; `drive` needs the
    // Rust package `dav` of the binary, which the set adds as a peer. Each package of the set is a key.
    assert_eq!(keys, BTreeSet::from(["dav", "drive", "notes"]), "{build}");
    assert_eq!(build["packages"]["notes"], json!({"commit": null, "version": NOTES_VERSION}), "{build}");
    // A Rust package of the binary has no commit; its version is the binary's.
    assert_eq!(build["packages"]["dav"], json!({"commit": null, "version": env!("CARGO_PKG_VERSION")}), "{build}");
}

#[test]
fn build_json_reads_the_head_of_the_app_repository() {
    let app = example_copy();
    let git = app.path().join(".git");
    std::fs::create_dir_all(git.join("refs/heads")).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(git.join("refs/heads/main"), format!("{A}\n")).unwrap();
    let build = identity_of(app.path(), &[]);
    assert_eq!((build["app"]["commit"].as_str(), build["app"]["builtAt"].is_null()), (Some(A), true), "{build}");
    // `packages/notes` is in the same repository.
    assert_eq!(build["packages"]["notes"]["commit"].as_str(), Some(A), "{build}");
}

#[test]
fn a_bad_env_value_stops_the_build_and_is_not_echoed() {
    let app = example_copy();
    for (name, value, code) in [
        (BUILD_COMMIT_ENV, "not-a-commit-MARKER", "invalid_build_commit"),
        (SOURCE_DATE_EPOCH_ENV, "12x-MARKER", "invalid_source_date_epoch"),
    ] {
        let root = ferrobase_testlog::private_tempdir();
        let out = root.path().join("web");
        let output = build(app.path(), &out, &[(name, value)], &["--json"]);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{name}: {stdout} {stderr}");
        let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{name}: no JSON: {stdout:?} {stderr:?}"));
        assert_eq!(json["error"]["code"], code, "{json}");
        assert!(!stdout.contains("MARKER") && !stderr.contains("MARKER"), "{name}: {stdout} {stderr}");
        assert!(!out.exists(), "{name}");
        // `types` loads the app on the same path as `build`: it stops too, and does not echo the value.
        let types = ferrobase(&["types", "--app", app.path().to_str().unwrap()]).env(name, value).output().unwrap();
        let stderr = String::from_utf8_lossy(&types.stderr).into_owned();
        assert_ne!(types.status.code(), Some(0), "{name}: {stderr}");
        assert!(stderr.contains(&format!("the environment variable {name} must be")), "{name}: {stderr}");
        assert!(!stderr.contains("MARKER") && !String::from_utf8_lossy(&types.stdout).contains("MARKER"), "{name}: {stderr}");
    }
}

/// A raw HTTP request and the body of its reply.
fn request(server: &Server, method: &str, path: &str, headers: &[(&str, &str)]) -> Vec<u8> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    let mut text = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    text.push_str("\r\n");
    stream.write_all(text.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("a response head");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
    raw[split + 4..].to_vec()
}

#[test]
fn serve_prebuilt_gives_server_code_the_identity_of_build_json() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server/index.ts"), BUILD_ROUTE).unwrap();
    let root = ferrobase_testlog::private_tempdir();
    let out = root.path().join("web");
    let output = build(app.path(), &out, &[(BUILD_COMMIT_ENV, A), (SOURCE_DATE_EPOCH_ENV, "1700000000")], &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let manifest = build_json(&out);
    // Else both sides are `unknown()`, and the comparison below passes also when the server ignores `build.json`.
    assert_eq!(manifest["build"]["app"]["commit"].as_str(), Some(A), "{manifest}");
    let data = ferrobase_testlog::private_tempdir();
    // `serve_command` clears the env, so the serve process has no identity env of its own.
    let mut command = serve_command(app.path(), data.path());
    command.args(["--prebuilt", out.to_str().unwrap()]);
    let server = start_command(&mut command);
    let body = request(&server, "GET", "/api/notes/build", &[]);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), manifest["build"]);
}
