//! Spec tests of `file` and `route` (plan remote-cli-1, Task 15, F2-F5; ruling 26): the v1 file paths keep the bytes
//! and the owner check of `/api/files`; a download never writes outside its target; `route` keeps the scope rule of the
//! package routes.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde_json::json;

use crate::remote_support::{RemoteApp, document, env_remote, run, signed_in_home};

/// Bytes that are not UTF-8 text: each byte value, many times.
fn binary_bytes() -> Vec<u8> {
    (0..300_000_u32).map(|index| (index % 251) as u8).collect()
}

/// The id of the file of an `upload --json` document.
fn uploaded_id(output: &std::process::Output) -> String {
    assert_eq!(output.status.code(), Some(0), "upload: {}", String::from_utf8_lossy(&output.stderr));
    let doc = document(output);
    doc["file"]["id"].as_str().unwrap_or_else(|| panic!("the upload document has no id: {doc}")).to_owned()
}

/// Each file below `root`, as a path relative to `root` (directories are not in the set).
fn files_below(root: &Path) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                dirs.push(path);
            } else {
                found.insert(path.strip_prefix(root).unwrap().to_path_buf());
            }
        }
    }
    found
}

/// F2: `file upload` and then `file download` give the same bytes, with the name of the file.
#[test]
fn a_download_gives_the_uploaded_bytes() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let source = home.path().join("data.bin");
    std::fs::write(&source, binary_bytes()).unwrap();
    let upload = run(&mut app.remote(home.path(), &["file", "upload", source.to_str().unwrap(), "--json"]));
    let id = uploaded_id(&upload);
    assert_eq!((&document(&upload)["file"]["name"], &document(&upload)["file"]["size"]), (&json!("data.bin"), &json!(300_000)));

    let target = home.path().join("back.bin");
    let download = run(&mut app.remote(home.path(), &["file", "download", &id, "--output", target.to_str().unwrap(), "--json"]));
    assert_eq!(download.status.code(), Some(0), "download: {}", String::from_utf8_lossy(&download.stderr));
    let doc = document(&download);
    assert_eq!((&doc["file"]["id"], &doc["file"]["name"], &doc["file"]["size"]), (&json!(id), &json!("data.bin"), &json!(300_000)));
    assert_eq!(std::fs::read(&target).unwrap(), binary_bytes(), "the same bytes");
}

/// F3: another user's download of the file is exit 6 `not_found`, and writes no file. Twin: the owner downloads it.
#[test]
fn another_user_cannot_download() {
    let app = RemoteApp::start();
    let ann = signed_in_home(&app, "ann", &[]);
    let source = ann.path().join("mine.txt");
    std::fs::write(&source, b"only ann").unwrap();
    let id = uploaded_id(&run(&mut app.remote(ann.path(), &["file", "upload", source.to_str().unwrap(), "--json"])));

    let bob = signed_in_home(&app, "bob", &[]);
    let target = bob.path().join("stolen.txt");
    let refused = run(&mut app.remote(bob.path(), &["file", "download", &id, "--output", target.to_str().unwrap(), "--json"]));
    assert_eq!((refused.status.code(), document(&refused)["error"]["code"].as_str()), (Some(6), Some("not_found")));
    assert!(!target.exists(), "a refused download writes no file");

    let own = ann.path().join("again.txt");
    let download = run(&mut app.remote(ann.path(), &["file", "download", &id, "--output", own.to_str().unwrap(), "--json"]));
    assert_eq!(download.status.code(), Some(0), "the owner: {}", String::from_utf8_lossy(&download.stderr));
    assert_eq!(std::fs::read(&own).unwrap(), b"only ann");
}

