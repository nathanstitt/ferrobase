//! `serve --native`, `--native-channel` and `--prebuilt-native` (spec section 9, `ferrobase serve`): the real binary on
//! the generated app (12 routes, seed 1), its ready line, and the answers of `/ota/v1` after the start.
use crate::common;
use crate::generate_app;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use common::{Server, ferrobase, serve_command};
use serde_json::Value;
use sha2::{Digest, Sha256};

const NO_COMPILER: &str = "this ferrobase binary has no Hermes compiler; run tools/build-hermesc.sh and build ferrobase again";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The generated app in `<work>/app`, with `node_modules` linked to the installed packages.
fn app(work: &Path) -> PathBuf {
    let app = work.join("app");
    generate_app::generate_app(&app, &generate_app::Spec { routes: generate_app::KIND_ROUTES, seed: 1 }).unwrap();
    generate_app::link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });
    app
}

/// The end of a start: the server and its ready line, or the exit code of a start that stopped.
enum Start {
    Ready(Server, Value),
    Stopped(Option<i32>),
}

impl Start {
    fn ready(self, log: &Path) -> (Server, Value) {
        match self {
            Start::Ready(server, ready) => (server, ready),
            Start::Stopped(code) => panic!("the start stopped with {code:?}: {}", std::fs::read_to_string(log).unwrap()),
        }
    }
}

/// `serve` of `app` on `data` with `more`; its log goes to `log`. Waits for the ready line or for the end of the
/// process. A binary with no Hermes compiler fails the test with the text of `native_numbers.rs`.
fn start(app: &Path, data: &Path, more: &[&str], log: &Path) -> Start {
    let mut child = serve_command(app, data).args(more).stdout(Stdio::piped()).stderr(std::fs::File::create(log).unwrap()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    if line.is_empty() {
        let code = child.wait().unwrap().code();
        let stderr = std::fs::read_to_string(log).unwrap();
        assert!(!stderr.contains("has no Hermes compiler"), "{NO_COMPILER}: {stderr}");
        return Start::Stopped(code);
    }
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready");
    let url = ready["url"].as_str().unwrap().to_string();
    Start::Ready(Server { child, url }, ready)
}

/// The lines of the log that hold `part`.
fn lines_with(log: &Path, part: &str) -> usize {
    std::fs::read_to_string(log).unwrap().lines().filter(|line| line.contains(part)).count()
}

/// `ferrobase <args>`, which must pass; gives its stdout.
fn run(args: &[&str]) -> String {
    let output = ferrobase(args).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("has no Hermes compiler"), "{NO_COMPILER}: {stderr}");
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    String::from_utf8(output.stdout).unwrap()
}

/// The release fingerprint of the app's binary. The generated app has One as published, which the `ferrobase
/// fingerprint` command refuses (`ota_patch_missing`); the library function computes the same value with no patch
/// check, as `serve` does.
fn binary_fingerprint(app: &Path, platform: &str) -> String {
    let platform = platform.parse::<ferrobase_build::Platform>().unwrap();
    ferrobase_build::fingerprint(app, platform, ferrobase_build::BYTECODE_VERSION).unwrap().value
}

/// The iOS fingerprint of a release binary of `app` that links what the app's bundle uses, and that link set: a
/// plain JavaScript build gives the set, `ios/one-link-set.json` (what `one prebuild` writes) gives the binary's
/// value, and the file is deleted again, so that `serve` runs with no such file.
fn ios_binary(app: &Path, work: &Path) -> (String, Value) {
    let out = work.join("ios-link-set-build");
    run(&["build-native", "--app", text(app), "--platform", "ios", "--plain-js", "--out", text(&out)]);
    let native: Value = serde_json::from_slice(&std::fs::read(out.join("native.json")).unwrap()).unwrap();
    let set = native["iosLinkSet"].clone();
    assert!(set.is_object(), "{native}");
    std::fs::remove_dir_all(&out).unwrap();
    std::fs::create_dir_all(app.join("ios")).unwrap();
    std::fs::write(app.join("ios/one-link-set.json"), set.to_string()).unwrap();
    let fingerprint = binary_fingerprint(app, "ios");
    std::fs::remove_dir_all(app.join("ios")).unwrap();
    (fingerprint, set)
}

