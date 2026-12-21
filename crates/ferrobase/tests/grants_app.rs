//! The grants of the packages of the app (plan 4f, Task 5): a package of the app, and a Rust package, get what their
//! manifests ask, in `serve`; a package that asks for nothing gets `capability_missing` from `db.sql` and from `fetch`.
//! The grants are in `_packages.grants`, and `package list` shows what each package asks for.
//!
//! The fixture is `tests/fixtures/grants`: `demo` asks for `fetch: ['127.0.0.1']` and `sql`, `plain` asks for nothing.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Each `serve` binds port 0; the test's
//! site for `fetch` listens on `127.0.0.1:0`; `serve` gets `--fetch-allow-cidr 127.0.0.1/32`.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;

use common::{EXAMPLE, PUBLIC_URL, Server, copy_dir, ferrobase, ferrobase_test, start_app_with, start_command};
use serde_json::{Value, json};

/// The app of the fixture: its `packages/` and the dependencies of the example.
fn app() -> tempfile::TempDir {
    let app = tempfile::tempdir().unwrap();
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grants/packages"), &app.path().join("packages"));
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    app
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// `serve` of `app`, with the loopback address open to `fetch`.
fn serve(app: &Path, data: &Path) -> Server {
    start_app_with(app, data, &["--fetch-allow-cidr", "127.0.0.1/32"])
}

fn get_json(server: &Server, path: &str) -> Value {
    let response = ureq::get(&format!("{}{path}", server.url)).call().unwrap_or_else(|error| panic!("{path}: {error}"));
    serde_json::from_str(&response.into_string().unwrap()).unwrap()
}

/// The grants column of `package`, read after the server stopped.
fn stored_grants(data: &Path, package: &str) -> String {
    let db = ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    db.query_row("SELECT grants FROM _packages WHERE name = ?1", [package], |row| row.get(0)).unwrap()
}

/// A listener that answers each request with `ok`; `paths` has the path of each request that it took.
struct Site {
    port: u16,
    paths: std::sync::mpsc::Receiver<String>,
}

fn site() -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sent, paths) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut head = [0_u8; 1024];
            let count = stream.read(&mut head).unwrap_or(0);
            let text = String::from_utf8_lossy(&head[..count]).into_owned();
            let path = text.split_whitespace().nth(1).unwrap_or_default().to_string();
            let _ = sent.send(path);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    Site { port, paths }
}

/// GA1: a package of the app gets what its manifest asks, and the row of `_packages` says so. The twin asks for nothing.
#[test]
fn an_app_package_gets_what_its_manifest_asks() {
    let app = app();
    let data = private_dir();
    let server = serve(app.path(), data.path());
    assert_eq!(get_json(&server, "/api/demo/sql"), json!({ "n": 1 }));
    assert_eq!(get_json(&server, "/api/plain/sql"), json!({ "code": "capability_missing" }));
    drop(server);
    assert_eq!(stored_grants(data.path(), "demo"), r#"{"fetch":["127.0.0.1"],"sql":true,"listen":[]}"#);
    assert_eq!(stored_grants(data.path(), "plain"), r#"{"fetch":[],"sql":false,"listen":[]}"#);
}

/// GA2: `fetch` reaches only the hosts of the grant.
#[test]
fn an_app_fetch_reaches_only_its_hosts() {
    let app = app();
    let data = private_dir();
    let site = site();
    let server = serve(app.path(), data.path());
    let port = site.port;
    assert_eq!(get_json(&server, &format!("/api/demo/fetch?port={port}")), json!({ "status": 200 }));
    assert_eq!(get_json(&server, &format!("/api/plain/fetch?port={port}")), json!({ "code": "capability_missing" }));
    drop(server);
    let seen: Vec<String> = site.paths.try_iter().collect();
    assert_eq!(seen, ["/hello"], "the site saw the one request of demo, and none of plain");
}

/// GA3: a change of the manifest changes the grant at the next start.
#[test]
fn a_manifest_change_changes_the_app_grant() {
    let app = app();
    let data = private_dir();
    let server = serve(app.path(), data.path());
    assert_eq!(get_json(&server, "/api/plain/sql"), json!({ "code": "capability_missing" }));
    drop(server);

    let manifest = app.path().join("packages/plain/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let changed = text.replace("server: 'server/index.ts',", "server: 'server/index.ts',\n    capabilities: { sql: true },");
    assert_ne!(text, changed, "the manifest of the fixture changed");
    std::fs::write(&manifest, changed).unwrap();

    let server = serve(app.path(), data.path());
    assert_eq!(get_json(&server, "/api/plain/sql"), json!({ "n": 1 }));
    drop(server);
    assert_eq!(stored_grants(data.path(), "plain"), r#"{"fetch":[],"sql":true,"listen":[]}"#);
}

fn list(data: &Path) -> Vec<Value> {
    let output = ferrobase(&["package", "list", "--data", data.to_str().unwrap(), "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = value["packages"].as_array().unwrap().clone();
    assert!(!packages.is_empty(), "{value}");
    packages
}

fn row<'a>(packages: &'a [Value], name: &str) -> &'a Value {
    packages.iter().find(|package| package["name"] == name).unwrap_or_else(|| panic!("no row {name}: {packages:?}"))
}

/// GA4: `package list` has the capabilities of each row, with a server and with none, for a JS and a Rust package.
#[test]
fn package_list_shows_the_capabilities() {
    let app = app();
    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": ["fbtest"]}}"#).unwrap();
    let data = private_dir();
    let mut command = ferrobase_test(&[
        "serve",
        "--app",
        app.path().to_str().unwrap(),
        "--data",
        data.path().to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
    ]);
    command.env("FERROBASE_PKG_FBTEST_TOKEN", "t1").stderr(Stdio::null());
    let server = start_command(&mut command);
    let with_server = list(data.path());
    assert_eq!(row(&with_server, "demo")["stateSource"], "server", "the list came from the server");
    drop(server);
    let offline = list(data.path());
    assert_eq!(row(&offline, "demo")["stateSource"], "offline", "the list came from the file");

    for packages in [&with_server, &offline] {
        assert_eq!(row(packages, "demo")["capabilities"], json!({ "fetch": ["127.0.0.1"], "sql": true, "listen": [] }));
        assert_eq!(row(packages, "plain")["capabilities"], json!({ "fetch": [], "sql": false, "listen": [] }));
        assert_eq!(row(packages, "fbtest")["capabilities"], json!({ "fetch": [], "sql": false, "listen": ["greet", "secure"] }));
    }
}
