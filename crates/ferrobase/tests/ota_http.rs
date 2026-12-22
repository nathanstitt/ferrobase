//! The handler of `/ota/v1` (spec section 7): the real binary on the example app, a store filled with
//! `ferrobase ota publish`, and requests on a raw TCP socket (no client rewrites a path).
use crate::common;
use crate::ota_support;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use common::{EXAMPLE, Server, ferrobase, serve_command};
use ferrobase_build::{FileEntry, IosLinkSet};
use ota_support::{asset_path, hbc_bundle, write_manifest};
use serde_json::Value;
use sha2::{Digest, Sha256};

const FP: &str = "5e9a21c0075632d98638";
const OTHER_FP: &str = "0123456789abcdef0123";

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// `serve` of the example app on `data` with `--ota-allow-plain-js`; its log (`RUST_LOG=info,ota=debug`) goes to
/// `log`. Waits for the ready line.
fn start(data: &Path, log: &Path) -> Server {
    let mut child = serve_command(Path::new(EXAMPLE), data)
        .arg("--ota-allow-plain-js")
        .env("RUST_LOG", "info,ota=debug")
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(log).unwrap())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value =
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}; log: {}", std::fs::read_to_string(log).unwrap()));
    Server { child, url: ready["url"].as_str().unwrap().to_string() }
}

/// The lines of the server log that hold each of `parts`.
fn log_lines(log: &Path, parts: &[&str]) -> Vec<String> {
    std::fs::read_to_string(log).unwrap().lines().filter(|line| parts.iter().all(|part| line.contains(part))).map(String::from).collect()
}

/// `ferrobase ota <args>`, which must pass; gives its JSON.
fn ota(args: &[&str]) -> Value {
    let mut all = vec!["ota"];
    all.extend_from_slice(args);
    all.push("--json");
    let output: Output = ferrobase(&all).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

/// A bytecode bundle of version 99 with the text `label` in `<work>/<label>`.
fn bundle(work: &Path, label: &str, platform: &str, fingerprint: &str) -> PathBuf {
    let dir = work.join(label);
    std::fs::create_dir_all(&dir).unwrap();
    hbc_bundle(&dir, platform, Some(fingerprint), label, 99);
    dir
}

/// Publishes a new Android bundle with the text `label`; gives its update id.
fn publish(data: &Path, work: &Path, label: &str, fingerprint: &str) -> String {
    let dir = bundle(work, label, "android", fingerprint);
    ota(&["publish", "--data", text(data), "--bundle", text(&dir), "--allow-plain-js"])["updateId"].as_str().unwrap().to_string()
}

/// [`publish`] of a new Android line that keeps the other Android lines active: a new line of a publish sets them
/// inactive (review of Task 15, item 2), so the current update of each other line is published again by its id.
fn publish_beside(data: &Path, work: &Path, label: &str, fingerprint: &str) -> String {
    let id = publish(data, work, label, fingerprint);
    let index = ota(&["status", "--data", text(data)]);
    let lines = index["channels"]["production"]["android"].as_object().unwrap().clone();
    for (other, line) in lines.iter().filter(|(other, _)| *other != fingerprint) {
        let current = line["current"].as_str().unwrap();
        assert_eq!(ota(&["publish", "--data", text(data), "--id", current])["fingerprint"], other.as_str());
    }
    id
}

/// Writes the file `generation` of the store of `data` as `<number> <nonce>` (review of Task 15, item 1), with the
/// nonce of the index (sixteen zeros when the index does not read).
fn write_generation(data: &Path, number: u64) {
    let nonce = std::fs::read_to_string(data.join("ota/index.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|index| index["nonce"].as_str().map(String::from))
        .unwrap_or_else(|| "0".repeat(16));
    std::fs::write(data.join("ota/generation"), format!("{number} {nonce}\n")).unwrap();
}

/// An answer: the status, the headers (names in lower case) and the body bytes.
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {:?}", String::from_utf8_lossy(&self.body)))
    }
}

/// Sends `method path` with `headers` on a new connection (`Connection: close`) and reads the head.
fn send(server: &Server, method: &str, path: &str, headers: &[(&str, &str)]) -> (BufReader<TcpStream>, u16, Vec<(String, String)>) {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let status = line.split(' ').nth(1).unwrap_or_else(|| panic!("no status line: {line:?}")).parse().unwrap();
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        head.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
    (reader, status, head)
}

/// One request, to the end of the answer. The server sends `Content-Length` (no chunks) on each OTA answer.
fn request(server: &Server, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
    let (mut reader, status, headers) = send(server, method, path, headers);
    let mut body = Vec::new();
    reader.read_to_end(&mut body).unwrap();
    Answer { status, headers, body }
}

fn get(server: &Server, path: &str) -> Answer {
    request(server, "GET", path, &[])
}

fn manifest_path(platform: &str, fingerprint: &str) -> String {
    format!("/ota/v1/production/hbc-99/{platform}/{fingerprint}/manifest.json")
}

/// The `id` of the manifest of the Android line of `FP`.
fn manifest_id(server: &Server) -> String {
    let answer = get(server, &manifest_path("android", FP));
    assert_eq!(answer.status, 200, "{:?}", String::from_utf8_lossy(&answer.body));
    answer.json()["id"].as_str().unwrap().to_string()
}

#[test]
fn the_manifest_is_served_with_its_headers() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let id = publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    let answer = get(&server, &manifest_path("android", FP));
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body, std::fs::read(data.join("ota/updates").join(&id).join("manifest.json")).unwrap());
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("cache-control"), Some("no-cache"));
    let etag = format!("\"{id}\"");
    assert_eq!(answer.header("etag"), Some(etag.as_str()));
    assert_eq!(answer.header("content-length"), Some(answer.body.len().to_string().as_str()));
    let again = request(&server, "GET", &manifest_path("android", FP), &[("If-None-Match", &etag)]);
    assert_eq!(again.status, 304);
    assert!(again.body.is_empty());
}