/// `ferrobase ota register` of `record` for `fingerprint` in the store of `data`.
fn register(data: &Path, work: &Path, fingerprint: &str, record: &Value) {
    let file = work.join(format!("record-{fingerprint}.json"));
    std::fs::write(&file, record.to_string()).unwrap();
    run(&["ota", "register", "--data", text(data), "--fingerprint", fingerprint, "--record", text(&file)]);
}

/// Registers the record of the iOS release binary of `app` (the bundle's own set) in `data`; gives its fingerprint.
fn register_ios(app: &Path, data: &Path, work: &Path) -> String {
    let (fingerprint, set) = ios_binary(app, work);
    register(data, work, &fingerprint, &set);
    fingerprint
}

/// An answer: the status and the body bytes.
struct Answer {
    status: u16,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {:?}", String::from_utf8_lossy(&self.body)))
    }
}

/// `GET path` on a new connection (`Connection: close`), to the end of the answer.
fn get(server: &Server, path: &str) -> Answer {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let status = line.split(' ').nth(1).unwrap_or_else(|| panic!("no status line: {line:?}")).parse().unwrap();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim_end().is_empty() {
            break;
        }
    }
    let mut body = Vec::new();
    reader.read_to_end(&mut body).unwrap();
    Answer { status, body }
}

fn line_path(channel: &str, platform: &str, fingerprint: &str) -> String {
    format!("/ota/v1/{channel}/hbc-99/{platform}/{fingerprint}")
}

/// The manifest of the line, which must be 200.
fn manifest(server: &Server, channel: &str, platform: &str, fingerprint: &str) -> Value {
    let answer = get(server, &format!("{}/manifest.json", line_path(channel, platform, fingerprint)));
    assert_eq!(answer.status, 200, "{platform} {fingerprint}: {:?}", String::from_utf8_lossy(&answer.body));
    answer.json()
}

/// The status of the manifest of the line.
fn manifest_status(server: &Server, channel: &str, platform: &str, fingerprint: &str) -> u16 {
    get(server, &format!("{}/manifest.json", line_path(channel, platform, fingerprint))).status
}

/// The entry of `platform` in the `updates` of the ready line.
fn update<'r>(ready: &'r Value, platform: &str) -> &'r Value {
    let entry = &ready["updates"][platform];
    assert!(entry.is_object(), "no update of {platform}: {ready}");
    entry
}

fn update_id(ready: &Value, platform: &str) -> String {
    update(ready, platform)["updateId"].as_str().unwrap().to_string()
}

fn fingerprint_of(ready: &Value, platform: &str) -> String {
    update(ready, platform)["fingerprint"].as_str().unwrap().to_string()
}

/// Base64url with no padding (RFC 4648 section 5), written here so that the test does not use the product's encoder.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
        }
    }
    out
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Writes `text` at the end of the app's `vite.config.ts` (an input of the fingerprint of both platforms).
fn append_to_vite_config(app: &Path, text: &str) {
    let path = app.join("vite.config.ts");
    let mut config = std::fs::read_to_string(&path).unwrap_or_default();
    config.push_str(text);
    std::fs::write(path, config).unwrap();
}

/// A `build-native --fingerprint` output of the app for `platform` in `out`; gives its `--json` result.
fn prebuilt(app: &Path, platform: &str, fingerprint: &str, out: &Path) -> Value {
    let stdout =
        run(&["build-native", "--app", text(app), "--platform", platform, "--fingerprint", fingerprint, "--out", text(out), "--json"]);
    serde_json::from_str(&stdout).unwrap()
}

