//! A fake git forge for tests (feature `test-support`): an HTTP server on `127.0.0.1:0` that serves the ref
//! advertisement (`<parts>.git/info/refs`) and the archive of a commit at the archive URL of its kind (the rows of
//! `forge.rs`), with the archives made by [`git_archive_tgz`].
//!
//! The fake records each request: the path, whether the exact token header of the request's kind came, and whether
//! any token header (`Authorization`, `PRIVATE-TOKEN`) came. It never records or logs a header value. Each helper
//! panics when a part does not work: it is a test helper.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::super::fake::{Hold, HoldGate};
use super::forge::auth_header;
use super::{ForgeKind, GitRequest, Sha40};
pub use crate::npm::rawtar::git_archive_tgz;

/// The media type of a ref advertisement.
const ADVERTISEMENT: &str = "application/x-git-upload-pack-advertisement";
/// The capabilities of the first line of an advertisement, but `symref=HEAD:`.
const CAPABILITIES: &str = "multi_ack thin-pack side-band side-band-64k ofs-delta shallow no-progress include-tag agent=git/2.47.0";
/// The first part of the path of the archive route of a redirect (`redirect_archives`, `serve_codeload`).
const CODELOAD: &str = "/codeload/";

/// The kind of a fake forge: the configured kinds, which `packages.gitHosts` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeKind {
    /// GitHub Enterprise Server.
    GithubEnterprise,
    /// GitLab.
    Gitlab,
    /// Gitea or Forgejo.
    Gitea,
}

impl FakeKind {
    /// The forge kind.
    #[must_use]
    pub fn forge(self) -> ForgeKind {
        match self {
            FakeKind::GithubEnterprise => ForgeKind::GithubEnterprise,
            FakeKind::Gitlab => ForgeKind::Gitlab,
            FakeKind::Gitea => ForgeKind::Gitea,
        }
    }

    /// The kind text of an item of `packages.gitHosts`.
    #[must_use]
    pub fn setting(self) -> &'static str {
        match self {
            FakeKind::GithubEnterprise => "github-enterprise",
            FakeKind::Gitlab => "gitlab",
            FakeKind::Gitea => "gitea",
        }
    }
}

/// The `comment` of the pax global header of an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeComment {
    /// `comment=<sha of the commit>`, as `git archive` writes it.
    Sha,
    /// No pax global header.
    Missing,
    /// `comment=<text>`.
    Other(String),
}

/// One commit of a fake repo.
#[derive(Debug, Clone)]
pub struct FakeCommit {
    /// The 40 hex digits.
    pub sha: String,
    /// The files of the archive, as paths below its top directory.
    pub files: Vec<(String, Vec<u8>)>,
    /// The pax comment of the archive.
    pub comment: FakeComment,
}

/// One repo of the fake.
#[derive(Debug, Clone)]
pub struct FakeRepo {
    /// The parts of the repo path (owner and repo, or gitlab groups and repo).
    pub parts: Vec<String>,
    /// Each ref and its object, for example `("refs/heads/main", sha)`.
    pub refs: Vec<(String, String)>,
    /// The commit of each annotated tag: `("refs/tags/v1", sha)`.
    pub peeled: Vec<(String, String)>,
    /// The ref of `HEAD` (it must be one of `refs`).
    pub head: Option<String>,
    /// The commits that have an archive.
    pub commits: Vec<FakeCommit>,
}

/// One request that the fake got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeGitRequest {
    /// The path, as sent (percent-encoded), with no query.
    pub path: String,
    /// True when the request had the exact token header of its kind (the table of `auth_header`).
    pub authorized: bool,
    /// True when the request had an `Authorization` or a `PRIVATE-TOKEN` header.
    pub any_authorization: bool,
}