#[test]
fn an_asset_is_served_with_its_headers() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let dir = bundle(work.path(), "a", "android", FP);
    ota(&["publish", "--data", text(&data), "--bundle", text(&dir), "--allow-plain-js"]);
    let server = start(&data, &work.path().join("log"));
    let manifest = get(&server, &manifest_path("android", FP)).json();
    let base = format!("/ota/v1/production/hbc-99/android/{FP}/");
    let files = [
        (manifest["launchAsset"]["url"].as_str().unwrap().to_string(), "bundle.hbc"),
        (manifest["assets"][0]["url"].as_str().unwrap().to_string(), asset_path("android")),
    ];
    for (url, file) in files {
        let bytes = std::fs::read(dir.join(file)).unwrap();
        for headers in [&[][..], &[("Range", "bytes=0-3")][..]] {
            let answer = request(&server, "GET", &format!("{base}{url}"), headers);
            assert_eq!(answer.status, 200, "{url} {headers:?}");
            assert_eq!(answer.body, bytes, "{url} {headers:?}: the whole file");
            assert_eq!(answer.header("content-type"), Some("application/octet-stream"));
            assert_eq!(answer.header("cache-control"), Some("public, max-age=31536000, immutable"));
            assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
            assert_eq!(answer.header("content-length"), Some(bytes.len().to_string().as_str()));
            let hash = url.strip_prefix("assets/").unwrap();
            assert_eq!(answer.header("etag"), Some(format!("\"{hash}\"").as_str()));
        }
    }
}

/// Final review, S6: before an asset is served, the stamp of its file (size, modification time, inode) is compared with
/// the stamp of its verification. A file that changed is hashed again: other bytes fail closed (503), the same bytes
/// (only a new time) are served.
#[test]
fn an_asset_file_that_changed_after_its_verification_is_not_served() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let id = publish(&data, work.path(), "a", FP);
    let log = work.path().join("log");
    let server = start(&data, &log);
    let manifest = get(&server, &manifest_path("android", FP)).json();
    let url = format!("/ota/v1/production/hbc-99/android/{FP}/{}", manifest["assets"][0]["url"].as_str().unwrap());
    let file = data.join("ota/updates").join(&id).join(asset_path("android"));
    let bytes = std::fs::read(&file).unwrap();
    assert_eq!(get(&server, &url).body, bytes);
    // The same bytes, written again: a new modification time.
    std::fs::write(&file, &bytes).unwrap();
    let answer = get(&server, &url);
    assert_eq!((answer.status, answer.body), (200, bytes.clone()));
    // Other bytes of the same size.
    let mut other = bytes.clone();
    other[0] ^= 0xff;
    std::fs::write(&file, &other).unwrap();
    refusal(&get(&server, &url), 503, "ota_unavailable");
    assert_eq!(request(&server, "HEAD", &url, &[]).status, 503);
    assert!(!log_lines(&log, &["ERROR", &id]).is_empty(), "{}", std::fs::read_to_string(&log).unwrap());
}

/// Final review, S6: a load that keeps a verified update of the last load checks the stamps of its files: a file
/// that changed with other bytes closes the line (503).
#[test]
fn a_load_does_not_keep_an_update_whose_file_changed() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let id = publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
    let file = data.join("ota/updates").join(&id).join("bundle.hbc");
    let mut bytes = std::fs::read(&file).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&file, &bytes).unwrap();
    // A change of a line of another channel: a new load, which keeps the verified updates of the last one.
    let other = bundle(work.path(), "o", "android", OTHER_FP);
    ota(&["publish", "--data", text(&data), "--bundle", text(&other), "--allow-plain-js", "--channel", "beta"]);
    refusal(&get(&server, &manifest_path("android", FP)), 503, "ota_unavailable");
    assert_eq!(get(&server, &format!("/ota/v1/beta/hbc-99/android/{OTHER_FP}/manifest.json")).status, 200);
}

#[test]
fn head_has_the_headers_and_no_body() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    let full = get(&server, &manifest_path("android", FP));
    let head = request(&server, "HEAD", &manifest_path("android", FP), &[]);
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(head.header("content-length"), Some(full.body.len().to_string().as_str()));
    assert_eq!(head.header("etag"), full.header("etag"));
    let refused = request(&server, "HEAD", &manifest_path("android", OTHER_FP), &[]);
    assert_eq!(refused.status, 426);
    assert!(refused.body.is_empty());
}

#[test]
fn another_method_is_405() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    for method in ["POST", "PUT", "DELETE", "OPTIONS"] {
        let answer = request(&server, method, &manifest_path("android", FP), &[("Content-Length", "0")]);
        assert_eq!(answer.status, 405, "{method}");
        assert_eq!(answer.header("allow"), Some("GET, HEAD"), "{method}");
    }
}

/// The JSON of a refusal: at most 1024 bytes, with `error` and `message`.
fn refusal(answer: &Answer, status: u16, code: &str) -> Value {
    assert_eq!(answer.status, status, "{:?}", String::from_utf8_lossy(&answer.body));
    assert!(answer.body.len() <= 1024, "{}", answer.body.len());
    assert_eq!(answer.header("content-type"), Some("application/json"));
    let value = answer.json();
    assert_eq!(value["error"], code);
    assert!(value["message"].as_str().is_some_and(|m| !m.is_empty()), "{value}");
    value
}