#[test]
fn serve_starts_on_the_generated_app() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let log = work.path().join("log");
    let (server, ready) = start(&app, &work.path().join("data"), &[], &log).ready(&log);
    // Final review, S10: with no native flag and no line, the ready line has no `updates`, and `/ota/v1` is not
    // reserved (the web app's 404 for a file, its page for a route).
    assert!(ready.get("updates").is_none(), "{ready}");
    let answer = get(&server, &format!("{}/manifest.json", line_path("production", "ios", &"0".repeat(20))));
    assert_eq!(answer.status, 404);
    assert!(!String::from_utf8_lossy(&answer.body).contains("no_update"), "{:?}", String::from_utf8_lossy(&answer.body));
    let page = get(&server, "/ota/v1/settings");
    assert_eq!(page.status, 200);
    assert!(String::from_utf8_lossy(&page.body).contains("<html"), "{:?}", String::from_utf8_lossy(&page.body));
}

#[test]
fn the_ready_line_has_the_update_of_each_platform() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let data = work.path().join("data");
    let ios = register_ios(&app, &data, work.path());
    let log = work.path().join("log");
    let (server, ready) = start(&app, &data, &["--native", "ios", "--native", "android"], &log).ready(&log);
    let expected = [("ios", ios), ("android", binary_fingerprint(&app, "android"))];
    for (platform, fingerprint) in expected {
        assert_eq!(fingerprint_of(&ready, platform), fingerprint, "{platform}: {ready}");
        let id = update_id(&ready, platform);
        assert!(is_hex(&id, 32), "{platform}: {ready}");
        assert!(is_hex(update(&ready, platform)["bundleId"].as_str().unwrap(), 20), "{platform}: {ready}");
        assert_eq!(manifest(&server, "production", platform, &fingerprint)["id"], id, "{platform}");
    }
}

#[test]
fn the_files_of_the_manifest_have_their_hashes() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let data = work.path().join("data");
    let ios = register_ios(&app, &data, work.path());
    let log = work.path().join("log");
    let (server, _) = start(&app, &data, &["--native", "ios"], &log).ready(&log);
    let manifest = manifest(&server, "production", "ios", &ios);
    let mut assets: Vec<&Value> = manifest["assets"].as_array().unwrap().iter().collect();
    assets.push(&manifest["launchAsset"]);
    assert!(assets.len() > 1, "the app has assets: {manifest}");
    for asset in assets {
        let url = asset["url"].as_str().unwrap();
        let answer = get(&server, &format!("{}/{url}", line_path("production", "ios", &ios)));
        assert_eq!(answer.status, 200, "{url}");
        assert_eq!(asset["hash"], base64url(&Sha256::digest(&answer.body)), "{url}");
    }
    let launch = get(&server, &format!("{}/{}", line_path("production", "ios", &ios), manifest["launchAsset"]["url"].as_str().unwrap()));
    assert_eq!(u32::from_le_bytes(launch.body[8..12].try_into().unwrap()), 99, "the bytecode version of the launch file");
}

#[test]
fn a_second_start_runs_no_hermes_step() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let data = work.path().join("data");
    register_ios(&app, &data, work.path());
    let both = ["--native", "ios", "--native", "android"];
    let first_log = work.path().join("first");
    let (server, first) = start(&app, &data, &both, &first_log).ready(&first_log);
    drop(server);
    assert_eq!(lines_with(&first_log, "hermes_compile"), 2, "{}", std::fs::read_to_string(&first_log).unwrap());
    let second_log = work.path().join("second");
    let (_server, second) = start(&app, &data, &both, &second_log).ready(&second_log);
    let log = std::fs::read_to_string(&second_log).unwrap();
    assert_eq!(lines_with(&second_log, "hermes_compile"), 0, "{log}");
    assert_eq!(lines_with(&second_log, "bytecode reused"), 2, "{log}");
    assert_eq!(first["updates"], second["updates"]);
}

