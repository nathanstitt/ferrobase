//! The static file handler of `ferrobase serve`, for a prebuilt directory and for a build at start:
//! headers, conditional requests, the fallback, paths that try to leave the directory, and a directory
//! that the server refuses.
use crate::common;
use crate::server_code::package_server;

use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
};

use common::{EXAMPLE, Server, connect_as, copy_dir, example_copy, exit_output, ferrobase, serve_command, start_app};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const WASM: &[u8] = b"\0asm\x01\0\0\0";

/// The public files of the fixture and the content type that each must get.
const PUBLIC: &[(&str, &[u8], &str)] = &[
    ("logo.png", PNG, "image/png"),
    ("mark.svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", "image/svg+xml; charset=utf-8"),
    ("font.woff2", b"wOF2....", "font/woff2"),
    ("mod.wasm", WASM, "application/wasm"),
    ("favicon.ico", b"\0\0\x01\0", "image/x-icon"),
    ("robots.txt", b"User-agent: *\n", "text/plain; charset=utf-8"),
    ("data.json", b"{}", "application/json; charset=utf-8"),
    ("clip.mp4", b"\0\0\0\x18ftypmp42", "video/mp4"),
    ("blob.unknown", b"abc", "application/octet-stream"),
    ("embed.js", b"globalThis.embedded = true\n", "text/javascript; charset=utf-8"),
];

/// The server code of the prebuilt app: its marker must never reach a client.
const SERVER_CODE: &str = "export const marker = 'MARKER_SERVER_ONLY'\n";

/// The prebuilt directory of the example with the public files, made once for each test process by `ferrobase build`, in
/// a private directory of that process: a test runner that starts one process for each test (nextest) runs these builds
/// at the same time.
fn prebuilt() -> &'static Path {
    static DIR: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &DIR.get_or_init(|| {
        let app = example_copy();
        // The example has a `public/` of its own (its favicon): the fixture's files go into it, and replace a file of
        // the same name.
        let public = app.path().join("public");
        std::fs::create_dir_all(&public).unwrap();
        for (name, bytes, _) in PUBLIC {
            std::fs::write(public.join(name), bytes).unwrap();
        }
        // The package `notes` of the example has `server/` with the generated type files of `ferrobase types`.
        assert!(app.path().join("packages/notes/server").is_dir());
        std::fs::write(app.path().join("packages/notes/server/index.ts"), SERVER_CODE).unwrap();
        let root = ferrobase_testlog::private_tempdir();
        let out = root.path().join("prebuilt");
        let output = ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", out.to_str().unwrap()]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        (root, out)
    })
    .1
}

/// A private copy of the prebuilt directory, for a test that changes it.
fn prebuilt_copy() -> tempfile::TempDir {
    let copy = ferrobase_testlog::private_tempdir();
    copy_dir(prebuilt(), copy.path());
    copy
}

struct Started {
    server: Server,
    ready: serde_json::Value,
    data: tempfile::TempDir,
}

fn serve_prebuilt_command(app: &Path, dir: &Path, data: &Path) -> std::process::Command {
    let mut command = serve_command(app, data);
    command.args(["--prebuilt", dir.to_str().unwrap()]);
    command
}

fn start_prebuilt_with(app: &Path, dir: &Path) -> Started {
    let data = ferrobase_testlog::private_tempdir();
    let mut child = serve_prebuilt_command(app, dir, data.path()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| {
        let mut stderr = String::new();
        child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
        panic!("no ready line: {line:?}; stderr: {stderr}")
    });
    let url = ready["url"].as_str().unwrap().to_string();
    Started { server: Server { child, url }, ready, data }
}

fn start_prebuilt(dir: &Path) -> Started {
    start_prebuilt_with(Path::new(EXAMPLE), dir)
}

pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A raw HTTP request, because a client library cleans up `..` before it sends the path.
pub(crate) fn request(server: &Server, method: &str, path: &str, headers: &[(&str, &str)]) -> Reply {
    request_with_body(server, method, path, headers, b"")
}

