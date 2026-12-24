//! The site of a dev session in memory (spec 9 and 13): the files of the last good build, the stylesheet, the files of
//! `public/`, the last patches and lazy chunks, and the page.
//!
//! A request path is looked up by the key of `lookup_key` and is never joined to a directory. Each response has
//! `Cache-Control: no-store` (a dev file name is not a hash of its bytes) and the headers of [`protect`]
//! (`Cross-Origin-Resource-Policy: same-origin`, `X-Content-Type-Options: nosniff`), and no response has an
//! `Access-Control-Allow-Origin` header (spec 17).
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::Path,
    sync::Arc,
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use ferrobase_build::{
    BuildError,
    dev::{DevOutput, DevStylesheet, PAYLOAD_PATH, REFRESH_PATH, dev_index_html, dev_shell_html, payload_url},
    one_artifact_stub, public_files,
};

use super::{
    frames::{ClientPlatform, KEPT_PATCHES},
    guard::{PublicFile, protect},
    secret::SessionSecret,
};
use crate::static_files::{content_type, is_page_request, lookup_key, not_found, stub_response};

/// The header of the session secret on a request for a payload of a native engine (spec 9 of 5e).
pub const SECRET_HEADER: &str = "x-ferrobase-dev-secret";

/// The paths of the dev server itself: one of them that is no kept file is 404, never the page.
const DEV_PATHS: &str = "__ferrobase";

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

/// The payloads and the build state of the engine of one platform (spec 9 of 5e, ruling R15).
struct EngineSlot {
    /// The number of the engine that runs for this platform ([`payload_url`]`(number, file)`).
    number: u64,
    /// The build number of a native engine: 0 until [`DevSite::set_native_build`]. The web engine's is the page's
    /// ([`DevSite::build`]).
    build: u64,
    /// The last [`KEPT_PATCHES`] patches of this engine, the oldest first.
    patches: VecDeque<Payload>,
    /// The lazy chunks of this engine (web only), each kept for the engine's life (a page can load a route at any
    /// time), by file name.
    lazy: BTreeMap<String, Payload>,
}