#[test]
fn a_start_after_a_rollback_keeps_the_rollback() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let data = work.path().join("data");
    let ios = register_ios(&app, &data, work.path());
    let log = work.path().join("log");
    let first = start(&app, &data, &["--native", "ios"], &log).ready(&log).1;
    let about = app.join("app/(info)/about.tsx");
    let source = std::fs::read_to_string(&about).unwrap();
    std::fs::write(&about, source.replace("MARKER_ABOUT_PAGE", "MARKER_ABOUT_PAGE_CHANGED")).unwrap();
    let second = start(&app, &data, &["--native", "ios"], &log).ready(&log).1;
    assert_eq!(fingerprint_of(&second, "ios"), ios, "a source change keeps the fingerprint");
    assert_ne!(update_id(&first, "ios"), update_id(&second, "ios"));
    run(&["ota", "rollback", "--data", text(&data), "--platform", "ios"]);
    let (server, third) = start(&app, &data, &["--native", "ios"], &log).ready(&log);
    assert_eq!(update_id(&third, "ios"), update_id(&first, "ios"), "{third}");
    assert_eq!(manifest(&server, "production", "ios", &ios)["id"], update_id(&first, "ios"));
}

/// Review of Task 15, item 2: a `serve` release for a new fingerprint sets no other line inactive. A binary of the old
/// fingerprint keeps its update until the operator retires its line (`ota retire`), and then gets 426.
#[test]
fn a_new_fingerprint_keeps_the_old_line_until_it_is_retired() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let data = work.path().join("data");
    let log = work.path().join("log");
    let old = fingerprint_of(&start(&app, &data, &["--native", "android"], &log).ready(&log).1, "android");
    append_to_vite_config(&app, "// another native setting\n");
    let (server, ready) = start(&app, &data, &["--native", "android"], &log).ready(&log);
    let new = fingerprint_of(&ready, "android");
    assert_ne!(old, new);
    assert_eq!(manifest_status(&server, "production", "android", &old), 200);
    assert_eq!(manifest_status(&server, "production", "android", &new), 200);
    run(&["ota", "retire", "--data", text(&data), "--platform", "android", "--fingerprint", &old]);
    assert_eq!(manifest_status(&server, "production", "android", &old), 426);
    assert_eq!(manifest_status(&server, "production", "android", &new), 200);
}

/// The ruling of 2026-12-10: a server that builds A, then B, then A again gives its own binary of A its update.
#[test]
fn a_return_to_an_old_fingerprint_gives_it_its_update() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let data = work.path().join("data");
    let both = ["--native", "ios", "--native", "android"];
    let log = work.path().join("log");
    register_ios(&app, &data, work.path());
    let a = start(&app, &data, &both, &log).ready(&log).1;
    let config = std::fs::read_to_string(app.join("vite.config.ts")).ok();
    append_to_vite_config(&app, "// another native setting\n");
    register_ios(&app, &data, work.path());
    let b = start(&app, &data, &both, &log).ready(&log).1;
    match &config {
        Some(config) => std::fs::write(app.join("vite.config.ts"), config).unwrap(),
        None => std::fs::remove_file(app.join("vite.config.ts")).unwrap(),
    }
    let (server, again) = start(&app, &data, &both, &log).ready(&log);
    for platform in ["ios", "android"] {
        let (fingerprint_a, fingerprint_b) = (fingerprint_of(&a, platform), fingerprint_of(&b, platform));
        assert_ne!(fingerprint_a, fingerprint_b, "{platform}");
        assert_eq!(fingerprint_of(&again, platform), fingerprint_a, "{platform}");
        assert_eq!(manifest(&server, "production", platform, &fingerprint_a)["id"], update_id(&a, platform), "{platform}");
        assert_eq!(update_id(&again, platform), update_id(&a, platform), "{platform}");
        // The serve release of B set A's line inactive no more (review of Task 15, item 2): B's line stays active too.
        assert_eq!(manifest(&server, "production", platform, &fingerprint_b)["id"], update_id(&b, platform), "{platform}");
    }
    assert_eq!(lines_with(&log, "active again"), 0, "{}", std::fs::read_to_string(&log).unwrap());
}