#[test]
fn each_refusal_has_its_status_and_body() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    publish_beside(&data, work.path(), "b", OTHER_FP);
    let server = start(&data, &work.path().join("log"));
    let no_update = refusal(&get(&server, "/ota/v1/staging/hbc-99/android/5e9a21c0075632d98638/manifest.json"), 404, "no_update");
    assert_eq!(no_update["message"], "This server has no app for this device.");
    refusal(&get(&server, &manifest_path("ios", FP)), 404, "no_update");
    let update_app = refusal(&get(&server, &manifest_path("android", "fedcba9876543210fedc")), 426, "update_app");
    assert_eq!(update_app["fingerprint"], "fedcba9876543210fedc");
    assert_eq!(update_app["bytecodeVersion"], 99);
    assert_eq!(
        update_app["message"],
        "This version of the app does not fit this server. Install the current version of the app. If the app is current, the server needs an upgrade."
    );
    let older = refusal(&get(&server, &format!("/ota/v1/production/hbc-98/android/{FP}/manifest.json")), 426, "update_app");
    assert_eq!(older["bytecodeVersion"], 98);
    ota(&["retire", "--data", text(&data), "--platform", "android", "--fingerprint", OTHER_FP]);
    refusal(&get(&server, &manifest_path("android", OTHER_FP)), 426, "update_app");
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
}

#[test]
fn a_path_part_that_does_not_match_is_400() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    let hash42 = "A".repeat(42);
    let paths = [
        format!("/ota/v1/Prod/hbc-99/android/{FP}/manifest.json"),
        format!("/ota/v1/production/hbc-123456/android/{FP}/manifest.json"),
        format!("/ota/v1/production/hbc-x/android/{FP}/manifest.json"),
        // Review of Task 14, item 8: no leading zero.
        format!("/ota/v1/production/hbc-099/android/{FP}/manifest.json"),
        format!("/ota/v1/production/hbc-00/android/{FP}/manifest.json"),
        format!("/ota/v1/production/hbc-99/windows/{FP}/manifest.json"),
        "/ota/v1/production/hbc-99/android/5e9a21c0075632d9863/manifest.json".to_string(),
        format!("/ota/v1/production/hbc-99/android/{FP}/assets/{hash42}"),
        format!("/ota/v1/production/hbc-99/android/{FP}"),
        format!("/ota/v1/production/hbc-99/android/{FP}/assets/{}/x", "A".repeat(43)),
        format!("/ota/v1/production/hbc-99/android/{FP}/other.json"),
        "/ota/v1".to_string(),
        "/ota/v1/".to_string(),
    ];
    for path in paths {
        refusal(&get(&server, &path), 400, "invalid_request");
    }
}

#[test]
fn hostile_paths_never_give_a_file() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    let long = "a".repeat(5000);
    let paths = [
        "/ota/v1/production/hbc-99/ios/../../index.json".to_string(),
        format!("/ota/v1/production/hbc-99/android/{FP}/assets/..%2f..%2findex.json"),
        format!("/ota/v1/production/hbc-99/android/{FP}/assets/%00"),
        format!("/ota/v1/production/hbc-99/android/{long}/manifest.json"),
        "/ota/v1/../ota/index.json".to_string(),
        format!("/ota/v1/production/hbc-99/android/{FP}/../../../../index.json"),
    ];
    for path in paths {
        let answer = get(&server, &path);
        assert!(matches!(answer.status, 400 | 404), "{path}: {}", answer.status);
        assert!(!String::from_utf8_lossy(&answer.body).contains("formatVersion"), "{path}");
    }
}

#[test]
fn an_asset_of_another_line_is_404() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    publish(&data, work.path(), "b", OTHER_FP);
    let server = start(&data, &work.path().join("log"));
    let other = get(&server, &manifest_path("android", OTHER_FP)).json();
    let url = other["launchAsset"]["url"].as_str().unwrap();
    assert_eq!(get(&server, &format!("/ota/v1/production/hbc-99/android/{OTHER_FP}/{url}")).status, 200);
    refusal(&get(&server, &format!("/ota/v1/production/hbc-99/android/{FP}/{url}")), 404, "no_update");
    refusal(&get(&server, &format!("/ota/v1/staging/hbc-99/android/{OTHER_FP}/{url}")), 404, "no_update");
}

#[test]
fn a_publish_beside_the_server_changes_the_next_manifest() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let first = publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    assert_eq!(manifest_id(&server), first);
    let second = publish(&data, work.path(), "b", FP);
    assert_eq!(manifest_id(&server), second);
}

#[test]
fn an_asset_of_the_release_before_is_still_served() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    let old = get(&server, &manifest_path("android", FP)).json();
    publish(&data, work.path(), "b", FP);
    assert_ne!(manifest_id(&server), old["id"].as_str().unwrap());
    let url = old["launchAsset"]["url"].as_str().unwrap();
    assert_eq!(get(&server, &format!("/ota/v1/production/hbc-99/android/{FP}/{url}")).status, 200);
}