impl EngineSlot {
    fn new(number: u64) -> EngineSlot {
        EngineSlot { number, build: 0, patches: VecDeque::new(), lazy: BTreeMap::new() }
    }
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
    /// The engine of each platform that the session runs: the payload URLs of any other engine number are 404.
    engines: BTreeMap<ClientPlatform, EngineSlot>,
    /// The refresh script of the engine (Fast Refresh), at [`REFRESH_PATH`]; the page runs it before the entry.
    refresh: Option<Bytes>,
    /// The entry of the last good build; `None` before the first.
    entry: Option<String>,
    /// The `href` of the stylesheet, `/assets/<name>`.
    stylesheet: Option<String>,
    /// The page: the index of the last good build, or the shell page before the first.
    html: Bytes,
    /// The build number that the page holds.
    build: u64,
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
            engines: BTreeMap::new(),
            refresh: None,
            entry: None,
            stylesheet: None,
            html: Bytes::from(dev_shell_html(session, FIRST_BUILD)),
            build: FIRST_BUILD,
        }
    }

    /// The build number that the page holds: the session gives the same number to the sockets, so a page that loads
    /// says `hello` with the build of the sockets and does not reload again (review of Task 22).
    #[must_use]
    pub fn build(&self) -> u64 {
        self.build
    }

    /// The `href` of the stylesheet (`/assets/<name>`), if the site has one.
    #[must_use]
    pub fn stylesheet(&self) -> Option<&str> {
        self.stylesheet.as_deref()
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

    /// The refresh script of the engine (`DevWeb::refresh_script`), or `None` with no Fast Refresh. The page gets it at
    /// its next `set_build` or `set_stylesheet` (spec 22, the blocker fix of Task 30).
    pub fn set_refresh_script(&mut self, script: Option<&str>) {
        self.refresh = script.map(|script| Bytes::copy_from_slice(script.as_bytes()));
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
            Some(entry) => dev_index_html(entry, self.stylesheet.as_deref(), &self.session, build, self.refresh.is_some()),
            None => dev_shell_html(&self.session, build),
        };
        self.html = Bytes::from(html);
        self.build = build;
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
            let bytes = super::read_for_request(&source)
                .map_err(|e| BuildError::Public { path: path.clone(), reason: format!("cannot read the file: {e}") })?;
            let content_type = content_type(&path);
            public.insert(path, (Bytes::from(bytes), content_type));
        }
        self.public = public;
        Ok(())
    }

    /// A new engine of `platform` (`DevOptions::engine`, or the number that the session gives a native engine): only
    /// the payloads of the old engine of that platform go, and only the URLs of `engine` ([`payload_url`]) are served
    /// for it. The payloads of each other platform stay (spec 9 of 5e). A page of the old engine that asks for a patch
    /// gets 404 and reloads. The session gives each engine its own number from one counter; a number that another
    /// platform holds is refused (Review 14, item 2), so a payload URL names the payload of one engine only.
    pub fn set_engine(&mut self, platform: ClientPlatform, engine: u64) {
        // The engine that runs is no new engine: its payloads stay (review of Task 22 of 5d).
        if self.engines.get(&platform).is_some_and(|slot| slot.number == engine) {
            return;
        }
        if self.engines.iter().any(|(other, slot)| *other != platform && slot.number == engine) {
            tracing::error!(engine, platform = platform.as_str(), "an engine number of another platform is refused");
            return;
        }
        let build = self.engines.get(&platform).map_or(0, |slot| slot.build);
        self.engines.insert(platform, EngineSlot { build, ..EngineSlot::new(engine) });
    }

    /// Keeps a patch of the engine of `platform` (and its map: the file name and the text) for its [`payload_url`]. A
    /// name that is kept already is replaced. The oldest goes when the engine has more than [`KEPT_PATCHES`]; a page
    /// that asks for it reloads. A patch of a native platform is served only to a request with the header
    /// [`SECRET_HEADER`] (spec 9 of 5e). A platform with no engine ([`DevSite::set_engine`]) keeps nothing: no URL
    /// could name the patch.
    pub fn add_patch(&mut self, platform: ClientPlatform, file: &str, code: &str, map: Option<(&str, &str)>) {
        let Some(slot) = self.engines.get_mut(&platform) else { return };
        slot.patches.retain(|patch| patch.file != file);
        slot.patches.push_back(payload(file, code, map));
        while slot.patches.len() > KEPT_PATCHES {
            slot.patches.pop_front();
        }
    }

    /// The build number of the engine of `platform`: the page's for `Web`; `None` for a native platform with no
    /// engine.
    #[must_use]
    pub fn build_of(&self, platform: ClientPlatform) -> Option<u64> {
        match platform {
            ClientPlatform::Web => Some(self.build),
            native => self.engines.get(&native).map(|slot| slot.build),
        }
    }

    /// Sets the build number of the native engine of `platform`. The web number comes from `set_build` and
    /// `set_stylesheet`, so `Web` changes nothing here; nor does a platform with no engine.
    pub fn set_native_build(&mut self, platform: ClientPlatform, build: u64) {
        if platform == ClientPlatform::Web {
            return;
        }
        if let Some(slot) = self.engines.get_mut(&platform) {
            slot.build = build;
        }
    }

    /// Keeps a lazy chunk of the web engine (and its map) for its [`payload_url`] until `remove_lazy_chunk` or the next
    /// web engine. A name that is kept already is replaced (a page that gets a shared chunk, `DevWeb::lazy`). With no
    /// web engine nothing is kept: no URL could name it.
    pub fn add_lazy_chunk(&mut self, file: &str, code: &str, map: Option<(&str, &str)>) {
        if let Some(slot) = self.engines.get_mut(&ClientPlatform::Web) {
            slot.lazy.insert(file.to_string(), payload(file, code, map));
        }
    }

    /// Stops serving the lazy chunk `file` and its map: no page holds it (`DevWeb::remove_client`).
    pub fn remove_lazy_chunk(&mut self, file: &str) {
        if let Some(slot) = self.engines.get_mut(&ClientPlatform::Web) {
            slot.lazy.remove(file);
        }
    }

    /// The lazy chunks of the web engine that the site serves.
    fn lazy_chunks(&self) -> impl Iterator<Item = &Payload> {
        self.engines.get(&ClientPlatform::Web).into_iter().flat_map(|slot| slot.lazy.values())
    }

    /// The count of the lazy chunks that the site serves.
    #[must_use]
    pub fn lazy_chunk_count(&self) -> usize {
        self.lazy_chunks().count()
    }

    /// The bytes of the code and the maps of the lazy chunks that the site serves.
    #[must_use]
    pub fn lazy_chunk_bytes(&self) -> usize {
        self.lazy_chunks().map(|chunk| chunk.code.len() + chunk.map.as_ref().map_or(0, |(_, map)| map.len())).sum()
    }

    /// GET and HEAD of `uri` (its query is not part of the path). A payload of a native engine needs `secret` in the
    /// header [`SECRET_HEADER`]: else 403, before the file is looked up. Each response has `Cache-Control: no-store`,
    /// `Cross-Origin-Resource-Policy: same-origin` and `X-Content-Type-Options: nosniff`, and none has an
    /// `Access-Control-Allow-Origin` header. The layer of the router removes the resource policy from a file of
    /// `public/` ([`DevSite::is_public_file`], G117).
    pub fn respond(&self, method: &Method, uri: &Uri, headers: &HeaderMap, secret: &SessionSecret) -> Response {
        let mut response = self.answer(method, uri.path(), headers, secret);
        let out = response.headers_mut();
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        protect(out);
        if (method == Method::GET || method == Method::HEAD) && self.is_public_file(uri.path()) {
            response.extensions_mut().insert(PublicFile);
        }
        response
    }

    fn answer(&self, method: &Method, path: &str, headers: &HeaderMap, secret: &SessionSecret) -> Response {
        if method != Method::GET && method != Method::HEAD {
            return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD")]).into_response();
        }
        let head = method == Method::HEAD;
        // A payload that is not kept is 404, never the page: the page then reloads (spec 16).
        if path.starts_with(PAYLOAD_PATH) {
            return match self.payload(path, headers, secret) {
                Ok(found) => send(&found, head),
                Err(StatusCode::FORBIDDEN) => StatusCode::FORBIDDEN.into_response(),
                Err(_) => not_found(),
            };
        }
        if path == REFRESH_PATH {
            return self.refresh.as_ref().map_or_else(not_found, |code| send(&(code.clone(), content_type(path)), head));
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
        // The dev build defines `NODE_ENV` as `development`, and One's client then asks for each loader under
        // `/_one/assets/` (`getLoaderPath` of One's `utils/cleanUrl`), not under `/assets/` as in production.
        if let Some(stub) = one_artifact_stub(path.strip_prefix("/_one").filter(|rest| rest.starts_with("/assets/")).unwrap_or(path)) {
            return stub_response(stub, head);
        }
        let dev_path = key == DEV_PATHS || key.starts_with(&format!("{DEV_PATHS}/"));
        if !dev_path && is_page_request(&key, headers) {
            return send(&(self.html.clone(), HTML), head);
        }
        not_found()
    }

    /// True when [`DevSite::respond`] answers `path` with a file of `public/`: the lookup of `answer`, where the page
    /// and a built file of the same key come first. The layer of the router then answers it as `serve` does (G117). A
    /// path of a route of the dev router (`/api/`, `/ws`, the dev paths) is never a file of the site: the router sends
    /// it to its route before the site.
    #[must_use]
    pub fn is_public_file(&self, path: &str) -> bool {
        if path.starts_with(PAYLOAD_PATH) || path == REFRESH_PATH {
            return false;
        }
        lookup_key(path).is_some_and(|key| {
            let first = key.split('/').next().unwrap_or_default();
            first != "api"
                && key != "ws"
                && first != DEV_PATHS
                && key != "index.html"
                && !self.files.contains_key(&key)
                && !self.style.contains_key(&key)
                && self.public.contains_key(&key)
        })
    }

    /// True when `path` is under the payload URL of the web engine: a LAN listener refuses it (it serves phones only).
    pub fn is_web_payload(&self, path: &str) -> bool {
        self.engines.iter().any(|(platform, slot)| *platform == ClientPlatform::Web && path.starts_with(&payload_url(slot.number, "")))
    }

    /// The kept payload or map whose URL is `path`: the [`payload_url`] of the engine of a platform, with a name of one
    /// part (percent-encoded as in a URL). `Err(FORBIDDEN)` for a path of a native engine with no secret or a wrong
    /// one, before the name is read (a wrong secret cannot learn which files exist); `Err(NOT_FOUND)` for any other
    /// path that names no kept file.
    fn payload(&self, path: &str, headers: &HeaderMap, secret: &SessionSecret) -> Result<File, StatusCode> {
        // `set_engine` gives each number to one platform only: one slot owns the path.
        let Some((platform, slot, name)) =
            self.engines.iter().find_map(|(platform, slot)| Some((*platform, slot, path.strip_prefix(&payload_url(slot.number, ""))?)))
        else {
            return Err(StatusCode::NOT_FOUND);
        };
        if platform.native().is_some() && !has_secret(headers, secret) {
            return Err(StatusCode::FORBIDDEN);
        }
        if name.is_empty() || name.ends_with('/') {
            return Err(StatusCode::NOT_FOUND);
        }
        let name = lookup_key(&format!("/{name}")).filter(|name| !name.contains('/')).ok_or(StatusCode::NOT_FOUND)?;
        slot.patches
            .iter()
            .chain(slot.lazy.values())
            .find_map(|payload| {
                if payload.file == name {
                    return Some((payload.code.clone(), content_type(&name)));
                }
                payload.map.as_ref().filter(|(map, _)| *map == name).map(|(_, text)| (text.clone(), content_type(&name)))
            })
            .ok_or(StatusCode::NOT_FOUND)
    }
}