#[test]
fn a_prebuilt_directory_with_a_changed_file_stops_the_start() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let dir = work.path().join("android-bundle");
    prebuilt(&app, "android", &binary_fingerprint(&app, "android"), &dir);
    let mut bytes = std::fs::read(dir.join("bundle.hbc")).unwrap();
    bytes.push(0);
    std::fs::write(dir.join("bundle.hbc"), bytes).unwrap();
    let log = work.path().join("log");
    let Start::Stopped(code) = start(&app, &work.path().join("data"), &["--prebuilt-native", text(&dir)], &log) else {
        panic!("the start went on with a changed prebuilt directory")
    };
    assert_eq!(code, Some(1));
    let stderr = std::fs::read_to_string(&log).unwrap();
    assert!(stderr.contains("ota_bundle_invalid") && stderr.contains(text(&dir)) && stderr.contains("bundle.hbc"), "{stderr}");
}

#[test]
fn a_prebuilt_directory_is_released_and_nothing_is_built_for_its_platform() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let data = work.path().join("data");
    let ios = register_ios(&app, &data, work.path());
    let dir = work.path().join("ios-bundle");
    let built = prebuilt(&app, "ios", &ios, &dir);
    let log = work.path().join("log");
    let (server, ready) = start(&app, &data, &["--native", "ios", "--prebuilt-native", text(&dir)], &log).ready(&log);
    assert_eq!(lines_with(&log, "native_build"), 0, "{}", std::fs::read_to_string(&log).unwrap());
    assert_eq!(update_id(&ready, "ios"), built["updateId"].as_str().unwrap(), "{ready}");
    assert_eq!(fingerprint_of(&ready, "ios"), ios);
    assert_eq!(manifest(&server, "production", "ios", &ios)["id"], built["updateId"]);
}

/// Plan G85, ruling 11: with `serve --prebuilt <dir> --native android`, the native bundle that the start builds has the
/// build identity of `<dir>/build.json` (the one that server code gets), not one of the serve process, whose env has
/// no identity value.
#[test]
fn a_native_bundle_of_a_prebuilt_start_has_the_identity_of_build_json() {
    const COMMIT: &str = "3333333333333333333333333333333333333333";
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    std::fs::write(
        app.join("app/identity.tsx"),
        "import { build } from 'ferrobase:packages'\nexport default function Identity() {\n    return build.app.commit\n}\n",
    )
    .unwrap();
    let web = work.path().join("web");
    let output =
        ferrobase(&["build", "--app", text(&app), "--out", text(&web)]).env(ferrobase_build::BUILD_COMMIT_ENV, COMMIT).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let data = work.path().join("data");
    let log = work.path().join("log");
    let (server, _) = start(&app, &data, &["--prebuilt", text(&web), "--native", "android"], &log).ready(&log);
    let fingerprint = binary_fingerprint(&app, "android");
    let manifest = manifest(&server, "production", "android", &fingerprint);
    let launch = manifest["launchAsset"]["url"].as_str().unwrap();
    let answer = get(&server, &format!("{}/{launch}", line_path("production", "android", &fingerprint)));
    assert_eq!(answer.status, 200, "{launch}");
    assert!(answer.body.windows(COMMIT.len()).any(|window| window == COMMIT.as_bytes()), "the launch file has no commit {COMMIT}");
}

#[test]
fn two_prebuilt_directories_of_one_platform_stop_the_start() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let first = work.path().join("first");
    prebuilt(&app, "android", &binary_fingerprint(&app, "android"), &first);
    let second = work.path().join("second");
    common::copy_dir(&first, &second);
    let log = work.path().join("log");
    let more = ["--prebuilt-native", text(&first), "--prebuilt-native", text(&second)];
    let Start::Stopped(code) = start(&app, &work.path().join("data"), &more, &log) else {
        panic!("the start went on with two prebuilt directories of one platform")
    };
    assert_eq!(code, Some(1));
    let stderr = std::fs::read_to_string(&log).unwrap();
    assert!(stderr.contains(text(&first)) && stderr.contains(text(&second)) && stderr.contains("android"), "{stderr}");
}

#[test]
fn the_native_channel_flag_names_the_channel() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let data = work.path().join("data");
    let ios = register_ios(&app, &data, work.path());
    let log = work.path().join("log");
    let (server, ready) = start(&app, &data, &["--native", "ios", "--native-channel", "staging"], &log).ready(&log);
    assert_eq!(manifest(&server, "staging", "ios", &ios)["id"], update_id(&ready, "ios"));
    let answer = get(&server, &format!("{}/manifest.json", line_path("production", "ios", &ios)));
    assert_eq!(answer.status, 404);
    assert_eq!(answer.json()["error"], "no_update");
}