/// Review of Task 14, item 1 (fail closed): after a newer generation whose load fails, the server never serves the old
/// map: each request below `/ota/v1` is 503 `ota_unavailable`, with one `ERROR` line for the generation. A good index
/// of a later generation is served again.
#[test]
fn an_index_that_does_not_parse_closes_every_line_and_logs_one_error() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let id = publish(&data, work.path(), "a", FP);
    let log = work.path().join("log");
    let server = start(&data, &log);
    let manifest = get(&server, &manifest_path("android", FP)).json();
    assert_eq!(manifest["id"], id.as_str());
    let launch = format!("/ota/v1/production/hbc-99/android/{FP}/{}", manifest["launchAsset"]["url"].as_str().unwrap());
    // A damaged index with a new generation, as a change that a hand edit broke.
    let good = std::fs::read(data.join("ota/index.json")).unwrap();
    std::fs::write(data.join("ota/index.json"), "{").unwrap();
    write_generation(&data, 99);
    for _ in 0..3 {
        refusal(&get(&server, &manifest_path("android", FP)), 503, "ota_unavailable");
        refusal(&get(&server, &launch), 503, "ota_unavailable");
    }
    let errors = log_lines(&log, &["ERROR"]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("ota_store_invalid"), "{errors:?}");
    // The index is good again, with a later generation.
    let mut index: Value = serde_json::from_slice(&good).unwrap();
    index["generation"] = 100.into();
    std::fs::write(data.join("ota/index.json"), serde_json::to_string_pretty(&index).unwrap()).unwrap();
    write_generation(&data, 100);
    assert_eq!(manifest_id(&server), id);
}

/// Review of Task 14, item 1: a retire beside a damaged release of another line is not fail-open. Item 2: the damaged
/// line alone offers no update (503, one `ERROR` line that names it), the other lines serve, a restart works, and the
/// damaged line can be retired.
#[test]
fn a_damaged_release_closes_only_its_line() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let other = publish_beside(&data, work.path(), "o", OTHER_FP);
    let log = work.path().join("log");
    let server = start(&data, &log);
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
    std::fs::remove_file(data.join("ota/updates").join(&other).join("native.json")).unwrap();
    ota(&["retire", "--data", text(&data), "--platform", "android", "--fingerprint", FP]);
    refusal(&get(&server, &manifest_path("android", FP)), 426, "update_app");
    refusal(&get(&server, &manifest_path("android", OTHER_FP)), 503, "ota_unavailable");
    let errors = log_lines(&log, &["ERROR"]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(OTHER_FP) && errors[0].contains(&other), "{errors:?}");
    drop(server);

    let log = work.path().join("log2");
    let server = start(&data, &log);
    refusal(&get(&server, &manifest_path("android", FP)), 426, "update_app");
    refusal(&get(&server, &manifest_path("android", OTHER_FP)), 503, "ota_unavailable");
    assert_eq!(log_lines(&log, &["ERROR", OTHER_FP]).len(), 1, "{}", std::fs::read_to_string(&log).unwrap());
    let status = ferrobase(&["ota", "status", "--data", text(&data)]).output().unwrap();
    assert!(String::from_utf8_lossy(&status.stdout).contains("damaged"), "{}", String::from_utf8_lossy(&status.stdout));
    ota(&["retire", "--data", text(&data), "--platform", "android", "--fingerprint", OTHER_FP]);
    refusal(&get(&server, &manifest_path("android", OTHER_FP)), 426, "update_app");
}

/// Final review, S4: an index put back from a backup can name an update that a sweep deleted. That release is damaged:
/// its line alone fails closed (503), the other line serves, `ota status` shows it, and a publish to the line replaces
/// it.
#[test]
fn a_release_whose_update_directory_is_missing_closes_its_line_until_a_publish() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let other = publish_beside(&data, work.path(), "o", OTHER_FP);
    std::fs::remove_dir_all(data.join("ota/updates").join(&other)).unwrap();
    let log = work.path().join("log");
    let server = start(&data, &log);
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
    refusal(&get(&server, &manifest_path("android", OTHER_FP)), 503, "ota_unavailable");
    let status = ferrobase(&["ota", "status", "--data", text(&data)]).output().unwrap();
    let out = String::from_utf8_lossy(&status.stdout);
    assert!(out.lines().any(|line| line.contains(OTHER_FP) && line.ends_with("damaged")), "{out}");
    assert!(String::from_utf8_lossy(&status.stderr).contains(&other), "{}", String::from_utf8_lossy(&status.stderr));
    let next = publish(&data, work.path(), "o2", OTHER_FP);
    let answer = get(&server, &manifest_path("android", OTHER_FP));
    assert_eq!(answer.status, 200, "{:?}", String::from_utf8_lossy(&answer.body));
    assert_eq!(answer.json()["id"], next);
    let line = &ota(&["status", "--data", text(&data)])["channels"]["production"]["android"][OTHER_FP];
    assert_eq!(line["releases"].as_array().unwrap().len(), 1, "the missing release is replaced: {line}");
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
}

/// Review of Task 14, item 2: an index that does not read does not stop `serve`: `/ota/v1` is 503, with an `ERROR`
/// line, and the web app and sync start.
#[test]
fn an_index_that_does_not_read_at_start_answers_503() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    std::fs::write(data.join("ota/index.json"), "{").unwrap();
    let log = work.path().join("log");
    let server = start(&data, &log);
    refusal(&get(&server, &manifest_path("android", FP)), 503, "ota_unavailable");
    assert_eq!(get(&server, "/").status, 200, "the web app is served");
    let errors = log_lines(&log, &["ERROR"]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("ota_store_invalid"), "{errors:?}");
}