/// F4: a file named `../../x` downloads to `x` in the current directory, and no other file of the tree changes. A
/// second download without `--force` is exit 1 `file_exists` and keeps the first file; with `--force` it replaces it.
#[test]
fn a_served_name_loses_its_path_parts() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let source = home.path().join("source.txt");
    std::fs::write(&source, b"server bytes").unwrap();
    let upload = run(&mut app.remote(home.path(), &["file", "upload", source.to_str().unwrap(), "--name", "../../x", "--json"]));
    let id = uploaded_id(&upload);
    assert_eq!(document(&upload)["file"]["name"], "../../x", "the server keeps the name");

    let tree = ferrobase_testlog::private_tempdir();
    let cwd = tree.path().join("a/b");
    std::fs::create_dir_all(&cwd).unwrap();
    let download = run(app.remote(home.path(), &["file", "download", &id, "--json"]).current_dir(&cwd));
    assert_eq!(download.status.code(), Some(0), "download: {}", String::from_utf8_lossy(&download.stderr));
    assert_eq!(document(&download)["path"], "x", "{}", document(&download));
    assert_eq!(files_below(tree.path()), BTreeSet::from([PathBuf::from("a/b/x")]));
    assert_eq!(std::fs::read(cwd.join("x")).unwrap(), b"server bytes");

    std::fs::write(cwd.join("x"), b"local change").unwrap();
    let again = run(app.remote(home.path(), &["file", "download", &id, "--json"]).current_dir(&cwd));
    assert_eq!((again.status.code(), document(&again)["error"]["code"].as_str()), (Some(1), Some("file_exists")));
    assert_eq!(std::fs::read(cwd.join("x")).unwrap(), b"local change", "the first file is unchanged");
    assert_eq!(files_below(tree.path()), BTreeSet::from([PathBuf::from("a/b/x")]), "no temp file is left");

    let refused = run(app.remote(home.path(), &["file", "download", &id, "--force", "--json"]).current_dir(&cwd));
    assert_eq!((refused.status.code(), document(&refused)["error"]["code"].as_str()), (Some(2), Some("usage")), "--force needs --output");
    assert_eq!(std::fs::read(cwd.join("x")).unwrap(), b"local change", "a refused --force changes nothing");

    let forced = run(app.remote(home.path(), &["file", "download", &id, "--output", "x", "--force", "--json"]).current_dir(&cwd));
    assert_eq!(forced.status.code(), Some(0), "--force: {}", String::from_utf8_lossy(&forced.stderr));
    assert_eq!(std::fs::read(cwd.join("x")).unwrap(), b"server bytes", "--force replaces the file of --output");
    assert_eq!(files_below(tree.path()), BTreeSet::from([PathBuf::from("a/b/x")]));
}

/// I1 of the final review: a served name that starts with `.` (another user chose it) downloads to `_.bashrc`, so no
/// config file of the shell is made; a `.bashrc` that exists is unchanged.
#[test]
fn a_served_dot_name_gets_a_prefix() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let source = home.path().join("source.txt");
    std::fs::write(&source, b"server bytes").unwrap();
    let upload = run(&mut app.remote(home.path(), &["file", "upload", source.to_str().unwrap(), "--name", ".bashrc", "--json"]));
    let id = uploaded_id(&upload);

    let tree = ferrobase_testlog::private_tempdir();
    std::fs::write(tree.path().join(".bashrc"), b"my shell").unwrap();
    let download = run(app.remote(home.path(), &["file", "download", &id, "--json"]).current_dir(tree.path()));
    assert_eq!(download.status.code(), Some(0), "download: {}", String::from_utf8_lossy(&download.stderr));
    assert_eq!(document(&download)["path"], "_.bashrc", "{}", document(&download));
    assert_eq!(files_below(tree.path()), BTreeSet::from([PathBuf::from(".bashrc"), PathBuf::from("_.bashrc")]));
    assert_eq!(std::fs::read(tree.path().join(".bashrc")).unwrap(), b"my shell", "the dot file is unchanged");
    assert_eq!(std::fs::read(tree.path().join("_.bashrc")).unwrap(), b"server bytes");
}

/// The status and the error code (when the body is JSON) of a `GET` of `path` with the bearer `token`.
fn get_status(url: &str, path: &str, token: Option<&str>) -> (u16, Option<String>) {
    let (status, code, _) = send_status(ureq::get(&format!("{url}{path}")), token);
    (status, code)
}

/// The status, the error code (a JSON body) and whether the answer has `X-Request-Id`, of `request` with the bearer
/// `token`.
fn send_status(request: ureq::Request, token: Option<&str>) -> (u16, Option<String>, bool) {
    let mut request = request;
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let response = match request.send_bytes(b"") {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("request: {error}"),
    };
    let status = response.status();
    let has_id = response.header("x-request-id").is_some();
    let body: serde_json::Value = serde_json::from_str(&response.into_string().unwrap_or_default()).unwrap_or_default();
    (status, body["error"]["code"].as_str().map(str::to_owned), has_id)
}