#[derive(Default)]
struct Inner {
    repos: Vec<FakeRepo>,
    requests: Vec<FakeGitRequest>,
    answers: BTreeMap<String, u16>,
    redirects: BTreeMap<String, String>,
    holds: BTreeMap<String, Hold>,
    archives: BTreeMap<String, Vec<u8>>,
    refs_body: Option<(Vec<u8>, String)>,
    /// `redirect_archives`: the origin and the signed query.
    archive_redirect: Option<(String, String)>,
    codeload: bool,
}

struct FakeState {
    kind: FakeKind,
    /// `Some` for a private forge (`start_private`): a request without the token header gets 401.
    token: Option<String>,
    inner: Mutex<Inner>,
}

impl FakeState {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The fake forge. The server stops when it drops.
pub struct FakeForge {
    port: u16,
    state: Arc<FakeState>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeForge {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl std::fmt::Debug for FakeForge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("FakeForge").field("kind", &self.state.kind).field("port", &self.port).finish_non_exhaustive()
    }
}

impl FakeForge {
    /// Serves `repos` as a public forge of `kind` on `127.0.0.1:0`.
    pub async fn start(kind: FakeKind, repos: Vec<FakeRepo>) -> FakeForge {
        FakeForge::start_with(kind, repos, None).await
    }

    /// As `start`, but a request with no token header or a wrong one gets 401. The token header of a request is the one
    /// of `auth_header` for the kind and the request (refs or archive). A `/codeload/` path takes no token.
    pub async fn start_private(kind: FakeKind, repos: Vec<FakeRepo>, token: &str) -> FakeForge {
        FakeForge::start_with(kind, repos, Some(token.to_string())).await
    }

    async fn start_with(kind: FakeKind, repos: Vec<FakeRepo>, token: Option<String>) -> FakeForge {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("a port for the fake forge");
        let port = listener.local_addr().expect("the address of the fake forge").port();
        let state = Arc::new(FakeState { kind, token, inner: Mutex::new(Inner { repos, ..Inner::default() }) });
        let task = ferrobase_spawn::spawn(serve(listener, state.clone()));
        FakeForge { port, state, task }
    }

    /// `127.0.0.1:<port>`: the item of `packages.gitHosts` and `packages.gitTokens`.
    #[must_use]
    pub fn host_item(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// `http://127.0.0.1:<port>`, with no `/` at the end.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The kind.
    #[must_use]
    pub fn kind(&self) -> FakeKind {
        self.state.kind
    }

    /// The requests so far, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<FakeGitRequest> {
        self.state.inner().requests.clone()
    }

    /// From now on, each request of `path` (with no query) gets `status` with an empty body.
    pub fn answer(&self, path: &str, status: u16) {
        self.state.inner().answers.insert(path.to_string(), status);
    }

    /// From now on, each request of `path` gets a 302 to `location`.
    pub fn redirect(&self, path: &str, location: &str) {
        self.state.inner().redirects.insert(path.to_string(), location.to_string());
    }

    /// Points `name` at `sha` in each repo (a branch that moves, a new tag).
    pub fn set_ref(&self, name: &str, sha: &str) {
        for repo in &mut self.state.inner().repos {
            match repo.refs.iter_mut().find(|(known, _)| known == name) {
                Some(known) => known.1 = sha.to_string(),
                None => repo.refs.push((name.to_string(), sha.to_string())),
            }
        }
    }

    /// The archive of `sha` is `bytes` from now on.
    pub fn replace_archive(&self, sha: &str, bytes: Vec<u8>) {
        self.state.inner().archives.insert(sha.to_string(), bytes);
    }

    /// Each refs request, of each repo of the fake, gets `bytes` with the content type `content_type` from now on.
    pub fn refs_body(&self, bytes: Vec<u8>, content_type: &str) {
        self.state.inner().refs_body = Some((bytes, content_type.to_string()));
    }

    /// Each archive request gets a 302 to `<to>/codeload/<parts>/tar.gz/<sha>?<signed_query>` from now on, as the API
    /// of GitHub answers with a signed URL of its download host.
    pub fn redirect_archives(&self, to: &str, signed_query: &str) {
        self.state.inner().archive_redirect = Some((to.trim_end_matches('/').to_string(), signed_query.to_string()));
    }