/// Review of Task 14, item 2: a retired line serves only the retire directive, so its updates are not verified.
#[test]
fn a_retired_line_is_not_verified() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let other = publish_beside(&data, work.path(), "o", OTHER_FP);
    ota(&["retire", "--data", text(&data), "--platform", "android", "--fingerprint", OTHER_FP]);
    let launch = data.join("ota/updates").join(&other).join("bundle.hbc");
    let mut bytes = std::fs::read(&launch).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&launch, bytes).unwrap();
    let log = work.path().join("log");
    let server = start(&data, &log);
    refusal(&get(&server, &manifest_path("android", OTHER_FP)), 426, "update_app");
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
    assert!(log_lines(&log, &["ERROR"]).is_empty(), "{}", std::fs::read_to_string(&log).unwrap());
}

/// Review of Task 14, item 4: a generation that goes back (a backup of the store put back beside a running server) is
/// loaded, and the next change is seen.
#[test]
fn a_generation_that_goes_back_is_loaded() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let backup_index = std::fs::read(data.join("ota/index.json")).unwrap();
    let backup_generation = std::fs::read(data.join("ota/generation")).unwrap();
    for label in ["b", "c", "d"] {
        publish(&data, work.path(), label, FP);
    }
    let server = start(&data, &work.path().join("log"));
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
    std::fs::write(data.join("ota/index.json"), &backup_index).unwrap();
    std::fs::write(data.join("ota/generation"), &backup_generation).unwrap();
    ota(&["retire", "--data", text(&data), "--platform", "android", "--fingerprint", FP]);
    refusal(&get(&server, &manifest_path("android", FP)), 426, "update_app");
}

/// Review of Task 15, item 1 (probe P6): a backup of the store put back beside a running server, and then as many
/// changes as the server had seen: the counter comes back to the number that the server loaded, but each commit wrote
/// a new nonce, so the server loads the index again and serves the last change (the retire).
#[test]
fn a_generation_that_comes_back_to_the_loaded_number_is_loaded() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let backup_index = std::fs::read(data.join("ota/index.json")).unwrap();
    let backup_generation = std::fs::read(data.join("ota/generation")).unwrap();
    for label in ["b", "c", "d"] {
        publish(&data, work.path(), label, FP);
    }
    let server = start(&data, &work.path().join("log"));
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
    let loaded = generation_file(&data);
    std::fs::write(data.join("ota/index.json"), &backup_index).unwrap();
    std::fs::write(data.join("ota/generation"), &backup_generation).unwrap();
    publish(&data, work.path(), "e", FP);
    publish(&data, work.path(), "f", FP);
    ota(&["retire", "--data", text(&data), "--platform", "android", "--fingerprint", FP]);
    assert_eq!(generation_file(&data), loaded, "the counter came back to the number that the server loaded");
    refusal(&get(&server, &manifest_path("android", FP)), 426, "update_app");
}

/// Review of Task 15, item 2 (probe P7): a `--prebuilt-native` bundle of another fingerprint than the app's binary is
/// one `WARN` line that names both fingerprints, and its release at start sets no other line inactive: a binary of the
/// line that the operator published still gets its update.
#[test]
fn a_prebuilt_bundle_of_another_fingerprint_warns_and_retires_no_line() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let dir = bundle(work.path(), "stale", "android", OTHER_FP);
    let app_fingerprint =
        ferrobase_build::fingerprint(Path::new(EXAMPLE), ferrobase_build::Platform::Android, ferrobase_build::BYTECODE_VERSION)
            .unwrap()
            .value;
    assert_ne!(app_fingerprint, OTHER_FP);
    let log = work.path().join("log");
    let mut child = serve_command(Path::new(EXAMPLE), &data)
        .arg("--ota-allow-plain-js")
        .args(["--prebuilt-native", text(&dir)])
        .env("RUST_LOG", "info,ota=debug")
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    let server = Server { child, url: ready["url"].as_str().unwrap().to_string() };
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200, "the published line is still active");
    assert_eq!(get(&server, &manifest_path("android", OTHER_FP)).status, 200);
    let warned = log_lines(&log, &["WARN", OTHER_FP, &app_fingerprint]);
    assert_eq!(warned.len(), 1, "{}", std::fs::read_to_string(&log).unwrap());
}

/// Review of Task 14, item 6: an asset whose file is gone between the lookup and the open is 404, not 500.
#[test]
fn an_asset_whose_file_is_gone_is_404() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let id = publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    let manifest = get(&server, &manifest_path("android", FP)).json();
    std::fs::remove_file(data.join("ota/updates").join(&id).join("bundle.hbc")).unwrap();
    let url = manifest["launchAsset"]["url"].as_str().unwrap();
    refusal(&get(&server, &format!("/ota/v1/production/hbc-99/android/{FP}/{url}")), 404, "no_update");
}

/// Review of Task 14, item 8: `If-None-Match` is checked in each header line and each value of a list.
#[test]
fn if_none_match_checks_every_value() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let id = publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    let etag = format!("\"{id}\"");
    let path = manifest_path("android", FP);
    assert_eq!(request(&server, "GET", &path, &[("If-None-Match", "\"x\""), ("If-None-Match", &etag)]).status, 304);
    assert_eq!(request(&server, "GET", &path, &[("If-None-Match", &format!("\"x\", {etag}"))]).status, 304);
    assert_eq!(request(&server, "GET", &path, &[("If-None-Match", "\"x\""), ("If-None-Match", "\"y\"")]).status, 200);
}