/// Task 20a: the server checks an iOS update against the record of its fingerprint, never against the app directory
/// (which has no `ios/one-link-set.json` here).
#[test]
fn a_server_with_no_link_set_file_still_refuses_by_the_record() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    std::fs::write(
        app.join("app/audio.tsx"),
        "import { One } from 'one'\nimport { Text } from 'react-native'\n\nexport default function Audio() {\n    return <Text>{typeof One.Audio}</Text>\n}\n",
    )
    .unwrap();
    let data = work.path().join("data");
    let (fingerprint, set) = ios_binary(&app, work.path());
    assert!(set["groups"].as_array().unwrap().contains(&Value::from("media")), "{set}");
    assert!(!app.join("ios").exists());
    register(&data, work.path(), &fingerprint, &serde_json::json!({"groups": ["maps"], "frameworks": []}));
    let log = work.path().join("log");
    let Start::Stopped(code) = start(&app, &data, &["--native", "ios"], &log) else {
        panic!("the start went on with an update that its binary does not link")
    };
    assert_eq!(code, Some(1));
    let stderr = std::fs::read_to_string(&log).unwrap();
    assert!(stderr.contains("ios_group_not_linked") && stderr.contains("media"), "{stderr}");
}

/// An iOS start whose fingerprint has no record stops (fail closed), and the message names `ferrobase ota register`.
#[test]
fn an_ios_start_with_no_record_stops() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let log = work.path().join("log");
    let Start::Stopped(code) = start(&app, &work.path().join("data"), &["--native", "ios"], &log) else {
        panic!("the start went on with no record of the iOS binary")
    };
    assert_eq!(code, Some(1));
    let stderr = std::fs::read_to_string(&log).unwrap();
    assert!(stderr.contains("ios_link_set_missing") && stderr.contains("ferrobase ota register"), "{stderr}");
}

/// Review of Task 15, item 2: when the app has an `ios/one-link-set.json` that is not the set of the bundle that
/// `serve` built, the stop names the binary's fingerprint (of the file) and the bundle's, and says to build the binary
/// or the bundle again; it does not tell the operator to register a record under the bundle's fingerprint, which no
/// binary has.
#[test]
fn an_ios_start_whose_link_set_file_is_not_the_bundles_names_both_fingerprints() {
    let work = ferrobase_testlog::private_tempdir();
    let app = app(work.path());
    let data = work.path().join("data");
    // The binary's record is registered, but the binary links another set than the app's code uses now.
    std::fs::create_dir_all(app.join("ios")).unwrap();
    std::fs::write(app.join("ios/one-link-set.json"), r#"{"groups":["wallet"],"frameworks":[]}"#).unwrap();
    let binary = binary_fingerprint(&app, "ios");
    register(&data, work.path(), &binary, &serde_json::json!({"groups": ["wallet"], "frameworks": []}));
    let log = work.path().join("log");
    let Start::Stopped(code) = start(&app, &data, &["--native", "ios"], &log) else {
        panic!("the start went on with no record of the bundle's fingerprint")
    };
    assert_eq!(code, Some(1));
    let stderr = std::fs::read_to_string(&log).unwrap();
    let error = stderr.lines().find(|line| line.contains("ios_link_set_missing")).unwrap_or_else(|| panic!("{stderr}"));
    let bundle = std::fs::read_to_string(data.join("native/ios/native.json")).unwrap();
    let bundle: Value = serde_json::from_str(&bundle).unwrap();
    let bundle_fingerprint = bundle["fingerprint"].as_str().unwrap();
    assert_ne!(bundle_fingerprint, binary);
    assert!(error.contains(&binary) && error.contains(bundle_fingerprint), "{error}");
    assert!(error.contains("ios/one-link-set.json"), "{error}");
    assert!(!error.contains("ferrobase ota register"), "{error}");
}
