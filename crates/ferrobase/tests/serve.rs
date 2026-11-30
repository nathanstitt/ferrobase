//! Starts the real binary on the example app and talks to it.
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
};

use ferrobase_sync::test_support::Client;
use serde_json::json;

const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");

struct Server {
    child: Child,
    url: String,
}

impl Server {
    fn port(&self) -> u16 {
        self.url.rsplit(':').next().unwrap().parse().unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A command with no Node on the PATH: the build inside the binary must not need it.
fn ferrobase(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.args(args).env_clear().env("PATH", "/usr/bin:/bin");
    command
}

fn start() -> (Server, tempfile::TempDir) {
    let data = tempfile::tempdir().unwrap();
    let mut child = ferrobase(&["serve", "--app", EXAMPLE, "--data", data.path().to_str().unwrap(), "--port", "0", "--insecure-dev-auth"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).expect(&line);
    assert_eq!(ready["event"], "ready");
    (Server { child, url: ready["url"].as_str().unwrap().to_string() }, data)
}

#[test]
fn serve_gives_the_spa_for_a_route_and_404_for_a_missing_file() {
    let (server, _data) = start();
    let index = ureq::get(&format!("{}/", server.url)).call().unwrap().into_string().unwrap();
    assert!(index.contains("<script type=\"module\""));
    let route = ureq::get(&format!("{}/some/route", server.url)).call().unwrap();
    assert_eq!(route.header("Cache-Control"), Some("no-store"));
    assert_eq!(route.into_string().unwrap(), index);
    let missing = ureq::get(&format!("{}/assets/nope.js", server.url)).call();
    assert!(matches!(missing, Err(ureq::Error::Status(404, _))));
}

#[test]
fn serve_refuses_to_start_without_the_insecure_flag() {
    let output = ferrobase(&["serve", "--app", EXAMPLE, "--data", "/tmp/unused", "--port", "0"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--insecure-dev-auth"));
}

#[test]
fn build_writes_index_html_and_assets() {
    let out = tempfile::tempdir().unwrap();
    let output = ferrobase(&["build", "--app", EXAMPLE, "--out", out.path().to_str().unwrap()]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(out.path().join("index.html").is_file());
    let assets: Vec<_> = std::fs::read_dir(out.path().join("assets")).unwrap().collect();
    assert!(!assets.is_empty());
}

#[test]
fn build_accepts_a_relative_app_path() {
    let out = tempfile::tempdir().unwrap();
    let output = ferrobase(&["build", "--app", "example", "--out", out.path().to_str().unwrap()])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(out.path().join("index.html").is_file());
}

fn fails_with(args: &[&str], needle: &str) {
    let output = ferrobase(args).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.lines().any(|l| l.starts_with("error: ") && l.contains(needle)), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn serve_names_a_missing_app_directory() {
    let data = tempfile::tempdir().unwrap();
    fails_with(&["serve", "--app", "/no/such/app", "--data", data.path().to_str().unwrap(), "--port", "0", "--insecure-dev-auth"], "/no/such/app");
}

#[test]
fn serve_names_the_collection_of_an_invalid_schema() {
    let app = tempfile::tempdir().unwrap();
    copy_dir(Path::new(EXAMPLE).join("app").as_path(), &app.path().join("app"));
    let package = app.path().join("packages/bad");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("schema.json"), r#"{"collections":{"Bad-Name":{"fields":{"id":"text"}}}}"#).unwrap();
    let data = tempfile::tempdir().unwrap();
    fails_with(&["serve", "--app", app.path().to_str().unwrap(), "--data", data.path().to_str().unwrap(), "--port", "0", "--insecure-dev-auth"], "Bad-Name");
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[tokio::test]
async fn a_write_through_the_websocket_runs_the_typescript_hook() {
    let (server, _data) = start();
    let mut alice = Client::connect(server.port(), "alice").await;

    let note = |id: &str, title: &str| json!([{"op": "insert", "collection": "notes", "row": {"id": id, "title": title, "private": false, "owner": "alice"}}]);

    let ok = alice.write("w1", note("n1", "  padded  ")).await;
    assert_eq!(ok["ok"], true, "{ok}");

    alice.send(json!({"t": "sub", "id": "s1", "collection": "notes", "where": null})).await;
    let snapshot = loop {
        let message = alice.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
    };
    assert_eq!(snapshot["rows"][0]["title"], "padded");

    let rejected = alice.write("w2", note("n2", "   ")).await;
    assert_eq!(rejected["ok"], false);
    assert_eq!(rejected["error"]["code"], "hook_rejected");
    assert_eq!(rejected["error"]["message"], "A note needs a title");
}