/// [`request`] with a body; a body that is not empty gets its `Content-Length`.
pub(crate) fn request_with_body(server: &Server, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Reply {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    let mut text = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        text.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    text.push_str("\r\n");
    let mut bytes = text.into_bytes();
    bytes.extend_from_slice(body);
    stream.write_all(&bytes).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("a response head");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers = lines.filter_map(|l| l.split_once(": ")).map(|(n, v)| (n.to_ascii_lowercase(), v.to_string())).collect();
    Reply { status, headers, body: raw[split + 4..].to_vec() }
}

pub(crate) fn get(server: &Server, path: &str) -> Reply {
    request(server, "GET", path, &[])
}

pub(crate) fn navigate(server: &Server, path: &str) -> Reply {
    request(server, "GET", path, &[("Accept", "text/html,application/xhtml+xml,*/*;q=0.8")])
}

pub(crate) fn manifest_of(dir: &Path) -> ferrobase_build::BuildManifest {
    ferrobase_build::read_manifest(dir).unwrap()
}

fn hashed_script(dir: &Path) -> String {
    let manifest = manifest_of(dir);
    manifest.entry.clone()
}

#[test]
fn the_server_bundle_and_its_map_are_never_served() {
    let dir = prebuilt();
    let manifest = manifest_of(dir);
    for name in ["server/notes.js", "server/notes.js.map"] {
        assert!(dir.join(name).is_file(), "{name} is not in the prebuilt directory");
        assert!(manifest.server.files.contains_key(name) && !manifest.files.contains_key(name), "{name}");
    }
    assert!(std::fs::read_to_string(dir.join("server/notes.js")).unwrap().contains("MARKER_SERVER_ONLY"));
    let started = start_prebuilt(dir);
    for send in [get, navigate] {
        let unknown = send(&started.server, "/no/such/file.js");
        assert_eq!(unknown.status, 404);
        for path in ["/server/notes.js", "/server/notes.js.map", "/Server/notes.js", "/server%2Fnotes.js", "/server/", "/server"] {
            let reply = send(&started.server, path);
            assert!(!reply.text().contains("MARKER_SERVER_ONLY"), "{path}");
            if path.ends_with(".js") || path.ends_with(".map") {
                assert_eq!((reply.status, &reply.body), (unknown.status, &unknown.body), "{path}");
            }
        }
    }
}

#[test]
fn prebuilt_serves_with_a_web_source_that_does_not_build() {
    let app = example_copy();
    std::fs::write(app.path().join("app/index.tsx"), "this is not { valid typescript").unwrap();
    let started = start_prebuilt_with(app.path(), prebuilt());
    assert_eq!(navigate(&started.server, "/").status, 200);
}

#[test]
fn the_ready_line_has_the_build_id() {
    let started = start_prebuilt(prebuilt());
    assert_eq!(started.ready["buildId"], manifest_of(prebuilt()).build_id);
}

/// B4, the server half (4c plan, Task 9): each HTML answer has `<meta name="ferrobase-build" content="<client build
/// id>">` in its head, and the policy still holds the hash of each inline script of the answer (the tag is no script). The
/// etag and the length are those of the bytes that the client gets.
#[test]
fn each_html_answer_names_the_build() {
    use sha2::{Digest, Sha256};
    let manifest = manifest_of(prebuilt());
    assert_eq!(manifest.client_build_id.len(), 64, "the client build id is a SHA-256: {:?}", manifest.client_build_id);
    assert_ne!(manifest.client_build_id, manifest.build_id, "the client id has no server part");
    let tag = format!("<meta name=\"ferrobase-build\" content=\"{}\">", manifest.client_build_id);
    let started = start_prebuilt(prebuilt());
    for reply in [get(&started.server, "/"), get(&started.server, "/index.html"), navigate(&started.server, "/notes/some/page")] {
        assert_eq!(reply.status, 200);
        let html = reply.text();
        assert_eq!(html.matches(&tag).count(), 1, "one tag in {html}");
        assert!(html.find(&tag) < html.find("</head>"), "the tag is in the head: {html}");
        let policy = reply.header("content-security-policy").expect("a policy").to_string();
        let scripts = inline_scripts(&html);
        assert!(!scripts.is_empty());
        for script in &scripts {
            assert!(directive(&policy, "script-src").contains(&csp_hash(script).as_str()), "{script:?}: {policy}");
        }
        let sha256: String = Sha256::digest(&reply.body).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(reply.header("etag"), Some(format!("\"{sha256}\"").as_str()));
        assert_eq!(reply.header("content-length"), Some(reply.body.len().to_string().as_str()));
    }
    // Twin: a file that is no HTML is served as the build wrote it.
    let asset = get(&started.server, &format!("/{}", hashed_script(prebuilt())));
    assert!(!asset.text().contains("name=\"ferrobase-build\""));
}

/// B3 and B6, the web half (4c plan, Task 9): the schema version that the build at start defines for the client is
/// the `schemaVersion` of the `ready` frame, and the code of the client library holds it (the library reads the
/// global `__FERROBASE_SCHEMA_VERSION__` to fill `hello`).
#[tokio::test]
async fn the_build_knows_the_schema_version() {
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(Path::new(EXAMPLE), data.path());
    let (_alice, ready) = connect_as(server.port(), data.path(), "alice", None).await;
    let version = ready["schemaVersion"].as_str().expect("a schema version in ready").to_string();
    assert_eq!(version.len(), 32, "{ready}");
    let literal = format!("\"{version}\"");
    let mut holders = Vec::new();
    for entry in std::fs::read_dir(data.path().join("build/assets")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|extension| extension == "js") {
            let code = std::fs::read_to_string(&path).unwrap();
            if code.contains(&literal) && code.contains("schemaVersion") {
                holders.push(path);
            }
        }
    }
    assert!(!holders.is_empty(), "no script of the build has the schema version {version} beside the hello of the client");
}