/// F7 (ruling 26, fail closed): the v1 download takes a bearer only: no bearer is `401 unauthenticated`, also with a
/// valid signature in the query. Twins: the same signature on `/api/files/{id}` passes, and the v1 path passes with a
/// bearer. A v1 upload with no bearer is `401 unauthenticated` too, and `/api/files` keeps `invalid_token`. Each v1
/// answer has `X-Request-Id` (ruling 20).
#[test]
fn the_v1_download_takes_a_bearer_only() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let source = home.path().join("signed.txt");
    std::fs::write(&source, b"signed bytes").unwrap();
    let id = uploaded_id(&run(&mut app.remote(home.path(), &["file", "upload", source.to_str().unwrap(), "--json"])));
    let session = crate::common::token_for(app.data.path(), "ann");
    let (status, signed) =
        crate::remote_support::request(app.url(), "POST", "/api/files/sign", Some(&session), Some(&json!({"ids": [id]})));
    assert_eq!(status, 200, "sign: {signed}");
    let url = signed["urls"][id.as_str()].as_str().unwrap_or_else(|| panic!("no signed URL: {signed}"));
    let query = url.split_once('?').map(|(_, query)| query.to_owned()).expect("a signed URL has a query");

    assert_eq!(get_status(app.url(), &format!("/api/files/{id}?{query}"), None), (200, None), "the signature passes on /api/files");
    let v1 = format!("/api/ferrobase/v1/files/{id}");
    assert_eq!(get_status(app.url(), &format!("{v1}?{query}"), None), (401, Some("unauthenticated".to_owned())));
    assert_eq!(get_status(app.url(), &v1, None), (401, Some("unauthenticated".to_owned())));
    assert_eq!(get_status(app.url(), &v1, Some(&session)), (200, None), "a bearer passes");

    let url = app.url();
    let unauthenticated = Some("unauthenticated".to_owned());
    assert_eq!(send_status(ureq::get(&format!("{url}{v1}")), None), (401, unauthenticated.clone(), true), "v1 download");
    assert!(send_status(ureq::get(&format!("{url}{v1}")), Some(&session)).2, "a v1 success has a request id");
    let upload = || ureq::post(&format!("{url}/api/ferrobase/v1/files")).set("X-File-Name", "x.txt");
    assert_eq!(send_status(upload(), None), (401, unauthenticated, true), "v1 upload with no bearer");
    let plain = ureq::post(&format!("{url}/api/files")).set("X-File-Name", "x.txt");
    assert_eq!(send_status(plain, None).1.as_deref(), Some("invalid_token"), "/api/files keeps its code");
    let wrong = send_status(ureq::request("PUT", &format!("{url}/api/ferrobase/v1/files")), Some(&session));
    assert_eq!(wrong, (405, Some("method_not_allowed".to_owned()), true), "the JSON 405 has a request id");
}

/// F5: `route GET /api/rmt/export` gives the body; `route POST` of the same path with a `read` token is exit 5 (the
/// scope rule of package routes). Twin: with a read+write token the `POST` is 2xx.
#[test]
fn a_route_keeps_the_package_rule() {
    let app = RemoteApp::start();
    let home = ferrobase_testlog::private_tempdir();
    let reader = app.scoped_token("ann", &["read"]);
    let get = run(&mut env_remote(&app, home.path(), &reader, &["route", "GET", "/api/rmt/export", "--json"]));
    assert_eq!(get.status.code(), Some(0), "GET: {}", String::from_utf8_lossy(&get.stderr));
    let doc = document(&get);
    assert_eq!((&doc["status"], &doc["body"]), (&json!(200), &json!("rmt export")), "{doc}");
    assert!(doc["contentType"].as_str().is_some_and(|text| text.starts_with("text/plain")), "{doc}");

    let post = ["route", "POST", "/api/rmt/export", "--body", r#"{"a":1}"#, "--content-type", "application/json", "--json"];
    let refused = run(&mut env_remote(&app, home.path(), &reader, &post));
    assert_eq!((refused.status.code(), document(&refused)["error"]["code"].as_str()), (Some(5), Some("insufficient_scope")));

    let both = app.scoped_token("ann", &["read", "write"]);
    let passed = run(&mut env_remote(&app, home.path(), &both, &post));
    assert_eq!(passed.status.code(), Some(0), "POST with read+write: {}", String::from_utf8_lossy(&passed.stderr));
    let doc = document(&passed);
    assert_eq!((&doc["status"], &doc["body"]), (&json!(200), &json!({"got": r#"{"a":1}"#})), "{doc}");
}