/// The ruling of Task 14: the server reads the index only after the generation changes, never for each request.
#[test]
fn the_index_is_read_again_only_after_a_change() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let log = work.path().join("log");
    let server = start(&data, &log);
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
    // A hand edit that the server would see: the line becomes inactive. The generation stays.
    let path = data.join("ota/index.json");
    let index = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, index.replace("\"active\": true", "\"active\": false")).unwrap();
    for _ in 0..3 {
        assert_eq!(get(&server, &manifest_path("android", FP)).status, 200, "the index is not read again");
    }
    // Damaged files that a load would read: no request reads them.
    let generation = generation_file(&data);
    assert!(log_lines(&log, &["ERROR"]).is_empty());
    write_generation(&data, generation + 1);
    refusal(&get(&server, &manifest_path("android", FP)), 426, "update_app");
}

/// The index of `data` with its own `generation` set to `generation`, and its line made active or not (a hand edit).
fn edit_index(data: &Path, generation: u64, active: bool) {
    let path = data.join("ota/index.json");
    let mut index: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    index["generation"] = generation.into();
    index["channels"]["production"]["android"][FP]["active"] = active.into();
    std::fs::write(&path, serde_json::to_string_pretty(&index).unwrap()).unwrap();
}

fn generation_file(data: &Path) -> u64 {
    let text = std::fs::read_to_string(data.join("ota/generation")).unwrap();
    text.trim_end().split(' ').next().unwrap().parse().unwrap_or_else(|e| panic!("{e}: {text:?}"))
}

/// Review of Task 14 (the reconcile): a server start writes the file `generation` again when the index's own
/// generation is newer (a change that stopped between its two renames).
#[test]
fn a_server_start_reconciles_a_stale_generation_file() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let generation = generation_file(&data);
    write_generation(&data, generation - 1);
    let _server = start(&data, &work.path().join("log"));
    assert_eq!(generation_file(&data), generation);
}

/// Review of Task 14 (the reconcile): the window that is left. A change that stopped between its two renames is not
/// seen by a running server; the next `ota` command reconciles the file, and the server then loads the index.
#[test]
fn a_running_server_sees_a_stopped_change_after_the_next_command() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    let generation = generation_file(&data);
    edit_index(&data, generation + 1, false);
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200, "the window: the file is not written yet");
    // `ota status` reads only (final review, S3); a command that changes the store reconciles, also when it fails.
    ota(&["status", "--data", text(&data)]);
    assert_eq!(generation_file(&data), generation);
    rollback_that_fails(&data);
    assert_eq!(generation_file(&data), generation + 1);
    refusal(&get(&server, &manifest_path("android", FP)), 426, "update_app");
}

/// Review of Task 14 (the reconcile): the server keeps the index's own generation of what it loaded, and loads again
/// only for a generation file of another value (review of Task 14, item 4: in either direction). A file equal to the
/// loaded index's generation does not load it again.
#[test]
fn a_generation_file_equal_to_the_loaded_index_loads_nothing() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let server = start(&data, &work.path().join("log"));
    let generation = generation_file(&data);
    // The index of two changes; the file of the first one only.
    edit_index(&data, generation + 2, false);
    write_generation(&data, generation + 1);
    refusal(&get(&server, &manifest_path("android", FP)), 426, "update_app");
    // The late file of the loaded index, and a hand edit that keeps its generation and nonce: no load.
    edit_index(&data, generation + 2, true);
    write_generation(&data, generation + 2);
    refusal(&get(&server, &manifest_path("android", FP)), 426, "update_app");
    // A newer file: the server loads the index.
    write_generation(&data, generation + 3);
    assert_eq!(get(&server, &manifest_path("android", FP)).status, 200);
}

/// Review of Task 16, item 3 (P14): the operator puts back only `index.json` from a backup (an older generation). The
/// next command writes the file `generation` with the index's own pair, and the running server then serves the index
/// that is on the disk.
#[test]
fn an_index_put_back_from_a_backup_is_served_after_the_next_command() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let a = publish(&data, work.path(), "a", FP);
    let backup = std::fs::read(data.join("ota/index.json")).unwrap();
    let b = publish(&data, work.path(), "b", FP);
    let server = start(&data, &work.path().join("log"));
    assert_eq!(manifest_id(&server), b);
    std::fs::write(data.join("ota/index.json"), &backup).unwrap();
    rollback_that_fails(&data);
    assert_eq!(manifest_id(&server), a);
}

/// `ota rollback` of the Android line of `FP`, which has no earlier release: it fails, after its reconcile of the file
/// `generation`.
fn rollback_that_fails(data: &Path) {
    let output = ferrobase(&["ota", "rollback", "--data", text(data), "--platform", "android", "--fingerprint", FP]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn a_channel_with_no_line_answers_404() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    // A store with a line reserves `/ota/v1` (final review, S10); a retire does not change that while the server runs.
    let dir = bundle(work.path(), "a", "android", FP);
    ota(&["publish", "--data", text(&data), "--bundle", text(&dir), "--allow-plain-js"]);
    let server = start(&data, &work.path().join("log"));
    ota(&["retire", "--data", text(&data), "--platform", "android", "--fingerprint", FP]);
    refusal(&get(&server, &manifest_path("android", OTHER_FP)), 426, "update_app");
    refusal(&get(&server, &format!("/ota/v1/beta/hbc-99/android/{FP}/manifest.json")), 404, "no_update");
    refusal(&get(&server, &format!("/ota/v1/production/hbc-99/android/{FP}/assets/{}", "A".repeat(43))), 404, "no_update");
}

/// Final review, S10: with no native flag and no line in the store, `serve` does not reserve `/ota/v1`: a web route
/// below it gets the page of the web app, as before part 5c, and the server makes no store.
#[test]
fn with_no_native_flag_and_no_line_ota_v1_is_a_web_route() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let server = start(&data, &work.path().join("log"));
    assert!(!data.join("ota").exists(), "the server makes no store");
    let page = request(&server, "GET", "/ota/v1/settings", &[("Accept", "text/html")]);
    assert_eq!(page.status, 200);
    assert!(page.header("content-type").is_some_and(|value| value.starts_with("text/html")), "{:?}", page.headers);
    let manifest = get(&server, &manifest_path("android", FP));
    assert_eq!(manifest.status, 404);
    assert!(!String::from_utf8_lossy(&manifest.body).contains("no_update"), "the web app's 404, not the OTA refusal");
}