/// The build id of a prebuilt directory is text of `build.json`, which the check of the directory does not compute
/// again. The ready line and the log escape the characters that move the cursor or hide text: the ready line as JSON
/// escapes (a parser reads the same value), the log line as a quoted field with the escapes that Rust writes.
#[test]
fn the_build_id_of_a_prebuilt_directory_is_escaped_in_the_ready_line_and_the_log() {
    let dir = prebuilt_copy();
    let hostile = "id\u{1b}[31m\u{202e}\u{9b}";
    rewrite_manifest(dir.path(), |m| m["buildId"] = serde_json::json!(hostile));
    let data = ferrobase_testlog::private_tempdir();
    let mut child =
        serve_prebuilt_command(Path::new(EXAMPLE), dir.path(), data.path()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    child.kill().unwrap();
    let mut stderr = String::new();
    child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
    child.wait().unwrap();
    for raw in ['\u{1b}', '\u{202e}', '\u{9b}'] {
        assert!(!line.contains(raw), "the ready line holds U+{:04X}: {line:?}", u32::from(raw));
        assert!(!stderr.contains(raw), "the log holds U+{:04X}: {stderr}", u32::from(raw));
    }
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"));
    assert_eq!(ready["buildId"], hostile);
    // The text log format of part 3a quotes and escapes each text field one time (`log_format.rs`).
    assert!(stderr.contains(r#"build_id="id\u{1b}[31m\u{202e}\u{9b}""#), "{stderr}");
}

#[test]
fn a_hashed_asset_is_immutable_and_has_a_strong_etag() {
    let started = start_prebuilt(prebuilt());
    let manifest = manifest_of(prebuilt());
    let entry = hashed_script(prebuilt());
    let reply = get(&started.server, &format!("/{entry}"));
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("cache-control"), Some("public, max-age=31536000, immutable"));
    assert_eq!(reply.header("etag"), Some(format!("\"{}\"", manifest.files[&entry].sha256).as_str()));
    assert_eq!(reply.header("content-type"), Some("text/javascript; charset=utf-8"));
    assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(reply.body.len() as u64, manifest.files[&entry].bytes);
    assert_eq!(reply.header("accept-ranges"), None);
}

#[test]
fn index_html_and_public_files_are_no_cache_with_an_etag() {
    let started = start_prebuilt(prebuilt());
    for path in ["/", "/index.html", "/logo.png", "/robots.txt"] {
        let reply = get(&started.server, path);
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.header("cache-control"), Some("no-cache"), "{path}");
        assert!(reply.header("etag").is_some_and(|e| e.starts_with('"') && e.ends_with('"')), "{path}");
        assert_eq!(reply.header("x-content-type-options"), Some("nosniff"), "{path}");
    }
    assert_eq!(get(&started.server, "/").header("content-type"), Some("text/html; charset=utf-8"));
}

#[test]
fn content_types_follow_the_table() {
    let started = start_prebuilt(prebuilt());
    for (name, bytes, content_type) in PUBLIC {
        let reply = get(&started.server, &format!("/{name}"));
        assert_eq!(reply.status, 200, "{name}");
        assert_eq!(reply.header("content-type"), Some(*content_type), "{name}");
        assert_eq!(&reply.body, bytes, "{name}");
    }
    let manifest = manifest_of(prebuilt());
    let style = &manifest.styles.first();
    if let Some(style) = style {
        assert_eq!(get(&started.server, &format!("/{style}")).header("content-type"), Some("text/css; charset=utf-8"));
    }
}

/// F7: `serve` sends no `Cross-Origin-Resource-Policy` and no CORS header with a static file, so a page of another site
/// can load a public script with `<script src>`; a `fetch` in CORS mode gets no `Access-Control-Allow-Origin`.
#[test]
fn a_public_script_has_no_corp_and_no_cors_header() {
    let started = start_prebuilt(prebuilt());
    let reply = request(&started.server, "GET", "/embed.js", &[("Origin", "https://other.example"), ("Sec-Fetch-Site", "cross-site")]);
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("cross-origin-resource-policy"), None);
    assert_eq!(reply.header("access-control-allow-origin"), None);
}

#[test]
fn if_none_match_gives_304_with_no_body() {
    let started = start_prebuilt(prebuilt());
    for path in ["/", "/logo.png", &format!("/{}", hashed_script(prebuilt()))] {
        let etag = get(&started.server, path).header("etag").unwrap().to_string();
        for condition in [etag.clone(), format!("W/{etag}"), format!("\"other\", {etag}"), "*".to_string()] {
            let reply = request(&started.server, "GET", path, &[("If-None-Match", &condition)]);
            assert_eq!(reply.status, 304, "{path} {condition}");
            assert!(reply.body.is_empty());
            assert_eq!(reply.header("etag"), Some(etag.as_str()));
            assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
            assert!(reply.header("cache-control").is_some());
        }
        let other = request(&started.server, "GET", path, &[("If-None-Match", "\"not-this\"")]);
        assert_eq!(other.status, 200, "{path}");
    }
}

#[test]
fn head_has_the_headers_of_get_and_no_body() {
    let started = start_prebuilt(prebuilt());
    let full = get(&started.server, "/logo.png");
    let head = request(&started.server, "HEAD", "/logo.png", &[]);
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(head.header("content-length"), Some(PNG.len().to_string().as_str()));
    for name in ["content-type", "etag", "cache-control", "x-content-type-options"] {
        assert_eq!(head.header(name), full.header(name), "{name}");
    }
    let missing = request(&started.server, "HEAD", "/assets/nope.js", &[]);
    assert_eq!(missing.status, 404);
}

#[test]
fn a_range_request_gets_the_whole_file_and_other_methods_are_refused() {
    let started = start_prebuilt(prebuilt());
    let ranged = request(&started.server, "GET", "/logo.png", &[("Range", "bytes=0-3")]);
    assert_eq!(ranged.status, 200);
    assert_eq!(ranged.body, PNG);
    assert_eq!(ranged.header("accept-ranges"), None);
    assert_eq!(ranged.header("content-range"), None);
    let post = request(&started.server, "POST", "/logo.png", &[("Content-Length", "0")]);
    assert_eq!(post.status, 405);
    assert_eq!(post.header("allow"), Some("GET, HEAD"));
}

#[test]
fn a_path_that_is_not_in_the_manifest_never_reads_the_directory() {
    let started = start_prebuilt(prebuilt());
    let index = navigate(&started.server, "/").body;
    let entry = hashed_script(prebuilt());
    let paths = [
        "/build.json".to_string(),
        "/build.json/".to_string(),
        "/BUILD.JSON".to_string(),
        "/..%2f..%2fetc/passwd".to_string(),
        "/../../etc/passwd".to_string(),
        "/assets/../build.json".to_string(),
        "/assets/..%2fbuild.json".to_string(),
        "/assets/%2e%2e/build.json".to_string(),
        "/assets/%2E%2E%2Fbuild.json".to_string(),
        "/%2fetc/passwd".to_string(),
        "//etc/passwd".to_string(),
        "//index.html".to_string(),
        "/assets//x.js".to_string(),
        format!("/{}", entry.replace('/', "%2f")),
        format!("/{}", entry.replace('/', "%2F")),
        format!("/{entry}%00"),
        "/assets/a%00.js".to_string(),
        "/assets/a%5cb.js".to_string(),
        "/assets\\a.js".to_string(),
        "/./index.html".to_string(),
        "/index.html%2f..%2fbuild.json".to_string(),
        "/maps/x.map".to_string(),
        "/%ff".to_string(),
    ];
    for path in &paths {
        let reply = request(&started.server, "GET", path, &[("Accept", "text/html")]);
        assert!(reply.status == 404 || reply.status == 400, "{path}: {}", reply.status);
        assert_ne!(reply.body, index, "{path} gave the index");
        let text = reply.text();
        assert!(!text.contains("formatVersion") && !text.contains("root:"), "{path} gave a file outside the manifest");
    }
}