/// Whether `headers` have exactly one [`SECRET_HEADER`], and it is `secret`. Two values are refused, also when one of
/// them is the secret: a proxy or a client that adds a value must not make a request pass.
fn has_secret(headers: &HeaderMap, secret: &SessionSecret) -> bool {
    let mut values = headers.get_all(SECRET_HEADER).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().is_ok_and(|value| secret.matches(value)),
        _ => false,
    }
}

/// A patch or a lazy chunk, with its map (the file name and the text).
fn payload(file: &str, code: &str, map: Option<(&str, &str)>) -> Payload {
    Payload {
        file: file.to_string(),
        code: Bytes::copy_from_slice(code.as_bytes()),
        map: map.map(|(name, text)| (name.to_string(), Bytes::copy_from_slice(text.as_bytes()))),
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

    fn uri(path: &str) -> Uri {
        path.parse().unwrap()
    }

    /// The secret of the session of these tests.
    static SECRET: std::sync::LazyLock<SessionSecret> = std::sync::LazyLock::new(|| SessionSecret::new().unwrap());

    fn respond_to(site: &DevSite, method: &Method, uri: &Uri, headers: &HeaderMap) -> Response {
        site.respond(method, uri, headers, &SECRET)
    }

    fn get(site: &DevSite, path: &str) -> Response {
        respond_to(site, &Method::GET, &uri(path), &html_accept())
    }

    /// A GET of `path` with the values of `X-Ferrobase-Dev-Secret` in `secrets`.
    fn get_with(site: &DevSite, path: &str, secrets: &[&str]) -> Response {
        let mut headers = HeaderMap::new();
        for secret in secrets {
            headers.append(SECRET_HEADER, HeaderValue::from_str(secret).unwrap());
        }
        respond_to(site, &Method::GET, &uri(path), &headers)
    }

    /// A GET of `path` with the session secret.
    fn get_native(site: &DevSite, path: &str) -> Response {
        get_with(site, path, &[SECRET.expose()])
    }

    /// The site of the tests of the engines: engine 1 is `Web`, 2 is `Ios`, 3 is `Android`, and each has the patch
    /// `hmr_patch_1.js` with its own text.
    fn three_engines() -> DevSite {
        let mut site = DevSite::new("s1");
        for (platform, engine) in [(ClientPlatform::Web, 1), (ClientPlatform::Ios, 2), (ClientPlatform::Android, 3)] {
            site.set_engine(platform, engine);
            site.add_patch(platform, "hmr_patch_1.js", &format!("{} patch", platform.as_str()), Some(("hmr_patch_1.js.map", "{}")));
        }
        site
    }

    /// Spec 9: a payload of a native engine needs the session secret, and a request with no secret or a wrong one gets
    /// 403 before the file is looked up (a wrong secret cannot learn which files exist).
    #[tokio::test]
    async fn a_native_payload_needs_the_secret() {
        let site = three_engines();
        for engine in [2, 3] {
            for path in [at(engine, "hmr_patch_1.js"), at(engine, "hmr_patch_1.js.map"), at(engine, "hmr_patch_9.js"), at(engine, "")] {
                assert_eq!(get(&site, &path).status(), StatusCode::FORBIDDEN, "{path} with no secret");
                for wrong in ["", "x", &SECRET.expose()[1..], &format!("{} ", SECRET.expose()), &SECRET.expose().to_uppercase()] {
                    assert_eq!(get_with(&site, &path, &[wrong]).status(), StatusCode::FORBIDDEN, "{path} with {wrong:?}");
                }
            }
            let patch = get_native(&site, &at(engine, "hmr_patch_1.js"));
            assert_eq!(patch.status(), StatusCode::OK);
            assert_dev_headers(&patch, "a native patch");
            let platform = if engine == 2 { "ios" } else { "android" };
            assert_eq!(text(patch).await, format!("{platform} patch"));
            assert_eq!(text(get_native(&site, &at(engine, "hmr_patch_1.js.map"))).await, "{}");
            assert_eq!(get_native(&site, &at(engine, "hmr_patch_9.js")).status(), StatusCode::NOT_FOUND);
            // A HEAD is a read too.
            let head = respond_to(&site, &Method::HEAD, &uri(&at(engine, "hmr_patch_1.js")), &HeaderMap::new());
            assert_eq!(head.status(), StatusCode::FORBIDDEN);
        }
        // A header value that is not text is no secret.
        let mut headers = HeaderMap::new();
        headers.insert(SECRET_HEADER, HeaderValue::from_bytes(b"\xff").unwrap());
        assert_eq!(respond_to(&site, &Method::GET, &uri(&at(2, "hmr_patch_1.js")), &headers).status(), StatusCode::FORBIDDEN);
    }

    /// Spec 9: a web payload needs no secret (a page cannot hold one), and a secret changes nothing for it.
    #[tokio::test]
    async fn a_web_payload_needs_no_secret() {
        let site = three_engines();
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_1.js")).await, "web patch");
        assert_eq!(text(get_native(&site, &at(1, "hmr_patch_1.js"))).await, "web patch");
        assert_eq!(text(get_with(&site, &at(1, "hmr_patch_1.js"), &["wrong"])).await, "web patch");
        assert_eq!(status(&site, &at(1, "hmr_patch_9.js")), StatusCode::NOT_FOUND);
        // The engine number of no engine is 404 with or without a secret.
        assert_eq!(status(&site, &at(7, "hmr_patch_1.js")), StatusCode::NOT_FOUND);
        assert_eq!(get_native(&site, &at(7, "hmr_patch_1.js")).status(), StatusCode::NOT_FOUND);
    }

    /// Two values of the secret header are refused, also when one of them is the secret.
    #[test]
    fn two_secret_headers_are_refused() {
        let site = three_engines();
        let secret = SECRET.expose();
        for pair in [[secret, secret], [secret, "x"], ["x", secret]] {
            assert_eq!(get_with(&site, &at(2, "hmr_patch_1.js"), &pair).status(), StatusCode::FORBIDDEN, "{pair:?}");
        }
    }

    /// Review focus 5, and H3 of the pre-flight review: each engine keeps its own payloads, and one file name of two
    /// engines is two payloads.
    #[tokio::test]
    async fn a_web_patch_and_a_native_patch_are_both_served() {
        let site = three_engines();
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_1.js")).await, "web patch");
        assert_eq!(text(get_native(&site, &at(2, "hmr_patch_1.js"))).await, "ios patch");
        assert_eq!(text(get_native(&site, &at(3, "hmr_patch_1.js"))).await, "android patch");
    }

    /// Review 14, item 2: an engine number that another platform holds is refused, so a payload URL reaches only the slot
    /// that owns its number (the session gives the numbers from one counter, so they never collide).
    #[tokio::test]
    async fn an_engine_number_of_another_platform_is_refused() {
        let mut site = three_engines();
        site.set_engine(ClientPlatform::Android, 1);
        site.add_patch(ClientPlatform::Android, "hmr_patch_9.js", "android 9", None);
        // Android keeps its own number and payloads; payload 1 is the web engine's, which needs no secret.
        assert_eq!(text(get_native(&site, &at(3, "hmr_patch_1.js"))).await, "android patch");
        assert_eq!(text(get_native(&site, &at(3, "hmr_patch_9.js"))).await, "android 9");
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_1.js")).await, "web patch");
        assert_eq!(status(&site, &at(1, "hmr_patch_9.js")), StatusCode::NOT_FOUND);
        assert_eq!(site.build_of(ClientPlatform::Android), Some(0));
    }

    /// Spec 9: a new engine of a platform (a Config change) replaces only the payloads of that platform.
    #[tokio::test]
    async fn a_new_native_engine_keeps_the_web_patches() {
        let mut site = three_engines();
        site.set_engine(ClientPlatform::Ios, 4);
        assert_eq!(get_native(&site, &at(2, "hmr_patch_1.js")).status(), StatusCode::NOT_FOUND);
        assert_eq!(get_native(&site, &at(4, "hmr_patch_1.js")).status(), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_1.js")).await, "web patch");
        assert_eq!(text(get_native(&site, &at(3, "hmr_patch_1.js"))).await, "android patch");
        // The new iOS engine is a native engine: its payloads need the secret.
        site.add_patch(ClientPlatform::Ios, "hmr_patch_1.js", "new ios", None);
        assert_eq!(get(&site, &at(4, "hmr_patch_1.js")).status(), StatusCode::FORBIDDEN);
        assert_eq!(text(get_native(&site, &at(4, "hmr_patch_1.js"))).await, "new ios");
    }

    /// The reverse of `a_new_native_engine_keeps_the_web_patches`.
    #[tokio::test]
    async fn a_new_web_engine_keeps_the_native_patches() {
        let mut site = three_engines();
        site.add_lazy_chunk("lazy_compile_0.js", "lazy", None);
        site.set_engine(ClientPlatform::Web, 5);
        for path in [at(1, "hmr_patch_1.js"), at(1, "lazy_compile_0.js"), at(5, "hmr_patch_1.js"), at(5, "lazy_compile_0.js")] {
            assert_eq!(status(&site, &path), StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(text(get_native(&site, &at(2, "hmr_patch_1.js"))).await, "ios patch");
        assert_eq!(text(get_native(&site, &at(3, "hmr_patch_1.js"))).await, "android patch");
    }

    /// Spec 9: 64 patches for each engine.
    #[tokio::test]
    async fn each_engine_has_its_own_ring_of_64() {
        let mut site = three_engines();
        for n in 2..=KEPT_PATCHES + 1 {
            site.add_patch(ClientPlatform::Web, &format!("hmr_patch_{n}.js"), "web", None);
        }
        assert_eq!(status(&site, &at(1, "hmr_patch_1.js")), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_2.js")).await, "web");
        assert_eq!(text(get_native(&site, &at(2, "hmr_patch_1.js"))).await, "ios patch");
        assert_eq!(text(get_native(&site, &at(3, "hmr_patch_1.js"))).await, "android patch");
        for n in 2..=KEPT_PATCHES {
            site.add_patch(ClientPlatform::Ios, &format!("hmr_patch_{n}.js"), "ios", None);
        }
        assert_eq!(text(get_native(&site, &at(2, "hmr_patch_1.js"))).await, "ios patch", "64 iOS patches dropped the first");
        site.add_patch(ClientPlatform::Ios, "hmr_patch_65.js", "ios", None);
        assert_eq!(get_native(&site, &at(2, "hmr_patch_1.js")).status(), StatusCode::NOT_FOUND);
        assert_eq!(text(get_native(&site, &at(3, "hmr_patch_1.js"))).await, "android patch");
    }

    /// H4 of the pre-flight review and spec 9: each engine has its own build number.
    #[test]
    fn the_build_number_is_by_engine() {
        let mut site = DevSite::new("s1");
        assert_eq!(site.build_of(ClientPlatform::Web), Some(1));
        assert_eq!(site.build_of(ClientPlatform::Ios), None);
        site.set_build(&output(&[("assets/entry.js", "e")]), None, 5);
        site.set_engine(ClientPlatform::Ios, 2);
        site.set_native_build(ClientPlatform::Ios, 3);
        assert_eq!(site.build_of(ClientPlatform::Ios), Some(3));
        assert_eq!(site.build_of(ClientPlatform::Web), Some(5));
        assert_eq!(site.build_of(ClientPlatform::Android), None);
        site.set_stylesheet(None, 6);
        assert_eq!(site.build_of(ClientPlatform::Web), Some(6));
        assert_eq!(site.build_of(ClientPlatform::Ios), Some(3));
        // The number of the engine that runs is no new engine: its build number stays.
        site.set_engine(ClientPlatform::Ios, 2);
        assert_eq!(site.build_of(ClientPlatform::Ios), Some(3));
    }

    /// The URL of a payload of the engine `engine`.
    fn at(engine: u64, file: &str) -> String {
        payload_url(engine, file)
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

        let index = ferrobase_build::dev::dev_index_html("assets/entry.js", Some("/assets/app-0123456789abcdef.css"), "s1", 2, false);
        assert!(index.contains(r#"src="/assets/entry.js""#), "{index}");
        for path in ["/", "/notes/7", "/notes/7/", "/index.html"] {
            assert_eq!(ok_text(&site, path).await, index, "{path}");
        }
        // A page path with no `Accept` header is a page too (`*/*`).
        assert_eq!(text(respond_to(&site, &Method::GET, &uri("/notes"), &HeaderMap::new())).await, index);

        assert_eq!(status(&site, "/assets/nope.js"), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, "/assets/notes"), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, "/missing.png"), StatusCode::NOT_FOUND);

        for path in ["/assets/notes__x_7_42_preload.js", "/assets/notes_42_preload_css.js", "/assets/notes_7_42_vxrn_loader.js"] {
            let stub = get(&site, path);
            assert_eq!(content_type(&stub), "text/javascript; charset=utf-8", "{path}");
            assert_eq!(text(stub).await, ferrobase_build::one_artifact_stub(path).unwrap(), "{path}");
        }
        // One's client asks for a loader under `/_one/assets/` when `NODE_ENV` is `development` (`getLoaderPath` of
        // `one/dist/esm/utils/cleanUrl.mjs`), which the dev build defines (Task 26: each client navigation gave a 404).
        let loader = get(&site, "/_one/assets/about_2363962_vxrn_loader.js");
        assert_eq!(content_type(&loader), "text/javascript; charset=utf-8");
        assert_eq!(text(loader).await, ferrobase_build::one_artifact_stub("/assets/about_2363962_vxrn_loader.js").unwrap());
    }

    #[tokio::test]
    async fn a_head_has_the_length_and_no_body() {
        let site = built();
        let response = respond_to(&site, &Method::HEAD, &uri("/assets/entry.js"), &HeaderMap::new());
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get(header::CONTENT_LENGTH).map(HeaderValue::as_bytes), Some(&b"10"[..]));
        assert_eq!(text(response).await, "");
        let page = respond_to(&site, &Method::HEAD, &uri("/notes/7"), &html_accept());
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
        assert_eq!(ok_text(&site, "/").await, ferrobase_build::dev::dev_index_html("assets/entry.js", None, "s1", 3, false));
    }

    /// The blocker fix of Task 30 (spec 22): the site serves the refresh script of the engine, and the page runs it
    /// before the entry; with none, the path is 404 and the page has no such script.
    #[tokio::test]
    async fn the_refresh_script_is_served_and_the_page_runs_it() {
        let mut site = built();
        assert_eq!(status(&site, "/__ferrobase/dev/refresh.js"), StatusCode::NOT_FOUND);
        site.set_refresh_script(Some("REFRESH CODE"));
        site.set_stylesheet(None, 3);
        let script = get(&site, "/__ferrobase/dev/refresh.js");
        assert_eq!(content_type(&script), "text/javascript; charset=utf-8");
        assert_eq!(text(script).await, "REFRESH CODE");
        assert_eq!(ok_text(&site, "/").await, ferrobase_build::dev::dev_index_html("assets/entry.js", None, "s1", 3, true));
        site.set_refresh_script(None);
        site.set_stylesheet(None, 4);
        assert_eq!(status(&site, "/__ferrobase/dev/refresh.js"), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, "/").await, ferrobase_build::dev::dev_index_html("assets/entry.js", None, "s1", 4, false));
    }

    #[tokio::test]
    async fn a_new_stylesheet_replaces_the_old_one_and_keeps_the_build() {
        let mut site = built();
        site.set_stylesheet(Some(&stylesheet("app-2.css", ".a{color:blue}")), 3);
        assert_eq!(ok_text(&site, "/assets/app-2.css").await, ".a{color:blue}");
        assert_eq!(status(&site, "/assets/app-0123456789abcdef.css"), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, "/assets/entry.js").await, "entry code");
        assert_eq!(
            ok_text(&site, "/").await,
            ferrobase_build::dev::dev_index_html("assets/entry.js", Some("/assets/app-2.css"), "s1", 3, false)
        );
        site.set_stylesheet(None, 4);
        assert_eq!(status(&site, "/assets/app-2.css"), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, "/").await, ferrobase_build::dev::dev_index_html("assets/entry.js", None, "s1", 4, false));
    }

    /// G117: only a file of `public/` that the site serves is a public file, and its answer has the mark. A path of a
    /// route of the dev router is never one, also when `public/` has a file of that path.
    #[test]
    fn only_a_served_file_of_public_is_a_public_file() {
        let app = ferrobase_testlog::private_tempdir();
        for dir in ["public/.well-known", "public/api", "public/__ferrobase"] {
            std::fs::create_dir_all(app.path().join(dir)).unwrap();
        }
        for file in ["public/logo.png", "public/.well-known/x", "public/api/x.txt", "public/__ferrobase/x", "public/ws"] {
            std::fs::write(app.path().join(file), "one").unwrap();
        }
        let mut site = DevSite::new("s1");
        site.read_public(app.path()).unwrap();
        site.set_build(&output(&[("assets/entry.js", "e")]), None, 2);
        for path in ["/logo.png", "/.well-known/x", "/logo.png/"] {
            assert!(site.is_public_file(path), "{path}");
            assert!(get(&site, path).extensions().get::<PublicFile>().is_some(), "{path}");
        }
        for path in ["/api/x.txt", "/%61pi/x.txt", "/__ferrobase/x", "/ws", "/", "/index.html", "/assets/entry.js", "/missing", "/about"] {
            assert!(!site.is_public_file(path), "{path}");
            assert!(get(&site, path).extensions().get::<PublicFile>().is_none(), "{path}");
        }
    }

    #[tokio::test]
    async fn a_public_file_is_served_with_its_bytes_from_disk_at_the_time_of_the_read() {
        let app = ferrobase_testlog::private_tempdir();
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
        site.set_engine(ClientPlatform::Web, 3);
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "patch code", Some(("hmr_patch_1.js.map", "{\"version\":3}")));
        site.add_lazy_chunk("lazy_compile_1.js", "lazy code", None);
        assert_eq!(at(3, "hmr_patch_1.js"), "/__ferrobase/dev/payload/3/hmr_patch_1.js");
        let patch = get(&site, &at(3, "hmr_patch_1.js"));
        assert_eq!(content_type(&patch), "text/javascript; charset=utf-8");
        assert_eq!(text(patch).await, "patch code");
        let map = get(&site, &at(3, "hmr_patch_1.js.map"));
        assert_eq!(content_type(&map), "application/json; charset=utf-8");
        assert_eq!(text(map).await, "{\"version\":3}");
        assert_eq!(ok_text(&site, &at(3, "lazy_compile_1.js")).await, "lazy code");
        assert_eq!(status(&site, &at(3, "lazy_compile_1.js.map")), StatusCode::NOT_FOUND);
        // A payload is not a file of the build, and a file of the build is not a payload.
        assert_eq!(status(&site, "/assets/hmr_patch_1.js"), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, &at(3, "entry.js")), StatusCode::NOT_FOUND);
        // A name that the server does not keep, or another engine's, is 404, never the page.
        assert_eq!(status(&site, &at(3, "hmr_patch_9")), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, &at(2, "hmr_patch_1.js")), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, "/__ferrobase/dev/payload/hmr_patch_1.js"), StatusCode::NOT_FOUND);
        // A new build keeps the payloads: a page of the build before can still ask for its patch.
        site.set_build(&output(&[("assets/entry.js", "e")]), None, 3);
        assert_eq!(ok_text(&site, &at(3, "hmr_patch_1.js")).await, "patch code");
    }

    /// Review of Task 21 (item 7, ruling): the patches keep their ring of 64; the lazy chunks (and their maps) are kept
    /// for the engine's life, apart from the ring.
    #[tokio::test]
    async fn the_65th_patch_drops_the_first() {
        let mut site = DevSite::new("s1");
        site.set_engine(ClientPlatform::Web, 1);
        site.add_lazy_chunk("lazy_compile_0.js", "lazy", Some(("lazy_compile_0.js.map", "{}")));
        for n in 1..=KEPT_PATCHES + 1 {
            let name = format!("hmr_patch_{n}.js");
            site.add_patch(ClientPlatform::Web, &name, &format!("patch {n}"), Some((&format!("{name}.map"), "{}")));
        }
        assert_eq!(status(&site, &at(1, "hmr_patch_1.js")), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, &at(1, "hmr_patch_1.js.map")), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_2.js")).await, "patch 2");
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_2.js.map")).await, "{}");
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_65.js")).await, "patch 65");
        assert_eq!(ok_text(&site, &at(1, "lazy_compile_0.js")).await, "lazy");
        assert_eq!(ok_text(&site, &at(1, "lazy_compile_0.js.map")).await, "{}");
    }

    #[tokio::test]
    async fn a_payload_added_again_by_its_name_replaces_the_old_one() {
        let mut site = DevSite::new("s1");
        site.set_engine(ClientPlatform::Web, 1);
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "old", Some(("hmr_patch_1.js.map", "{}")));
        for n in 2..=KEPT_PATCHES {
            site.add_patch(ClientPlatform::Web, &format!("hmr_patch_{n}.js"), "x", None);
        }
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "new", None);
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_1.js")).await, "new");
        assert_eq!(status(&site, &at(1, "hmr_patch_1.js.map")), StatusCode::NOT_FOUND);
        // The name is one payload, so 64 names are kept.
        assert_eq!(ok_text(&site, &at(1, "hmr_patch_2.js")).await, "x");
    }

    /// Review of Task 21 (item 7, ruling): a new engine clears the payloads of the old one, and the old engine's URLs
    /// never answer: a new engine's `hmr_patch_1.js` has another URL than the old engine's.
    #[tokio::test]
    async fn a_new_engine_clears_the_payloads_of_the_old_one() {
        let mut site = DevSite::new("s1");
        site.set_engine(ClientPlatform::Web, 1);
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "old engine", None);
        site.add_lazy_chunk("lazy_compile_0.js", "old lazy", None);
        site.set_engine(ClientPlatform::Web, 2);
        for url in [at(1, "hmr_patch_1.js"), at(2, "hmr_patch_1.js"), at(1, "lazy_compile_0.js"), at(2, "lazy_compile_0.js")] {
            assert_eq!(status(&site, &url), StatusCode::NOT_FOUND, "{url}");
        }
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "new engine", None);
        assert_eq!(ok_text(&site, &at(2, "hmr_patch_1.js")).await, "new engine");
        assert_eq!(status(&site, &at(1, "hmr_patch_1.js")), StatusCode::NOT_FOUND);
    }

    /// Review of Task 22 (item 6): the build number of the page is the one that the session gives the sockets
    /// (`DevSite::build`), so a page that loads says `hello` with the build of the sockets.
    #[test]
    fn the_site_gives_the_build_number_of_its_page() {
        let mut site = DevSite::new("s1");
        assert_eq!(site.build(), 1);
        site.set_stylesheet(None, 0);
        assert_eq!(site.build(), 0);
        site.set_build(&output(&[("assets/entry.js", "e")]), None, 4);
        assert_eq!(site.build(), 4);
    }

    /// Review of Task 22 (item 7): the number of the engine that runs is no new engine: its payloads stay.
    #[tokio::test]
    async fn the_same_engine_number_keeps_the_payloads() {
        let mut site = DevSite::new("s1");
        site.set_engine(ClientPlatform::Web, 2);
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "kept", None);
        site.add_lazy_chunk("lazy_compile_0.js", "kept lazy", None);
        site.set_engine(ClientPlatform::Web, 2);
        assert_eq!(ok_text(&site, &at(2, "hmr_patch_1.js")).await, "kept");
        assert_eq!(ok_text(&site, &at(2, "lazy_compile_0.js")).await, "kept lazy");
    }

    /// Final review, item 1: a lazy chunk that no page holds is no longer served, nor its map; the others stay.
    #[tokio::test]
    async fn a_removed_lazy_chunk_is_404() {
        let mut site = DevSite::new("s1");
        site.set_engine(ClientPlatform::Web, 1);
        site.add_lazy_chunk("lazy_compile_0.js", "zero", Some(("lazy_compile_0.js.map", "{}")));
        site.add_lazy_chunk("lazy_compile_1.js", "one", None);
        site.add_lazy_chunk("lazy_compile_0.js", "zero", Some(("lazy_compile_0.js.map", "{}")));
        assert_eq!(site.lazy_chunk_count(), 2, "a chunk added again by its name is one chunk");
        site.remove_lazy_chunk("lazy_compile_0.js");
        assert_eq!(status(&site, &at(1, "lazy_compile_0.js")), StatusCode::NOT_FOUND);
        assert_eq!(status(&site, &at(1, "lazy_compile_0.js.map")), StatusCode::NOT_FOUND);
        assert_eq!(ok_text(&site, &at(1, "lazy_compile_1.js")).await, "one");
        assert_eq!(site.lazy_chunk_count(), 1);
    }

    /// Review of Task 21 (item 5): a dev path that names no kept file is 404, never the page.
    #[test]
    fn a_dev_path_that_is_no_file_is_404_never_the_page() {
        let mut site = built();
        site.set_engine(ClientPlatform::Web, 3);
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "p", None);
        for path in [
            "/__ferrobase/dev/payload",
            "/__ferrobase/dev/payload?x",
            "/__ferrobase/dev/payload/",
            "/__ferrobase/dev/payload/3",
            "/__ferrobase/dev/payload/3/",
            "/__ferrobase/dev/",
            "/__ferrobase/dev",
            "/__ferrobase",
            "/__ferrobase/x",
            "/__ferrobase/dev/payload/03/hmr_patch_1.js",
            "/__ferrobase/dev/payload/x/hmr_patch_1.js",
        ] {
            assert_eq!(status(&site, path), StatusCode::NOT_FOUND, "{path}");
        }
    }

    /// Review of Task 21 (item 6): the query of a URL is not part of the path.
    #[tokio::test]
    async fn a_query_is_not_part_of_the_path() {
        let mut site = built();
        site.set_engine(ClientPlatform::Web, 3);
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "patch code", None);
        assert_eq!(ok_text(&site, "/assets/entry.js?v=1").await, "entry code");
        assert_eq!(ok_text(&site, &format!("{}?t=2", at(3, "hmr_patch_1.js"))).await, "patch code");
        let index = ferrobase_build::dev::dev_index_html("assets/entry.js", Some("/assets/app-0123456789abcdef.css"), "s1", 2, false);
        assert_eq!(ok_text(&site, "/notes/7?tab=a").await, index);
        assert_eq!(ok_text(&site, "/?v=1").await, index);
        assert_eq!(status(&site, "/assets/nope.js?v=1"), StatusCode::NOT_FOUND);
    }

    /// Review of Task 21 (item 1): a lazy chunk loads from `/__ferrobase/dev/lazy?id=…`, so the comment of its map
    /// must name the map by an absolute URL. The test makes a real lazy chunk, resolves its map comment against the URL
    /// that the chunk loads from (as a browser does), and gets the map from the site.
    #[tokio::test]
    async fn the_map_of_a_lazy_chunk_is_found_from_the_url_that_the_chunk_loads_from() {
        let app = routes_app();
        let root = app.path().canonicalize().unwrap();
        let options = ferrobase_build::dev::DevOptions { engine: 4, ..Default::default() };
        let (dev, _) = ferrobase_build::dev::DevWeb::start(&root, options).await.unwrap();
        let client = "6f9619ff-8b86-4d01-b42d-00cf4fc964ff";
        dev.register_client(client).await;
        let id = "app/index.tsx?rolldown-lazy=1";
        let chunk = dev.lazy(id, client).await.unwrap();
        let comment = chunk.code.lines().last().unwrap();
        let reference = comment.strip_prefix("//# sourceMappingURL=").unwrap_or_else(|| panic!("no map comment: {comment}"));
        let loaded_from = format!("/__ferrobase/dev/lazy?id={}&client={client}", id.replace('/', "%2F"));
        let resolved = resolve(&loaded_from, reference);
        let mut site = DevSite::new("s1");
        site.set_engine(ClientPlatform::Web, 4);
        let map = (chunk.map_file.as_deref().unwrap(), chunk.map.as_deref().unwrap());
        site.add_lazy_chunk(&chunk.file, &chunk.code, Some(map));
        let response = get(&site, &resolved);
        assert_eq!(response.status(), StatusCode::OK, "{resolved}, from the comment {comment}");
        assert!(text(response).await.contains("\"sources\""));
    }

    /// The path that a browser gets for the reference `reference` on a page or script at the path `base` (RFC 3986:
    /// an absolute path stays; a relative path replaces the last part of the base's path; the base's query goes).
    fn resolve(base: &str, reference: &str) -> String {
        assert!(!reference.contains("://") && !reference.starts_with("//"), "the map has another origin: {reference}");
        if reference.starts_with('/') {
            return reference.to_string();
        }
        let path = base.split('?').next().unwrap();
        format!("{}{reference}", &path[..=path.rfind('/').unwrap()])
    }

    /// A copy of `ferrobase-build`'s `tests/fixture-routes`, with a link to the example app's `node_modules`.
    fn routes_app() -> tempfile::TempDir {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().unwrap();
        let fixture = crates.join("ferrobase-build/tests/fixture-routes");
        let dir = ferrobase_testlog::private_tempdir();
        for entry in walkdir::WalkDir::new(&fixture).into_iter().filter_map(Result::ok) {
            let relative = entry.path().strip_prefix(&fixture).unwrap();
            if relative.components().any(|c| c.as_os_str() == "node_modules") {
                continue;
            }
            let target = dir.path().join(relative);
            if entry.file_type().is_dir() {
                std::fs::create_dir_all(&target).unwrap();
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
        std::os::unix::fs::symlink(crates.join("../example/node_modules"), dir.path().join("node_modules")).unwrap();
        dir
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
        site.set_engine(ClientPlatform::Web, 1);
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "p", Some(("hmr_patch_1.js.map", "{}")));
        let mut origin = html_accept();
        origin.insert(header::ORIGIN, HeaderValue::from_static("http://localhost:4320"));
        for (method, path) in [
            (Method::GET, "/assets/entry.js"),
            (Method::GET, "/assets/nope.js"),
            (Method::GET, "/"),
            (Method::GET, "/notes/7"),
            (Method::GET, "/assets/notes_42_preload_css.js"),
            (Method::GET, "/__ferrobase/dev/payload/1/hmr_patch_1.js"),
            (Method::GET, "/__ferrobase/dev/payload/1/hmr_patch_1.js.map"),
            (Method::HEAD, "/assets/entry.js"),
            (Method::POST, "/"),
        ] {
            let response = respond_to(&site, &method, &uri(path), &origin);
            assert_dev_headers(&response, &format!("{method} {path}"));
        }
        assert_dev_headers(&get(&DevSite::new("s1"), "/"), "the shell page");
    }

    #[test]
    fn a_post_is_405() {
        let site = built();
        for method in [Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS] {
            let response = respond_to(&site, &method, &uri("/"), &html_accept());
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
            assert_eq!(response.headers().get(header::ALLOW).map(HeaderValue::as_bytes), Some(&b"GET, HEAD"[..]), "{method}");
        }
        assert_eq!(respond_to(&site, &Method::POST, &uri("/assets/entry.js"), &HeaderMap::new()).status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn a_path_with_dot_dot_or_a_nul_is_404() {
        let mut site = built();
        site.set_engine(ClientPlatform::Web, 1);
        site.add_patch(ClientPlatform::Web, "hmr_patch_1.js", "p", None);
        for path in [
            "/assets/..%2f..%2fx",
            "/assets/../assets/entry.js",
            "/__ferrobase/dev/payload/1/..%2fentry.js",
            "/__ferrobase/dev/payload/1/../1/hmr_patch_1.js",
            "/__ferrobase/dev/payload/1/%2e%2e",
            "/__ferrobase/dev/payload/1/x/hmr_patch_1.js",
            "/__ferrobase/dev/payload/..%2f1/hmr_patch_1.js",
            "/a%00",
            "/notes/%00",
            "/..",
        ] {
            assert_eq!(status(&site, path), StatusCode::NOT_FOUND, "{path}");
        }
    }
}
