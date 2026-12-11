//! The site of a dev session in memory (spec 9 and 13): the files of the last good build, the stylesheet, the files of
//! `public/`, the last patches and lazy chunks, and the page.
//!
//! A request path is looked up by the key of [`lookup_key`] and is never joined to a directory. Each response has
//! `Cache-Control: no-store` (a dev file name is not a hash of its bytes) and the headers of [`protect`]
//! (`Cross-Origin-Resource-Policy: same-origin`, `X-Content-Type-Options: nosniff`), and no response has an
//! `Access-Control-Allow-Origin` header (spec 17).
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::Arc,
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use ferrobase_build::{
    BuildError,
    dev::{DevOutput, DevStylesheet, dev_index_html, dev_shell_html},
    one_artifact_stub, public_files,
};

use super::{frames::KEPT_PATCHES, guard::protect};
use crate::static_files::{content_type, is_page_request, lookup_key, not_found, stub_response};

/// The path below which the site serves the kept patches and lazy chunks, by their file names.
pub const PAYLOAD_PATH: &str = "/__ferrobase/dev/payload/";

/// The build number of the shell page of a start, before the first good build.
const FIRST_BUILD: u64 = 1;

const HTML: &str = "text/html; charset=utf-8";

/// The bytes of a file and its content type.
type File = (Bytes, &'static str);

/// A patch or a lazy chunk, and its map.
struct Payload {
    file: String,
    code: Bytes,
    map: Option<(String, Bytes)>,
}

/// The site of one dev session.
pub struct DevSite {
    session: String,
    /// The files of the last good build, by `assets/<name>`.
    files: HashMap<String, File>,
    /// The stylesheet, its map and its `url()` assets, by `assets/<name>`.
    style: HashMap<String, File>,
    /// The files of `public/` as the last good read found them, by their path in the output.
    public: HashMap<String, File>,
    /// The last [`KEPT_PATCHES`] payloads, the oldest first.
    payloads: VecDeque<Payload>,
    /// The entry of the last good build; `None` before the first.
    entry: Option<String>,
    /// The `href` of the stylesheet, `/assets/<name>`.
    stylesheet: Option<String>,
    /// The page: the index of the last good build, or the shell page before the first.
    html: Bytes,
}

impl DevSite {
    /// The site of a start: the shell page (with build number 1) for each page path until `set_build`.
    #[must_use]
    pub fn new(session: &str) -> DevSite {
        DevSite {
            session: session.to_string(),
            files: HashMap::new(),
            style: HashMap::new(),
            public: HashMap::new(),
            payloads: VecDeque::new(),
            entry: None,
            stylesheet: None,
            html: Bytes::from(dev_shell_html(session, FIRST_BUILD)),
        }
    }

    /// The files of a good build replace those of the build before; the page gets the entry, the stylesheet, the
    /// session and `build`. The kept payloads stay: a page of the build before can still ask for its patch.
    pub fn set_build(&mut self, output: &DevOutput, stylesheet: Option<&DevStylesheet>, build: u64) {
        // The site holds the output's own bytes (a count of their holders goes up), not a copy.
        self.files =
            output.files.iter().map(|(path, bytes)| (path.clone(), (Bytes::from_owner(Arc::clone(bytes)), content_type(path)))).collect();
        self.entry = Some(output.entry.clone());
        self.set_stylesheet(stylesheet, build);
    }

    /// Only the stylesheet and the page change.
    pub fn set_stylesheet(&mut self, stylesheet: Option<&DevStylesheet>, build: u64) {
        self.style.clear();
        self.stylesheet = None;
        if let Some(sheet) = stylesheet {
            let path = format!("assets/{}", sheet.name);
            self.style.insert(path.clone(), file(&path, &sheet.code));
            if let Some((name, map)) = &sheet.map {
                let path = format!("assets/{name}");
                self.style.insert(path.clone(), file(&path, map));
            }
            for (path, bytes) in &sheet.assets {
                self.style.insert(path.clone(), file(path, bytes));
            }
            self.stylesheet = Some(format!("/{path}"));
        }
        let html = match &self.entry {
            Some(entry) => dev_index_html(entry, self.stylesheet.as_deref(), &self.session, build),
            None => dev_shell_html(&self.session, build),
        };
        self.html = Bytes::from(html);
    }

    /// Reads `<app>/public` again, with the rules of the web build. A read that fails keeps the files of the last good
    /// read.
    ///
    /// # Errors
    ///
    /// The errors of [`public_files`], and a file that cannot be read (`BuildError::Public`).
    pub fn read_public(&mut self, app: &Path) -> Result<(), BuildError> {
        let mut public = HashMap::new();
        for (path, source) in public_files(app)? {
            let bytes = std::fs::read(&source)
                .map_err(|e| BuildError::Public { path: path.clone(), reason: format!("cannot read the file: {e}") })?;
            let content_type = content_type(&path);
            public.insert(path, (Bytes::from(bytes), content_type));
        }
        self.public = public;
        Ok(())
    }

    /// Keeps a patch or a lazy chunk (and its map: the file name and the text) for `/__ferrobase/dev/payload/<file>`.
    /// A name that is kept already is replaced. The oldest goes when there are more than [`KEPT_PATCHES`].
    pub fn add_payload(&mut self, file: &str, code: &str, map: Option<(&str, &str)>) {
        self.payloads.retain(|payload| payload.file != file);
        self.payloads.push_back(Payload {
            file: file.to_string(),
            code: Bytes::copy_from_slice(code.as_bytes()),
            map: map.map(|(name, text)| (name.to_string(), Bytes::copy_from_slice(text.as_bytes()))),
        });
        while self.payloads.len() > KEPT_PATCHES {
            self.payloads.pop_front();
        }
    }

    /// GET and HEAD. Each response has `Cache-Control: no-store`, `Cross-Origin-Resource-Policy: same-origin` and
    /// `X-Content-Type-Options: nosniff`, and none has an `Access-Control-Allow-Origin` header.
    pub fn respond(&self, method: &Method, path: &str, headers: &HeaderMap) -> Response {
        let mut response = self.answer(method, path, headers);
        let out = response.headers_mut();
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        protect(out);
        response
    }

    fn answer(&self, method: &Method, path: &str, headers: &HeaderMap) -> Response {
        if method != Method::GET && method != Method::HEAD {
            return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD")]).into_response();
        }
        let head = method == Method::HEAD;
        // A payload that is not kept is 404, never the page: the page then reloads (spec 16).
        if let Some(rest) = path.strip_prefix(PAYLOAD_PATH) {
            return self.payload(rest).map_or_else(not_found, |found| send(&found, head));
        }
        let Some(key) = lookup_key(path) else {
            return not_found();
        };
        if key == "index.html" {
            return send(&(self.html.clone(), HTML), head);
        }
        if let Some(found) = self.files.get(&key).or_else(|| self.style.get(&key)).or_else(|| self.public.get(&key)) {
            return send(found, head);
        }
        if let Some(stub) = one_artifact_stub(path) {
            return stub_response(stub, head);
        }
        if is_page_request(&key, headers) {
            return send(&(self.html.clone(), HTML), head);
        }
        not_found()
    }

    /// The kept payload or map whose file name is `name` (one part of a path, percent-encoded as in a URL).
    fn payload(&self, name: &str) -> Option<File> {
        if name.is_empty() || name.ends_with('/') {
            return None;
        }
        let name = lookup_key(&format!("/{name}")).filter(|name| !name.contains('/'))?;
        self.payloads.iter().find_map(|payload| {
            if payload.file == name {
                return Some((payload.code.clone(), content_type(&name)));
            }
            payload.map.as_ref().filter(|(map, _)| *map == name).map(|(_, text)| (text.clone(), content_type(&name)))
        })
    }
}

/// A file of the site, with the content type of its path.
fn file(path: &str, bytes: &[u8]) -> File {
    (Bytes::copy_from_slice(bytes), content_type(path))
}

/// A 200 with the bytes of `file`, or with no body for a HEAD. The content type is one of the fixed texts of
/// `static_files::content_type` or [`HTML`], which are valid header values.
fn send((bytes, content_type): &File, head: bool) -> Response {
    let headers =
        [(header::CONTENT_TYPE, HeaderValue::from_static(content_type)), (header::CONTENT_LENGTH, HeaderValue::from(bytes.len()))];
    let body = if head { Body::empty() } else { Body::from(bytes.clone()) };
    (headers, body).into_response()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use axum::{
        http::{HeaderMap, HeaderValue, Method, StatusCode, header},
        response::Response,
    };
    use ferrobase_build::dev::{DevOutput, DevStylesheet};

    use super::*;
    use crate::dev::frames::KEPT_PATCHES;

    const PAYLOAD: &str = "/__ferrobase/dev/payload/";

    fn output(files: &[(&str, &str)]) -> DevOutput {
        DevOutput {
            files: files.iter().map(|(path, text)| ((*path).to_string(), std::sync::Arc::from(text.as_bytes()))).collect(),
            entry: "assets/entry.js".into(),
            css_files: Vec::new(),
        }
    }

    /// Task 21 follow-up: the site holds the bytes of the build's output, not a copy, so a build is in memory once.
    #[test]
    fn the_site_shares_the_bytes_of_the_build() {
        let output = output(&[("assets/entry.js", "entry code"), ("assets/entry.js.map", "{}")]);
        let mut site = DevSite::new("s1");
        site.set_build(&output, None, 2);
        for (path, bytes) in &output.files {
            let (held, _) = &site.files[path];
            assert_eq!(held.as_ptr(), bytes.as_ptr(), "{path} is a copy");
            assert_eq!(held.len(), bytes.len(), "{path}");
        }
    }

    fn stylesheet(name: &str, rule: &str) -> DevStylesheet {
        DevStylesheet {
            name: name.into(),
            code: rule.as_bytes().to_vec(),
            map: Some((format!("{name}.map"), b"{\"version\":3}".to_vec())),
            assets: BTreeMap::from([("assets/logo-1.png".to_string(), b"png".to_vec())]),
            read: Vec::new(),
            scan_dirs: Vec::new(),
            warnings: Vec::new(),
        }
    }

    fn html_accept() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static("text/html,application/xhtml+xml"));
        headers
    }

    fn get(site: &DevSite, path: &str) -> Response {
        site.respond(&Method::GET, path, &html_accept())
    }

    async fn text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn ok_text(site: &DevSite, path: &str) -> String {
        let response = get(site, path);
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        text(response).await
    }

    fn status(site: &DevSite, path: &str) -> StatusCode {
        get(site, path).status()
    }

    fn content_type(response: &Response) -> &str {
        response.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("")
    }

    fn built() -> DevSite {
        let mut site = DevSite::new("s1");
        site.set_build(
            &output(&[
                ("assets/entry.js", "entry code"),
                ("assets/entry.js.map", "{\"version\":3,\"sources\":[\"app/index.tsx\"]}"),
                ("assets/chunk-rolldown-runtime.js", "runtime code"),
            ]),
            Some(&stylesheet("app-0123456789abcdef.css", ".a{color:red}")),
            2,
        );
        site
    }

    #[tokio::test]
    async fn before_a_build_each_page_path_is_the_shell_page() {
        let site = DevSite::new("s1");
        for path in ["/", "/notes/7", "/index.html"] {
            let response = get(&site, path);
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(content_type(&response), "text/html; charset=utf-8", "{path}");
            assert_eq!(text(response).await, ferrobase_build::dev::dev_shell_html("s1", 1), "{path}");
        }
        assert_eq!(status(&site, "/assets/x.js"), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, "/assets/entry.js"), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_build_serves_its_files_and_the_index_for_a_page_path() {
        let site = built();
        let entry = get(&site, "/assets/entry.js");
        assert_eq!(content_type(&entry), "text/javascript; charset=utf-8");
        assert_eq!(text(entry).await, "entry code");
        let map = get(&site, "/assets/entry.js.map");
        assert_eq!(content_type(&map), "application/json; charset=utf-8");
        assert!(text(map).await.contains("app/index.tsx"));
        assert_eq!(ok_text(&site, "/assets/chunk-rolldown-runtime.js").await, "runtime code");
        let sheet = get(&site, "/assets/app-0123456789abcdef.css");
        assert_eq!(content_type(&sheet), "text/css; charset=utf-8");
        assert_eq!(text(sheet).await, ".a{color:red}");
        assert_eq!(ok_text(&site, "/assets/app-0123456789abcdef.css.map").await, "{\"version\":3}");
        assert_eq!(ok_text(&site, "/assets/logo-1.png").await, "png");

        let index = ferrobase_build::dev::dev_index_html("assets/entry.js", Some("/assets/app-0123456789abcdef.css"), "s1", 2);
        assert!(index.contains(r#"src="/assets/entry.js""#), "{index}");
        for path in ["/", "/notes/7", "/notes/7/", "/index.html"] {
            assert_eq!(ok_text(&site, path).await, index, "{path}");
        }
        // A page path with no `Accept` header is a page too (`*/*`).
        assert_eq!(text(site.respond(&Method::GET, "/notes", &HeaderMap::new())).await, index);

        assert_eq!(status(&site, "/assets/nope.js"), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, "/assets/notes"), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, "/missing.png"), StatusCode::NOT_FOUND);

        for path in ["/assets/notes__x_7_42_preload.js", "/assets/notes_42_preload_css.js", "/assets/notes_7_42_vxrn_loader.js"] {
            let stub = get(&site, path);
            assert_eq!(content_type(&stub), "text/javascript; charset=utf-8", "{path}");
            assert_eq!(text(stub).await, ferrobase_build::one_artifact_stub(path).unwrap(), "{path}");
        }
    }

    #[tokio::test]
    async fn a_head_has_the_length_and_no_body() {
        let site = built();
        let response = site.respond(&Method::HEAD, "/assets/entry.js", &HeaderMap::new());
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get(header::CONTENT_LENGTH).map(HeaderValue::as_bytes), Some(&b"10"[..]));
        assert_eq!(text(response).await, "");
        let page = site.respond(&Method::HEAD, "/notes/7", &html_accept());
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(text(page).await, "");
    }

    #[tokio::test]
    async fn a_new_build_removes_the_files_of_the_old_one() {
        let mut site = DevSite::new("s1");
        site.set_build(&output(&[("assets/entry.js", "one"), ("assets/old.js", "old")]), Some(&stylesheet("app-1.css", ".a{}")), 2);
        assert_eq!(ok_text(&site, "/assets/old.js").await, "old");
        site.set_build(&output(&[("assets/entry.js", "two")]), None, 3);
        assert_eq!(ok_text(&site, "/assets/entry.js").await, "two");
        for path in ["/assets/old.js", "/assets/app-1.css", "/assets/app-1.css.map", "/assets/logo-1.png"] {
            assert_eq!(status(&site, path), StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(ok_text(&site, "/").await, ferrobase_build::dev::dev_index_html("assets/entry.js", None, "s1", 3));
    }

    #[tokio::test]
    async fn a_new_stylesheet_replaces_the_old_one_and_keeps_the_build() {
        let mut site = built();
        site.set_stylesheet(Some(&stylesheet("app-2.css", ".a{color:blue}")), 3);
        assert_eq!(ok_text(&site, "/assets/app-2.css").await, ".a{color:blue}");
        assert_eq!(status(&site, "/assets/app-0123456789abcdef.css"), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, "/assets/entry.js").await, "entry code");
        assert_eq!(ok_text(&site, "/").await, ferrobase_build::dev::dev_index_html("assets/entry.js", Some("/assets/app-2.css"), "s1", 3));
        site.set_stylesheet(None, 4);
        assert_eq!(status(&site, "/assets/app-2.css"), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, "/").await, ferrobase_build::dev::dev_index_html("assets/entry.js", None, "s1", 4));
    }

    #[tokio::test]
    async fn a_public_file_is_served_with_its_bytes_from_disk_at_the_time_of_the_read() {
        let app = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(app.path().join("public/.well-known")).unwrap();
        std::fs::write(app.path().join("public/logo.png"), "one").unwrap();
        std::fs::write(app.path().join("public/.well-known/x"), "known").unwrap();
        let mut site = DevSite::new("s1");
        site.read_public(app.path()).unwrap();
        // Before a build too.
        let logo = get(&site, "/logo.png");
        assert_eq!(content_type(&logo), "image/png");
        assert_eq!(text(logo).await, "one");
        site.set_build(&output(&[("assets/entry.js", "e")]), None, 2);
        assert_eq!(ok_text(&site, "/.well-known/x").await, "known");

        std::fs::write(app.path().join("public/logo.png"), "two").unwrap();
        assert_eq!(ok_text(&site, "/logo.png").await, "one");
        site.read_public(app.path()).unwrap();
        assert_eq!(ok_text(&site, "/logo.png").await, "two");

        std::fs::remove_file(app.path().join("public/logo.png")).unwrap();
        site.read_public(app.path()).unwrap();
        assert_eq!(status(&site, "/logo.png"), StatusCode::NOT_FOUND);

        // A read that fails keeps the files of the last good read.
        std::fs::write(app.path().join("public/index.html"), "x").unwrap();
        assert!(matches!(site.read_public(app.path()), Err(ferrobase_build::BuildError::Public { .. })));
        assert_eq!(ok_text(&site, "/.well-known/x").await, "known");
    }

    #[tokio::test]
    async fn a_payload_and_its_map_are_served_by_name() {
        let mut site = built();
        site.add_payload("hmr_patch_1.js", "patch code", Some(("hmr_patch_1.js.map", "{\"version\":3}")));
        site.add_payload("lazy_compile_1.js", "lazy code", None);
        let patch = get(&site, &format!("{PAYLOAD}hmr_patch_1.js"));
        assert_eq!(content_type(&patch), "text/javascript; charset=utf-8");
        assert_eq!(text(patch).await, "patch code");
        let map = get(&site, &format!("{PAYLOAD}hmr_patch_1.js.map"));
        assert_eq!(content_type(&map), "application/json; charset=utf-8");
        assert_eq!(text(map).await, "{\"version\":3}");
        assert_eq!(ok_text(&site, &format!("{PAYLOAD}lazy_compile_1.js")).await, "lazy code");
        assert_eq!(status(&site, &format!("{PAYLOAD}lazy_compile_1.js.map")), StatusCode::NOT_FOUND);
        // A payload is not a file of the build, and a file of the build is not a payload.
        assert_eq!(status(&site, "/assets/hmr_patch_1.js"), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, &format!("{PAYLOAD}entry.js")), StatusCode::NOT_FOUND);
        // A name that the server does not keep is 404, never the page.
        assert_eq!(status(&site, &format!("{PAYLOAD}hmr_patch_9")), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, PAYLOAD), StatusCode::NOT_FOUND);
        // A new build keeps the payloads: a page of the build before can still ask for its patch.
        site.set_build(&output(&[("assets/entry.js", "e")]), None, 3);
        assert_eq!(ok_text(&site, &format!("{PAYLOAD}hmr_patch_1.js")).await, "patch code");
    }

    #[tokio::test]
    async fn the_65th_patch_drops_the_first() {
        let mut site = DevSite::new("s1");
        for n in 1..=KEPT_PATCHES + 1 {
            let name = format!("hmr_patch_{n}.js");
            site.add_payload(&name, &format!("patch {n}"), Some((&format!("{name}.map"), "{}")));
        }
        assert_eq!(status(&site, &format!("{PAYLOAD}hmr_patch_1.js")), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, &format!("{PAYLOAD}hmr_patch_1.js.map")), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, &format!("{PAYLOAD}hmr_patch_2.js")).await, "patch 2");
        assert_eq!(ok_text(&site, &format!("{PAYLOAD}hmr_patch_2.js.map")).await, "{}");
        assert_eq!(ok_text(&site, &format!("{PAYLOAD}hmr_patch_65.js")).await, "patch 65");
    }

    #[tokio::test]
    async fn a_payload_added_again_by_its_name_replaces_the_old_one() {
        let mut site = DevSite::new("s1");
        site.add_payload("hmr_patch_1.js", "old", Some(("hmr_patch_1.js.map", "{}")));
        for n in 2..=KEPT_PATCHES {
            site.add_payload(&format!("hmr_patch_{n}.js"), "x", None);
        }
        site.add_payload("hmr_patch_1.js", "new", None);
        assert_eq!(ok_text(&site, &format!("{PAYLOAD}hmr_patch_1.js")).await, "new");
        assert_eq!(status(&site, &format!("{PAYLOAD}hmr_patch_1.js.map")), StatusCode::NOT_FOUND);
        // The name is one payload, so 64 names are kept.
        assert_eq!(ok_text(&site, &format!("{PAYLOAD}hmr_patch_2.js")).await, "x");
    }

    fn assert_dev_headers(response: &Response, what: &str) {
        let headers = response.headers();
        assert_eq!(headers.get(header::CACHE_CONTROL).map(HeaderValue::as_bytes), Some(&b"no-store"[..]), "{what}");
        assert_eq!(headers.get_all(header::CACHE_CONTROL).iter().count(), 1, "{what}");
        assert_eq!(headers.get(header::X_CONTENT_TYPE_OPTIONS).map(HeaderValue::as_bytes), Some(&b"nosniff"[..]), "{what}");
        // Review of Task 20 (item 1): no page of another origin can take the bytes.
        assert_eq!(headers.get("cross-origin-resource-policy").map(HeaderValue::as_bytes), Some(&b"same-origin"[..]), "{what}");
        assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none(), "{what}");
        assert!(headers.get(header::ETAG).is_none(), "{what}");
    }

    #[test]
    fn each_response_has_no_store_and_nosniff_and_no_cors_header() {
        let mut site = built();
        site.add_payload("hmr_patch_1.js", "p", Some(("hmr_patch_1.js.map", "{}")));
        let mut origin = html_accept();
        origin.insert(header::ORIGIN, HeaderValue::from_static("http://localhost:4320"));
        for (method, path) in [
            (Method::GET, "/assets/entry.js"),
            (Method::GET, "/assets/nope.js"),
            (Method::GET, "/"),
            (Method::GET, "/notes/7"),
            (Method::GET, "/assets/notes_42_preload_css.js"),
            (Method::GET, "/__ferrobase/dev/payload/hmr_patch_1.js"),
            (Method::GET, "/__ferrobase/dev/payload/hmr_patch_1.js.map"),
            (Method::HEAD, "/assets/entry.js"),
            (Method::POST, "/"),
        ] {
            let response = site.respond(&method, path, &origin);
            assert_dev_headers(&response, &format!("{method} {path}"));
        }
        assert_dev_headers(&get(&DevSite::new("s1"), "/"), "the shell page");
    }

    #[test]
    fn a_post_is_405() {
        let site = built();
        for method in [Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS] {
            let response = site.respond(&method, "/", &html_accept());
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
            assert_eq!(response.headers().get(header::ALLOW).map(HeaderValue::as_bytes), Some(&b"GET, HEAD"[..]), "{method}");
        }
        assert_eq!(site.respond(&Method::POST, "/assets/entry.js", &HeaderMap::new()).status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn a_path_with_dot_dot_or_a_nul_is_404() {
        let mut site = built();
        site.add_payload("hmr_patch_1.js", "p", None);
        for path in [
            "/assets/..%2f..%2fx",
            "/assets/../assets/entry.js",
            "/__ferrobase/dev/payload/..%2fentry.js",
            "/__ferrobase/dev/payload/../payload/hmr_patch_1.js",
            "/__ferrobase/dev/payload/%2e%2e",
            "/__ferrobase/dev/payload/x/hmr_patch_1.js",
            "/a%00",
            "/notes/%00",
            "/..",
        ] {
            assert_eq!(status(&site, path), StatusCode::NOT_FOUND, "{path}");
        }
    }
}