#[test]
fn a_navigation_gets_the_index_and_a_missing_file_gets_404() {
    let started = start_prebuilt(prebuilt());
    let index = get(&started.server, "/").body;
    for path in ["/some/route", "/notes/7", "/some/route/", "/a.b/c", "/users/john.doe", "/files/v1.2", "/u/a@b.com", "/.well-known/x"] {
        let reply = navigate(&started.server, path);
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.body, index, "{path}");
        assert_eq!(reply.header("cache-control"), Some("no-cache"), "{path}");
        assert_eq!(reply.header("content-type"), Some("text/html; charset=utf-8"), "{path}");
        assert!(reply.header("etag").is_some(), "{path}");
    }
    // A request for something other than a page gets no page.
    assert_eq!(request(&started.server, "GET", "/some/route", &[("Accept", "image/png")]).status, 404);
    assert_eq!(request(&started.server, "GET", "/some/route", &[("Accept", "application/json")]).status, 404);
    for path in ["/assets/x.js", "/assets/dir/", "/foo.png", "/x.JS", "/missing.css", "/assets/some/route"] {
        let reply = navigate(&started.server, path);
        assert_eq!(reply.status, 404, "{path}");
        assert_ne!(reply.body, index, "{path}");
    }
    // The fallback is for GET and HEAD of a page.
    assert_eq!(request(&started.server, "HEAD", "/some/route", &[("Accept", "text/html")]).status, 200);
}

/// Spec 24.1: each path with a part that starts with `.` is 404, with no page fallback, except `.well-known/` in the
/// root, which keeps its answer.
#[test]
fn dot_paths_are_not_found() {
    let started = start_prebuilt(prebuilt());
    let index = get(&started.server, "/").body;
    for path in ["/.env", "/x/.env", "/.git/config", "/.git", "/x/.hidden/y", "/.env/"] {
        for reply in [
            navigate(&started.server, path),
            get(&started.server, path),
            request(&started.server, "HEAD", path, &[("Accept", "text/html")]),
        ] {
            assert_eq!(reply.status, 404, "{path}");
            assert_ne!(reply.body, index, "{path}");
        }
    }
    // The positive controls: `.well-known/` in the root keeps the page fallback, and a part with a dot that is not
    // its first character is a route.
    for path in ["/.well-known/x", "/x/env", "/x/a.env"] {
        let reply = navigate(&started.server, path);
        assert_eq!((reply.status, reply.body == index), (200, true), "{path}");
    }
}

/// The build copies no `.env` of the app directory and none of `public/`.
///
/// A guard, not a test of a change: the build never copied these files, so no code change of part 1c makes it pass,
/// and it was never seen red. It stays so that a later change of the build that copies a dot file fails here.
#[test]
fn build_does_not_copy_env() {
    let app = example_copy();
    std::fs::write(app.path().join(".env"), "FERROBASE_X=1\n").unwrap();
    let public = app.path().join("public");
    std::fs::create_dir_all(public.join(".well-known")).unwrap();
    std::fs::write(public.join(".env"), "FERROBASE_Y=1\n").unwrap();
    std::fs::write(public.join(".well-known/ok.txt"), "ok\n").unwrap();
    let out = ferrobase_testlog::private_tempdir();
    let output = ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", out.path().to_str().unwrap()]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let mut files = Vec::new();
    let mut dirs = vec![out.path().to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                files.push(path.strip_prefix(out.path()).unwrap().to_string_lossy().into_owned());
            }
        }
    }
    assert!(files.iter().any(|file| file == ".well-known/ok.txt"), "the walk does not see the output: {files:?}");
    assert!(!files.iter().any(|file| file.rsplit('/').next().is_some_and(|name| name.starts_with(".env"))), "{files:?}");
}

#[test]
fn ones_preload_requests_get_stubs_and_the_websocket_still_works() {
    let started = start_prebuilt(prebuilt());
    let css = get(&started.server, "/assets/notes_7_123_preload_css.js");
    assert_eq!(css.status, 200);
    assert_eq!(css.header("content-type"), Some("text/javascript; charset=utf-8"));
    assert_eq!(css.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(css.text(), "export default Promise.resolve()");
    assert_eq!(get(&started.server, "/assets/notes_7_vxrn_loader.js").status, 200);
    // HEAD has the headers of GET, with the length of the stub and no body.
    let head = request(&started.server, "HEAD", "/assets/notes_7_123_preload_css.js", &[]);
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(head.header("content-length"), Some(css.text().len().to_string().as_str()));
    // `/ws` without an upgrade is no page.
    let plain = navigate(&started.server, "/ws");
    assert!(plain.status >= 400, "{}", plain.status);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let _alice = connect_as(started.server.port(), started.data.path(), "alice", None).await;
    });
}