    /// Answers each `/codeload/…` path with the archive of the commit whose SHA is a part of the path.
    pub fn serve_codeload(&self) {
        self.state.inner().codeload = true;
    }

    /// The archive bytes that the fake serves for `sha` now.
    #[must_use]
    pub fn archive_of(&self, sha: &str) -> Option<Vec<u8>> {
        archive_bytes(&self.state.inner(), sha)
    }

    /// The next answer of `path` waits until the gate is released.
    #[must_use]
    pub fn hold(&self, path: &str) -> HoldGate {
        let (gate, hold) = Hold::new();
        self.state.inner().holds.insert(path.to_string(), hold);
        gate
    }
}

async fn serve(listener: tokio::net::TcpListener, state: Arc<FakeState>) {
    let app = Router::new().fallback(answer).with_state(state);
    let _ = axum::serve(listener, app).await;
}

/// True when `headers` has the exact token header of `request` on a forge of `kind`.
fn has_token_header(headers: &HeaderMap, kind: FakeKind, request: GitRequest, token: &str) -> bool {
    let Ok((name, expected)) = auth_header(kind.forge(), request, token) else { return false };
    let mut values = headers.get_all(&name).iter();
    values.next().is_some_and(|value| value.as_bytes() == expected.as_bytes()) && values.next().is_none()
}

async fn answer(State(state): State<Arc<FakeState>>, request: Request) -> Response {
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or_default().to_string();
    let headers = request.headers();
    let kind = if path.ends_with("/info/refs") { GitRequest::Refs } else { GitRequest::Archive };
    let record = FakeGitRequest {
        path: path.clone(),
        authorized: state.token.as_deref().is_some_and(|token| has_token_header(headers, state.kind, kind, token)),
        any_authorization: headers.contains_key(header::AUTHORIZATION) || headers.contains_key("private-token"),
    };
    let refused = state.token.is_some() && !record.authorized && !path.starts_with(CODELOAD);
    let hold = {
        let mut inner = state.inner();
        inner.requests.push(record);
        inner.holds.remove(&path)
    };
    if refused {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Some(hold) = hold {
        hold.wait().await;
    }
    let inner = state.inner();
    if let Some(status) = inner.answers.get(&path) {
        return StatusCode::from_u16(*status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR).into_response();
    }
    if let Some(location) = inner.redirects.get(&path) {
        return found(location);
    }
    if let Some(rest) = path.strip_prefix(CODELOAD)
        && inner.codeload
    {
        let sha = rest.split('/').find(|part| Sha40::parse(part).is_ok()).unwrap_or_default();
        return archive_response(archive_bytes(&inner, sha));
    }
    for repo in &inner.repos {
        let repo_path = repo.parts.join("/");
        if path == format!("/{repo_path}.git/info/refs") && query == "service=git-upload-pack" {
            return refs_response(&inner, repo);
        }
        for commit in &repo.commits {
            if (path.clone(), query.clone()) == archive_target(state.kind, repo, &commit.sha) {
                return match &inner.archive_redirect {
                    Some((to, signed)) => found(&format!("{to}{CODELOAD}{repo_path}/tar.gz/{}?{signed}", commit.sha)),
                    None => archive_response(archive_bytes(&inner, &commit.sha)),
                };
            }
        }
    }
    StatusCode::NOT_FOUND.into_response()
}

/// The path and the query of the archive of `sha` of `repo`: the archive URL of `forge.rs` for the kind.
fn archive_target(kind: FakeKind, repo: &FakeRepo, sha: &str) -> (String, String) {
    let repo_path = repo.parts.join("/");
    match kind {
        FakeKind::GithubEnterprise => (format!("/api/v3/repos/{repo_path}/tarball/{sha}"), String::new()),
        FakeKind::Gitlab => (format!("/api/v4/projects/{}/repository/archive.tar.gz", repo.parts.join("%2F")), format!("sha={sha}")),
        FakeKind::Gitea => (format!("/api/v1/repos/{repo_path}/archive/{sha}.tar.gz"), String::new()),
    }
}

fn found(location: &str) -> Response {
    let Ok(location) = HeaderValue::from_str(location) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut response = StatusCode::FOUND.into_response();
    response.headers_mut().insert(header::LOCATION, location);
    response
}

/// The archive of `sha`: a replaced one, else the one made from its commit.
fn archive_bytes(inner: &Inner, sha: &str) -> Option<Vec<u8>> {
    if let Some(bytes) = inner.archives.get(sha) {
        return Some(bytes.clone());
    }
    inner.repos.iter().find_map(|repo| {
        let commit = repo.commits.iter().find(|commit| commit.sha == sha)?;
        let top = format!("{}-{sha}", repo.parts.last().map_or("repo", String::as_str));
        let comment = match &commit.comment {
            FakeComment::Sha => Some(sha),
            FakeComment::Missing => None,
            FakeComment::Other(text) => Some(text.as_str()),
        };
        Some(git_archive_tgz(&top, &commit.files, comment))
    })
}

fn archive_response(bytes: Option<Vec<u8>>) -> Response {
    match bytes {
        Some(bytes) => ([(header::CONTENT_TYPE, "application/x-gzip")], Body::from(bytes)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn refs_response(inner: &Inner, repo: &FakeRepo) -> Response {
    let (bytes, content_type) = match &inner.refs_body {
        Some((bytes, content_type)) => (bytes.clone(), content_type.clone()),
        None => (advertisement(repo), ADVERTISEMENT.to_string()),
    };
    let Ok(content_type) = HeaderValue::from_str(&content_type) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut response = Body::from(bytes).into_response();
    response.headers_mut().insert(header::CONTENT_TYPE, content_type);
    response
}

/// One pkt-line of `content`.
fn pkt(body: &mut Vec<u8>, content: &[u8]) {
    body.extend_from_slice(format!("{:04x}", content.len() + 4).as_bytes());
    body.extend_from_slice(content);
}

/// The advertisement of `repo` as git writes it: the service line, a flush, `HEAD` (when it has one) with the
/// capabilities, each ref in name order with its peeled line, a flush.
fn advertisement(repo: &FakeRepo) -> Vec<u8> {
    let mut body = Vec::new();
    pkt(&mut body, b"# service=git-upload-pack\n");
    body.extend_from_slice(b"0000");
    let refs: BTreeMap<&str, &str> = repo.refs.iter().map(|(name, sha)| (name.as_str(), sha.as_str())).collect();
    let peeled: BTreeMap<&str, &str> = repo.peeled.iter().map(|(name, sha)| (name.as_str(), sha.as_str())).collect();
    let capabilities = match &repo.head {
        Some(head) => format!("{CAPABILITIES} symref=HEAD:{head}"),
        None => CAPABILITIES.to_string(),
    };
    let mut lines: Vec<(&str, &str)> = Vec::new();
    if let Some(sha) = repo.head.as_deref().and_then(|head| refs.get(head)) {
        lines.push((sha, "HEAD"));
    }
    lines.extend(refs.iter().map(|(name, sha)| (*sha, *name)));
    if lines.is_empty() {
        pkt(&mut body, format!("{} capabilities^{{}}\0{capabilities}\n", "0".repeat(40)).as_bytes());
    }
    for (index, (sha, name)) in lines.iter().enumerate() {
        let line = if index == 0 { format!("{sha} {name}\0{capabilities}\n") } else { format!("{sha} {name}\n") };
        pkt(&mut body, line.as_bytes());
        if let Some(commit) = peeled.get(name) {
            pkt(&mut body, format!("{commit} {name}^{{}}\n").as_bytes());
        }
    }
    body.extend_from_slice(b"0000");
    body
}