#[test]
fn each_request_is_a_debug_line() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let log = work.path().join("log");
    let server = start(&data, &log);
    let path = manifest_path("android", FP);
    let answer = get(&server, &path);
    // Review of Task 14, item 6: the field is the length of the answer body (`Content-Length`), not a count of bytes sent.
    // The text log quotes and escapes each text field (part 3a, `log_format.rs`), so the path is quoted.
    let field = format!("path=\"{path}\"");
    let lines = log_lines(&log, &["DEBUG", &field, "status=200", &format!("length={}", answer.body.len())]);
    assert_eq!(lines.len(), 1, "{:?}", std::fs::read_to_string(&log).unwrap());
    request(&server, "HEAD", &path, &[]);
    assert_eq!(log_lines(&log, &["DEBUG", &field, "status=200", "length=0"]).len(), 1);
}

#[test]
fn the_426_log_is_bounded() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    publish(&data, work.path(), "a", FP);
    let log = work.path().join("log");
    let server = start(&data, &log);
    let fingerprints: Vec<String> = (0..300).map(|n| format!("{n:020x}")).collect();
    for fingerprint in &fingerprints {
        assert_eq!(get(&server, &manifest_path("android", fingerprint)).status, 426);
    }
    // The same pair again is not logged again.
    assert_eq!(get(&server, &manifest_path("android", &fingerprints[0])).status, 426);
    let warned = log_lines(&log, &["WARN", "update_app"]);
    assert_eq!(warned.len(), 256, "{}", warned.len());
    assert_eq!(log_lines(&log, &["WARN", "more refused fingerprints are not logged"]).len(), 1);
}

#[test]
fn a_download_ends_after_its_update_is_swept() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    // An update with one asset of 8 MiB.
    let dir = bundle(work.path(), "big", "android", FP);
    let big: Vec<u8> = (0..8 * 1024 * 1024).map(|i: u32| (i % 251) as u8).collect();
    std::fs::create_dir_all(dir.join("raw")).unwrap();
    std::fs::write(dir.join("raw/big.bin"), &big).unwrap();
    let mut native: ferrobase_build::NativeManifest = serde_json::from_slice(&std::fs::read(dir.join("native.json")).unwrap()).unwrap();
    let sha: String = Sha256::digest(&big).iter().map(|b| format!("{b:02x}")).collect();
    native.files.insert("raw/big.bin".into(), FileEntry { bytes: big.len() as u64, sha256: sha.clone() });
    write_manifest(&dir, &native);
    let first =
        ota(&["publish", "--data", text(&data), "--bundle", text(&dir), "--allow-plain-js"])["updateId"].as_str().unwrap().to_string();
    let server = start(&data, &work.path().join("log"));
    let hash = ferrobase_build::asset_hash(&sha).unwrap();
    let (mut reader, status, head) = send(&server, "GET", &format!("/ota/v1/production/hbc-99/android/{FP}/assets/{hash}"), &[]);
    assert_eq!(status, 200);
    assert!(head.contains(&("content-length".to_string(), big.len().to_string())), "{head:?}");
    let mut start_of_body = vec![0u8; 4096];
    reader.read_exact(&mut start_of_body).unwrap();
    for n in 0..10 {
        publish(&data, work.path(), &format!("more{n}"), FP);
    }
    assert!(!data.join("ota/updates").join(&first).exists(), "the update of the download is swept");
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    start_of_body.extend(rest);
    assert_eq!(start_of_body.len(), big.len());
    assert_eq!(Sha256::digest(&start_of_body).as_slice(), Sha256::digest(&big).as_slice());
}

#[test]
fn a_change_of_the_same_size_is_seen() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let x = publish(&data, work.path(), "x", FP);
    let y = publish(&data, work.path(), "y", FP);
    let size_after_y = std::fs::metadata(data.join("ota/index.json")).unwrap().len();
    let server = start(&data, &work.path().join("log"));
    assert_eq!(manifest_id(&server), y);
    ota(&["rollback", "--data", text(&data), "--platform", "android"]);
    assert_eq!(manifest_id(&server), x);
    ota(&["publish", "--data", text(&data), "--id", &y]);
    assert_eq!(std::fs::metadata(data.join("ota/index.json")).unwrap().len(), size_after_y, "the same size");
    assert_eq!(manifest_id(&server), y);
}

/// Review of Task 14, item 2 (this test said "stops the start" before): an update that does not verify closes its own
/// line at the start, with an `ERROR` line; the other lines serve.
#[test]
fn an_update_that_does_not_verify_closes_its_line_at_start() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let id = publish(&data, work.path(), "a", FP);
    publish_beside(&data, work.path(), "o", OTHER_FP);
    let launch = data.join("ota/updates").join(&id).join("bundle.hbc");
    let mut bytes = std::fs::read(&launch).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&launch, bytes).unwrap();
    let log = work.path().join("log");
    let server = start(&data, &log);
    refusal(&get(&server, &manifest_path("android", FP)), 503, "ota_unavailable");
    assert_eq!(get(&server, &manifest_path("android", OTHER_FP)).status, 200);
    let errors = log_lines(&log, &["ERROR"]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("ota_store_invalid") && errors[0].contains(FP), "{errors:?}");
}