/// `serve --prebuilt dir` must stop with exit code 1, print nothing on stdout, and say each needle.
fn refused(dir: &Path, needles: &[&str]) {
    let data = ferrobase_testlog::private_tempdir();
    let output = exit_output(&mut serve_prebuilt_command(Path::new(EXAMPLE), dir, data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    assert!(stderr.lines().any(|l| l.starts_with("error: ")), "{stderr}");
    for needle in needles {
        assert!(stderr.contains(needle), "{needle:?} is not in: {stderr}");
    }
    assert!(!data.path().join("build").exists(), "nothing is built");
}

fn rewrite_manifest(dir: &Path, change: impl FnOnce(&mut serde_json::Value)) {
    let path = dir.join("build.json");
    let mut value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    change(&mut value);
    std::fs::write(path, serde_json::to_string(&value).unwrap()).unwrap();
}

#[test]
fn a_directory_that_does_not_verify_stops_the_start_and_names_the_directory_and_the_reason() {
    let name = |dir: &tempfile::TempDir| dir.path().to_str().unwrap().to_string();

    let empty = ferrobase_testlog::private_tempdir();
    refused(empty.path(), &[&name(&empty), "build.json"]);

    for value in [5, 1] {
        let version = prebuilt_copy();
        rewrite_manifest(version.path(), |m| m["formatVersion"] = serde_json::json!(value));
        refused(version.path(), &[&name(&version), "formatVersion"]);
    }
    // The real output of format 2: one server `entry` and its `map`.
    let old = prebuilt_copy();
    rewrite_manifest(old.path(), |m| {
        m["formatVersion"] = serde_json::json!(2);
        let files = m["server"]["files"].clone();
        m["server"] = serde_json::json!({ "entry": "server/notes.js", "files": files, "map": "server/notes.js.map" });
    });
    refused(old.path(), &[&name(&old), "formatVersion 2"]);

    // A changed server bundle stops the start as a changed web file does.
    let server = prebuilt_copy();
    let mut code = std::fs::read(server.path().join("server/notes.js")).unwrap();
    code.push(b' ');
    std::fs::write(server.path().join("server/notes.js"), code).unwrap();
    refused(server.path(), &[&name(&server), "server/notes.js", "does not match"]);

    let changed = prebuilt_copy();
    let entry = hashed_script(changed.path());
    let mut bytes = std::fs::read(changed.path().join(&entry)).unwrap();
    bytes[0] ^= 1;
    std::fs::write(changed.path().join(&entry), bytes).unwrap();
    refused(changed.path(), &[&name(&changed), &entry, "does not match"]);

    let missing = prebuilt_copy();
    std::fs::remove_file(missing.path().join("logo.png")).unwrap();
    refused(missing.path(), &[&name(&missing), "logo.png", "does not exist"]);

    let extra = prebuilt_copy();
    std::fs::write(extra.path().join("extra.txt"), "x").unwrap();
    refused(extra.path(), &[&name(&extra), "extra.txt", "does not list it"]);

    let hostile = prebuilt_copy();
    rewrite_manifest(hostile.path(), |m| {
        m["files"]["../x"] = serde_json::json!({"bytes": 1, "sha256": "0".repeat(64)});
    });
    refused(hostile.path(), &[&name(&hostile), "../x"]);

    // The client build id goes into the HTML and into the `hello` of each web client: only 64 lowercase hex is served.
    for bad in ["\"><script>alert(1)</script>", &"a".repeat(129), &"A".repeat(64), &"a".repeat(63), ""] {
        let markup = prebuilt_copy();
        rewrite_manifest(markup.path(), |m| m["clientBuildId"] = serde_json::json!(bad));
        refused(markup.path(), &[&name(&markup), "clientBuildId"]);
    }

    refused(Path::new("/no/such/prebuilt"), &["/no/such/prebuilt"]);
}

#[test]
fn a_file_changed_after_the_start_is_not_served_changed() {
    let dir = prebuilt_copy();
    let started = start_prebuilt(dir.path());
    let entry = hashed_script(dir.path());
    let before = get(&started.server, &format!("/{entry}")).body;
    std::fs::write(dir.path().join(&entry), "console.log('changed')").unwrap();
    std::fs::write(dir.path().join("logo.png"), "changed").unwrap();
    std::fs::remove_file(dir.path().join("robots.txt")).unwrap();
    assert_eq!(get(&started.server, &format!("/{entry}")).body, before);
    assert_eq!(get(&started.server, "/logo.png").body, PNG);
    assert_eq!(get(&started.server, "/robots.txt").status, 200);
}

#[test]
fn the_server_writes_nothing_into_a_prebuilt_directory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = prebuilt_copy();
    let lock = |mode| {
        for entry in [dir.path().to_path_buf(), dir.path().join("assets")] {
            std::fs::set_permissions(entry, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    };
    lock(0o555);
    let started = start_prebuilt(dir.path());
    assert_eq!(navigate(&started.server, "/").status, 200);
    drop(started);
    lock(0o755);
}

#[test]
fn source_maps_with_prebuilt_is_a_usage_error() {
    let data = ferrobase_testlog::private_tempdir();
    let output = exit_output(serve_prebuilt_command(Path::new(EXAMPLE), prebuilt(), data.path()).arg("--source-maps"));
    assert_eq!(output.status.code(), Some(2), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stdout.is_empty());
}

#[test]
fn a_build_at_start_is_served_by_the_same_handler() {
    let data = ferrobase_testlog::private_tempdir();
    let mut child = serve_command(Path::new(EXAMPLE), data.path()).arg("--source-maps").stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).expect(&line);
    let server = Server { child, url: ready["url"].as_str().unwrap().to_string() };
    let manifest = manifest_of(&data.path().join("build"));
    let map = manifest.files.keys().find(|p| p.ends_with(".map")).expect("a source map is served at start").clone();
    let reply = get(&server, &format!("/{map}"));
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("application/json; charset=utf-8"));
    assert_eq!(reply.header("cache-control"), Some("public, max-age=31536000, immutable"));
    assert_eq!(get(&server, "/build.json").status, 404);
    let index = get(&server, "/");
    assert_eq!(index.header("cache-control"), Some("no-cache"));
    assert!(index.header("etag").is_some());
    assert_eq!(navigate(&server, "/some/route").body, index.body);
    assert_eq!(get(&server, "/assets/nope.js").status, 404);
}

/// The texts of the inline scripts of `html` (a `<script>` with no `src`), read by the test on its own.
fn inline_scripts(html: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<script") {
        let after = &rest[start..];
        let open_end = after.find('>').expect("the end of the tag");
        let tag = &after[..open_end];
        let body = &after[open_end + 1..];
        let close = body.find("</script>").expect("a close tag");
        if !tag.contains(" src=") {
            found.push(body[..close].to_string());
        }
        rest = &body[close..];
    }
    found
}

fn csp_hash(script: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("'sha256-{}'", data_encoding::BASE64.encode(&Sha256::digest(script.as_bytes())))
}

/// The sources of `directive` in a policy.
pub(crate) fn directive<'a>(policy: &'a str, directive: &str) -> Vec<&'a str> {
    policy
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix(directive).filter(|rest| rest.starts_with(' ')))
        .unwrap_or_else(|| panic!("no {directive} in {policy}"))
        .split_whitespace()
        .collect()
}

fn start_prebuilt_args(dir: &Path, args: &[&str]) -> Started {
    let data = ferrobase_testlog::private_tempdir();
    let mut command = serve_prebuilt_command(Path::new(EXAMPLE), dir, data.path());
    command.args(args);
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| {
        let mut stderr = String::new();
        child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
        panic!("no ready line: {line:?}; stderr: {stderr}")
    });
    let url = ready["url"].as_str().unwrap().to_string();
    Started { server: Server { child, url }, ready, data }
}

/// Spec 11.2 and spec 28 `html_headers`: the policy, `X-Frame-Options` and `Referrer-Policy` on each HTML answer (the
/// index and the page fallback), not on another file; `http.csp` adds a source; the policy holds the hash of each
/// inline script of the built `index.html` (fact B9), and another script text gives another policy.
#[test]
fn html_headers() {
    let index = std::fs::read_to_string(prebuilt().join("index.html")).unwrap();
    let scripts = inline_scripts(&index);
    assert_eq!(scripts.len(), 4, "fact B9: four inline scripts in {index}");
    let started = start_prebuilt(prebuilt());
    let mut policy = String::new();
    for reply in [get(&started.server, "/"), get(&started.server, "/index.html"), navigate(&started.server, "/notes/some/page")] {
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("x-frame-options"), Some("DENY"));
        assert_eq!(reply.header("referrer-policy"), Some("no-referrer"));
        policy = reply.header("content-security-policy").expect("a policy").to_string();
    }
    let script_src = directive(&policy, "script-src");
    assert_eq!(script_src[0], "'self'");
    for script in &scripts {
        assert!(script_src.contains(&csp_hash(script).as_str()), "{script:?}: {policy}");
    }
    assert_eq!(script_src.len(), 5, "'self' and the four hashes: {policy}");
    assert_eq!(directive(&policy, "default-src"), ["'self'"]);
    assert_eq!(directive(&policy, "style-src"), ["'self'", "'unsafe-inline'"]);
    assert_eq!(directive(&policy, "img-src"), ["'self'", "data:", "blob:"]);
    assert_eq!(directive(&policy, "font-src"), ["'self'", "data:"]);
    assert_eq!(directive(&policy, "connect-src"), ["'self'", "ws://localhost"], "the ws origin of the public URL");
    assert_eq!(directive(&policy, "object-src"), ["'none'"]);
    assert_eq!(directive(&policy, "base-uri"), ["'self'"]);
    assert_eq!(directive(&policy, "form-action"), ["'self'"]);
    assert_eq!(directive(&policy, "frame-ancestors"), ["'none'"]);
    assert!(!policy.contains("'unsafe-eval'"), "{policy}");
    // Not on another file: an asset, a public file, a 304 of an asset.
    let asset = get(&started.server, &format!("/{}", hashed_script(prebuilt())));
    for reply in [asset, get(&started.server, "/logo.png")] {
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("content-security-policy"), None);
        assert_eq!(reply.header("x-frame-options"), None);
    }
    drop(started);

    // `http.csp` adds a source.
    let added = start_prebuilt_args(prebuilt(), &["--set", r#"http.csp={"img-src":["https://images.example.com"]}"#]);
    let policy = get(&added.server, "/").header("content-security-policy").unwrap().to_string();
    assert_eq!(directive(&policy, "img-src"), ["'self'", "data:", "blob:", "https://images.example.com"]);
    drop(added);

    // `'unsafe-inline'` for `script-src` stops the start and names the key.
    let data = ferrobase_testlog::private_tempdir();
    let mut command = serve_prebuilt_command(Path::new(EXAMPLE), prebuilt(), data.path());
    command.args(["--set", r#"http.csp={"script-src":["'unsafe-inline'"]}"#]);
    let output = exit_output(&mut command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("http.csp") && stderr.contains("script-src"), "{stderr}");

    // Another script text gives another policy, with the hash of the new text.
    let changed = prebuilt_copy();
    let new_index = index.replacen("globalThis['__vxrnIsSPA'] = true", "globalThis['__vxrnIsSPA'] = !0", 1);
    assert_ne!(new_index, index, "the test changes one script");
    std::fs::write(changed.path().join("index.html"), &new_index).unwrap();
    let sha256 = {
        use sha2::{Digest, Sha256};
        Sha256::digest(new_index.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    rewrite_manifest(changed.path(), |m| {
        m["files"]["index.html"] = serde_json::json!({"bytes": new_index.len(), "sha256": sha256});
    });
    let started = start_prebuilt(changed.path());
    let new_policy = get(&started.server, "/").header("content-security-policy").unwrap().to_string();
    assert_ne!(new_policy, policy);
    let new_scripts = inline_scripts(&new_index);
    for script in &new_scripts {
        assert!(directive(&new_policy, "script-src").contains(&csp_hash(script).as_str()), "{script:?}: {new_policy}");
    }
    assert!(!directive(&new_policy, "script-src").contains(&csp_hash(&scripts[1]).as_str()), "the old hash is gone");
}

/// G73 (F8): the origins of `csp.connectSrc` of each installed package join `connect-src`, after `http.csp`, each once.
#[test]
fn the_connect_src_of_the_app_html_has_the_origins_of_the_packages() {
    let app = example_copy();
    let manifest = app.path().join("packages/notes/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let with_csp = text.replacen(
        "capabilities: {",
        "csp: { connectSrc: ['https://api.a.example', 'https://x.example', 'wss://push.a.example:8443'] },\n    capabilities: {",
        1,
    );
    assert_ne!(with_csp, text);
    std::fs::write(&manifest, with_csp).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let server = common::start_app_with(app.path(), data.path(), &["--set", r#"http.csp={"connect-src":["https://x.example"]}"#]);
    let policy = navigate(&server, "/notes").header("content-security-policy").unwrap().to_string();
    assert_eq!(
        directive(&policy, "connect-src"),
        ["'self'", "ws://localhost", "https://x.example", "https://api.a.example", "wss://push.a.example:8443"]
    );
    assert_eq!(directive(&policy, "frame-ancestors"), ["'none'"]);
    // Only `connect-src` grows: the other directives keep their names, their order and their sources.
    let names: Vec<&str> = policy.split("; ").filter_map(|part| part.split(' ').next()).collect();
    assert_eq!(
        names,
        [
            "default-src",
            "script-src",
            "style-src",
            "img-src",
            "font-src",
            "connect-src",
            "object-src",
            "base-uri",
            "form-action",
            "frame-ancestors"
        ]
    );
    assert_eq!(directive(&policy, "default-src"), ["'self'"]);
}

/// Spec 11: each path below `/api/` that no route takes is 404 JSON, not the page fallback; `/api/auth` comes before
/// the static site.
#[test]
fn api_paths_are_json_404() {
    let started = start_prebuilt(prebuilt());
    for path in ["/api/nothing", "/api/auth/nothing", "/api"] {
        let reply = navigate(&started.server, path);
        assert_eq!(reply.status, 404, "{path}");
        assert!(reply.header("content-type").is_some_and(|v| v.starts_with("application/json")), "{path}");
        let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["error"]["code"], "not_found", "{path}");
        assert_eq!(reply.header("content-security-policy"), None, "{path}");
    }
    // The positive control: a client route still gets the page.
    assert_eq!(navigate(&started.server, "/apix").status, 200);
}

/// The binary never serves the test route of the auth crate. The tests of this crate build the binary with the
/// feature `test-support` of `ferrobase-auth` and without `test-routes`, as the binary `ferrobase-test` is built; in a
/// build of the whole workspace both features are on, and the route must still be absent.
#[test]
fn the_binary_has_no_test_route() {
    let started = start_prebuilt(prebuilt());
    for path in ["/api/auth/_test/echo", "/api/auth/_test/echo/01J0000000000000000000000A"] {
        let reply =
            request_with_body(&started.server, "POST", path, &[("Content-Type", "application/json")], br#"{"name":"alice@example.test"}"#);
        assert_eq!(reply.status, 404, "{path}: {}", reply.text());
        let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
        // `not_found` also shows that the request passed the guard (a refused request has another code).
        assert_eq!(body["error"]["code"], "not_found", "{path}");
    }
}

#[test]
fn a_build_at_start_lists_no_source_map_and_serves_none_by_default() {
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(Path::new(EXAMPLE), data.path());
    let manifest = manifest_of(&data.path().join("build"));
    assert!(manifest.files.keys().all(|p| !p.ends_with(".map")));
    let script = &manifest.entry;
    assert_eq!(get(&server, &format!("/{script}.map")).status, 404);
    assert_eq!(get(&server, "/build.json").status, 404);
}

/// A copy of the example with a second package, `crm`, whose server code trims the label of each new `crm/things` row, as
/// the server code of `notes` trims a title. The package has a migration, so that `serve` finds its table.
fn example_with_a_second_server_package() -> tempfile::TempDir {
    let app = example_copy();
    common::manifest::write_manifest(app.path(), "crm", &[]);
    std::fs::write(
        app.path().join("packages/crm/schema.ts"),
        "import { and, collection, defineSchema, text } from '@ferrobase/client/schema'\n\nexport default defineSchema({\n    things: collection({ fields: { label: text() }, rules: { read: () => and(), create: () => and() } }),\n})\n",
    )
    .unwrap();
    let migrated =
        exit_output(&mut ferrobase(&["migrate", "generate", "--app", app.path().to_str().unwrap(), "--package", "crm", "--name", "init"]));
    assert_eq!(migrated.status.code(), Some(0), "{}", String::from_utf8_lossy(&migrated.stderr));
    package_server::write_server(
        app.path(),
        "crm",
        "index.ts",
        "import { hooks } from 'ferrobase:server'\n\nhooks.before('crm/things', 'create', ({ record }) => {\n    record.label = record.label.trim()\n})\n",
    );
    // The new schema changes the generated types that the server code of `notes` imports.
    let types = exit_output(&mut ferrobase(&["types", "--app", app.path().to_str().unwrap()]));
    assert_eq!(types.status.code(), Some(0), "{}", String::from_utf8_lossy(&types.stderr));
    app
}

/// Plan 4a-2, B6: `build` of an app with two packages that have server code writes format 4 with one entry module for
/// each package (in the list `server.packages`), and `serve --prebuilt` of that output loads both: the hook of each package
/// runs on its own collection.
#[tokio::test]
async fn a_prebuilt_output_of_two_packages_loads_both() {
    let app = example_with_a_second_server_package();
    let out = ferrobase_testlog::private_tempdir();
    let target = out.path().join("web");
    let built = exit_output(&mut ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", target.to_str().unwrap()]));
    assert_eq!(built.status.code(), Some(0), "{}", String::from_utf8_lossy(&built.stderr));
    let manifest = manifest_of(&target);
    assert_eq!(manifest.format_version, 4);
    let packages: Vec<(&str, &str)> = manifest.server.packages.iter().map(|p| (p.name.as_str(), p.entry.as_str())).collect();
    // The example's `calendar` and `drive` have server code too; `drive` comes after its peer `notes`.
    assert_eq!(
        packages,
        [("crm", "server/crm.js"), ("calendar", "server/calendar.js"), ("notes", "server/notes.js"), ("drive", "server/drive.js")]
    );
    for (_, entry) in &packages {
        assert!(manifest.server.files.contains_key(*entry) && !manifest.files.contains_key(*entry), "{entry}");
    }

    let started = start_prebuilt_with(app.path(), &target);
    let (mut alice, _) = connect_as(started.server.port(), started.data.path(), "alice", None).await;
    let id = ferrobase_data::test_id("n1");
    let rows = [
        ("crm/things", "label", serde_json::json!({"id": id, "label": "  padded  "})),
        (
            "notes/notes",
            "title",
            serde_json::json!({"id": id, "title": "  padded  ", "private": false, "owner": ferrobase_data::test_id("alice")}),
        ),
    ];
    for (collection, field, row) in rows {
        let ok = alice.write(collection, serde_json::json!([{"op": "insert", "collection": collection, "row": row}])).await;
        assert_eq!(ok["ok"], true, "{collection}: {ok}");
        alice.send(serde_json::json!({"t": "sub", "id": collection, "collection": collection, "where": null})).await;
        let snapshot = loop {
            let message = alice.next().await;
            if message["t"] == "snapshot" {
                break message;
            }
        };
        assert_eq!(snapshot["rows"][0][field], "padded", "{collection}");
    }
}

/// A file of a package that only a lazy `import()` loads, and that uses `ferrobase:server`, is a chunk named for the
/// package (`server/crm_<hash>.js`). The runtime gives that chunk the instance of `crm`: the output loads, and the hook
/// that the chunk registers runs.
#[tokio::test]
async fn a_chunk_of_the_files_of_one_package_gets_the_instance_of_its_package() {
    let app = example_with_a_second_server_package();
    let hooks = "import { hooks } from 'ferrobase:server'\n\nhooks.before('crm/things', 'create', ({ record }) => {\n    record.label = record.label.trim()\n})\n";
    package_server::write_server(app.path(), "crm", "lazy.ts", hooks);
    package_server::write_server(app.path(), "crm", "index.ts", "await import('./lazy.ts')\n");
    let out = ferrobase_testlog::private_tempdir();
    let target = out.path().join("web");
    let built = exit_output(&mut ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", target.to_str().unwrap()]));
    assert_eq!(built.status.code(), Some(0), "{}", String::from_utf8_lossy(&built.stderr));
    let manifest = manifest_of(&target);
    assert!(manifest.server.modules.iter().any(|chunk| chunk.file.starts_with("server/crm_")), "{:?}", manifest.server.modules);

    let started = start_prebuilt_with(app.path(), &target);
    let (mut alice, _) = connect_as(started.server.port(), started.data.path(), "alice", None).await;
    let id = ferrobase_data::test_id("c1");
    let row = serde_json::json!({"id": id, "label": "  padded  "});
    let ok = alice.write("crm/things", serde_json::json!([{"op": "insert", "collection": "crm/things", "row": row}])).await;
    assert_eq!(ok["ok"], true, "{ok}");
    alice.send(serde_json::json!({"t": "sub", "id": "crm/things", "collection": "crm/things", "where": null})).await;
    let snapshot = loop {
        let message = alice.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
    };
    assert_eq!(snapshot["rows"][0]["label"], "padded");
}

/// Plan 4a-2, ruling 14: a prebuilt output is refused when its packages are not the packages of the app that have server
/// code, in the same order. The output of the example has `calendar`, `notes` and `drive`; the app has `crm` too.
#[test]
fn a_prebuilt_output_whose_packages_differ_from_the_apps_is_refused() {
    let app = example_with_a_second_server_package();
    let data = ferrobase_testlog::private_tempdir();
    let output = exit_output(&mut serve_prebuilt_command(app.path(), prebuilt(), data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    assert!(stderr.contains("[calendar@1.0.0, notes@1.0.0, drive@1.0.0]") && stderr.contains("[crm@"), "{stderr}");
}

/// `build` of the app with two server packages, and the directory of its output (kept by the returned handles).
fn built_with_a_second_package() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
    let app = example_with_a_second_server_package();
    let out = ferrobase_testlog::private_tempdir();
    let target = out.path().join("web");
    let built = exit_output(&mut ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", target.to_str().unwrap()]));
    assert_eq!(built.status.code(), Some(0), "{}", String::from_utf8_lossy(&built.stderr));
    (app, out, target)
}

/// The same packages in another order are another build: the load order of the packages is the order of the dependencies.
#[test]
fn a_prebuilt_output_with_the_packages_of_the_app_in_another_order_is_refused() {
    let (app, _out, target) = built_with_a_second_package();
    let data = ferrobase_testlog::private_tempdir();
    rewrite_manifest(&target, |m| m["server"]["packages"].as_array_mut().unwrap().reverse());
    let output = exit_output(&mut serve_prebuilt_command(app.path(), &target, data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    // The reversed list of the build starts with `drive`; the list of the app with `crm`.
    assert!(stderr.contains("[drive@") && stderr.contains("[crm@") && stderr.contains("build the app again"), "{stderr}");
}

/// A build of the same package at another version is not the build of this app: its code is not the code of the version
/// that the app has.
#[test]
fn a_prebuilt_output_of_another_version_of_a_package_is_refused() {
    let (app, _out, target) = built_with_a_second_package();
    rewrite_manifest(&target, |m| {
        let packages = m["server"]["packages"].as_array_mut().unwrap();
        let crm = packages.iter_mut().find(|package| package["name"] == "crm").unwrap();
        crm["version"] = serde_json::json!("9.9.9");
    });
    let data = ferrobase_testlog::private_tempdir();
    let output = exit_output(&mut serve_prebuilt_command(app.path(), &target, data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    assert!(stderr.contains("crm@9.9.9") && stderr.contains("build the app again"), "{stderr}");
}