/// Review of Task 14, item 2 (the start): `serve --prebuilt-native` beside a damaged release of another line does not
/// stop the start: the release is not made (one `ERROR` line), and the other lines serve as the store has them.
#[test]
fn a_release_at_start_beside_a_damaged_store_does_not_stop_the_start() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let a = publish(&data, work.path(), "a", FP);
    let other = publish_beside(&data, work.path(), "o", OTHER_FP);
    std::fs::remove_file(data.join("ota/updates").join(&other).join("native.json")).unwrap();
    let dir = bundle(work.path(), "b", "android", FP);
    let log = work.path().join("log");
    let mut child = serve_command(Path::new(EXAMPLE), &data)
        .args(["--ota-allow-plain-js", "--prebuilt-native", text(&dir)])
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value =
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}; {}", std::fs::read_to_string(&log).unwrap()));
    let server = Server { child, url: ready["url"].as_str().unwrap().to_string() };
    assert_eq!(ready["updates"], serde_json::json!({}), "{ready}");
    assert_eq!(manifest_id(&server), a, "the release was not made");
    refusal(&get(&server, &manifest_path("android", OTHER_FP)), 503, "ota_unavailable");
    assert!(!log_lines(&log, &["ERROR", "ota_store_invalid", text(&dir)]).is_empty(), "{}", std::fs::read_to_string(&log).unwrap());
}

/// An iOS update is served only when the binary's record of its fingerprint holds each group that it uses: at the
/// start, and at a reload. Review of Task 14, items 2 and 3: a record that no longer holds a group closes the line
/// (fail closed), and does not stop a restart.
#[test]
fn an_ios_update_is_served_only_with_its_record() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let record = work.path().join("record.json");
    std::fs::write(&record, r#"{"groups": ["maps"], "frameworks": []}"#).unwrap();
    ota(&["register", "--data", text(&data), "--fingerprint", FP, "--record", text(&record)]);
    let dir = bundle(work.path(), "ios", "ios", FP);
    let mut native: ferrobase_build::NativeManifest = serde_json::from_slice(&std::fs::read(dir.join("native.json")).unwrap()).unwrap();
    native.ios_link_set = Some(IosLinkSet::new(["maps".to_string()], Vec::new()));
    write_manifest(&dir, &native);
    ota(&["publish", "--data", text(&data), "--bundle", text(&dir), "--allow-plain-js"]);
    let log = work.path().join("log");
    let server = start(&data, &log);
    assert_eq!(get(&server, &manifest_path("ios", FP)).status, 200);
    // `register --replace` with a record that the live release does not fit is refused (item 3).
    let narrow = work.path().join("narrow.json");
    std::fs::write(&narrow, r#"{"groups": [], "frameworks": []}"#).unwrap();
    let output =
        ferrobase(&["ota", "register", "--replace", "--data", text(&data), "--fingerprint", FP, "--record", text(&narrow), "--json"])
            .output()
            .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error["error"]["code"], "ota_record_conflict", "{error}");
    assert_eq!(get(&server, &manifest_path("ios", FP)).status, 200);
    // A record that no longer holds the group (a hand edit), and a new generation: the line is closed.
    std::fs::write(data.join(format!("ota/binaries/ios/{FP}.json")), "{\"groups\": [], \"frameworks\": []}\n").unwrap();
    write_generation(&data, generation_file(&data) + 1);
    refusal(&get(&server, &manifest_path("ios", FP)), 503, "ota_unavailable");
    let errors = log_lines(&log, &["ERROR"]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("ios_group_not_linked"), "{errors:?}");
    drop(server);
    let log = work.path().join("log2");
    let server = start(&data, &log);
    refusal(&get(&server, &manifest_path("ios", FP)), 503, "ota_unavailable");
    assert_eq!(log_lines(&log, &["ERROR", "ios_group_not_linked"]).len(), 1, "{}", std::fs::read_to_string(&log).unwrap());
}

#[test]
fn a_plain_javascript_update_needs_the_flag() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let dir = work.path().join("plain");
    std::fs::create_dir_all(&dir).unwrap();
    ota_support::plain_bundle(&dir, "android", Some(FP), "plain");
    ota(&["publish", "--data", text(&data), "--bundle", text(&dir), "--allow-plain-js"]);
    let server = start(&data, &work.path().join("log"));
    // Plain JavaScript has no bytecode version: it fits each `<n>`.
    assert_eq!(get(&server, &format!("/ota/v1/production/hbc-98/android/{FP}/manifest.json")).status, 200);
    drop(server);
    // Without the flag the line is closed (review of Task 14, item 2: the start goes on).
    let log = work.path().join("log2");
    let mut child =
        serve_command(Path::new(EXAMPLE), &data).stdout(Stdio::piped()).stderr(std::fs::File::create(&log).unwrap()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    let server = Server { child, url: ready["url"].as_str().unwrap().to_string() };
    refusal(&get(&server, &format!("/ota/v1/production/hbc-98/android/{FP}/manifest.json")), 503, "ota_unavailable");
    assert_eq!(log_lines(&log, &["ERROR", "plain_js_refused"]).len(), 1, "{}", std::fs::read_to_string(&log).unwrap());
}
