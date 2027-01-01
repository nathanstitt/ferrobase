//! The forge of a repo: the hosts and tokens of one operation, the URLs of a repo, and the scope of its token. **\[hard\]**
//!
//! A token goes only to an origin of the forge of the start URL: the origin of the repo, and for `github.com` also
//! `https://api.github.com`. No URL of this file takes a piece of input that was not checked: the host is a built-in one
//! or one of `packages.gitHosts`, a part of the repo path passes `is_repo_part`, a commit is a `Sha40`, and a ref name
//! is in no URL.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "test-support")]
use std::net::IpAddr;

use data_encoding::BASE64;
use ferrobase_data::package_lock::{GitIdentity, MAX_REPO_PARTS, is_repo_part};
use ipnet::IpNet;
use reqwest::header::{AUTHORIZATION, HeaderName, HeaderValue};
use url::Url;
use zeroize::Zeroizing;

use super::super::registry::{host_item, host_key, is_loopback, same_origin};
use super::super::{NpmError, clip};
use super::{ForgeForm, GitSpec, Sha40, SubPath};

/// The hosts that need no item of `packages.gitHosts`. They take no explicit port, and no item can name them.
const BUILT_IN: [(&str, ForgeKind); 3] =
    [("github.com", ForgeKind::Github), ("gitlab.com", ForgeKind::Gitlab), ("bitbucket.org", ForgeKind::Bitbucket)];
/// The other origins of `github.com`: the archive of a token request, and the archive with no token.
const GITHUB_API: &str = "https://api.github.com/";
const GITHUB_DOWNLOAD: &str = "https://codeload.github.com/";

/// The software of a git host: it gives the URL of an archive and the form of a token header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgeKind {
    /// `github.com`.
    Github,
    /// GitHub Enterprise Server.
    GithubEnterprise,
    /// `gitlab.com` and a GitLab server.
    Gitlab,
    /// `bitbucket.org`.
    Bitbucket,
    /// A Gitea or Forgejo server.
    Gitea,
}

impl ForgeKind {
    /// The kind of an item of `packages.gitHosts`; `None` for a kind that is only built in and for any other text.
    #[must_use]
    pub fn parse_configured(text: &str) -> Option<ForgeKind> {
        match text {
            "github-enterprise" => Some(ForgeKind::GithubEnterprise),
            "gitlab" => Some(ForgeKind::Gitlab),
            "gitea" => Some(ForgeKind::Gitea),
            _ => None,
        }
    }

    /// True when an archive of the forge must name its commit in the pax `comment`.
    #[must_use]
    pub fn requires_pax_comment(self) -> bool {
        self != ForgeKind::Bitbucket
    }

    /// True when the owner and the repo of the forge take no account of case.
    #[must_use]
    pub fn folds_case(self) -> bool {
        matches!(self, ForgeKind::Github | ForgeKind::Bitbucket)
    }
}

/// Who asked for a git fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// The operator, or a git package of the operator.
    Trusted,
    /// A registry package: its fetch takes no token.
    Untrusted,
}

/// What a request reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitRequest {
    /// The ref advertisement.
    Refs,
    /// The archive of one commit.
    Archive,
}

/// A host of the settings or of a repo in its one form.
struct Place {
    host: String,
    /// `None` for the default port of the scheme.
    port: Option<u16>,
    /// The origin: `http` for a loopback host, else `https`.
    origin: Url,
}

impl Place {
    fn key(&self) -> String {
        host_key(&self.host, self.port)
    }
}

/// `host[:port]` as a [`Place`]; `None` for a text that is not a host of a lock identity.
fn place(item: &str) -> Option<Place> {
    let (name, port) = host_item(item.trim())?;
    // The parse of a URL of a special scheme gives the host the form that a spec and a hop have.
    let url = Url::parse(&format!("https://{name}/")).ok()?;
    let host = url.host_str()?.to_owned();
    let is_http = is_loopback(&url);
    let default = if is_http { 80 } else { 443 };
    if port == Some(0) {
        return None;
    }
    let port = port.filter(|port| *port != default);
    let key = host_key(&host, port);
    // Each host of the settings can form an identity.
    GitIdentity::new(&key, "a/a", None, &"0".repeat(40)).ok()?;
    let scheme = if is_http { "http" } else { "https" };
    let origin = Url::parse(&format!("{scheme}://{key}/")).ok()?;
    Some(Place { host, port, origin })
}

/// The one key of the host of an item of `packages.gitTokens`: the host in lower case, an IPv6 host in brackets, and the
/// default port of its scheme dropped (80 for a loopback host, else 443). `None` when `item` is not a `host[:port]` of a
/// git host. The secret store and [`GitSettings::with_token`] both compare hosts by this key.
#[must_use]
pub fn git_token_key(item: &str) -> Option<String> {
    place(item).map(|place| place.key())
}

fn built_in(host: &str) -> Option<ForgeKind> {
    BUILT_IN.iter().find(|(name, _)| *name == host).map(|(_, kind)| *kind)
}

/// The git hosts of one operation and their tokens. Its `Debug` text has the hosts, their kinds and the hosts that have
/// a token, never a token. A clone holds its own copy of each token, which is zeroed when it drops: the forge holds one
/// value and the loader of one operation reads another.
#[derive(Clone)]
pub struct GitSettings {
    hosts: BTreeMap<String, ForgeKind>,
    tokens: BTreeMap<String, Zeroizing<String>>,
    allow: Vec<IpNet>,
    max_archive_bytes: u64,
    #[cfg(feature = "test-support")]
    test_hosts: Vec<(String, IpAddr)>,
}

impl std::fmt::Debug for GitSettings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GitSettings")
            .field("hosts", &self.hosts)
            .field("token_hosts", &self.tokens.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// A refusal of a setting. No text of it holds the input that was refused: a token can be in it by mistake.
fn bad_config(message: impl Into<String>) -> NpmError {
    NpmError::new("invalid_config", message)
}

impl GitSettings {
    /// The settings with no configured host and no token, and the archive limit (`packages.maxUnpackedMb`, in bytes).
    #[must_use]
    pub fn new(max_archive_bytes: u64) -> GitSettings {
        GitSettings {
            hosts: BTreeMap::new(),
            tokens: BTreeMap::new(),
            allow: Vec::new(),
            max_archive_bytes,
            #[cfg(feature = "test-support")]
            test_hosts: Vec::new(),
        }
    }

    /// Adds the item `<host>[:<port>]=<kind>` of `packages.gitHosts`.
    ///
    /// # Errors
    /// `invalid_config`: not a host, a built-in host, an unknown kind, a host given twice.
    pub fn with_host(mut self, item: &str, kind: &str) -> Result<GitSettings, NpmError> {
        let place = place(item).ok_or_else(|| bad_config("an item of packages.gitHosts does not start with a host or a host:port"))?;
        let key = place.key();
        if built_in(&place.host).is_some() {
            return Err(bad_config(format!("{} is a built-in git host; it takes no item of packages.gitHosts", place.host)));
        }
        let kind = ForgeKind::parse_configured(kind)
            .ok_or_else(|| bad_config(format!("the kind of {} in packages.gitHosts is github-enterprise, gitlab or gitea", clip(&key))))?;
        if self.hosts.insert(key.clone(), kind).is_some() {
            return Err(bad_config(format!("the host {} is given twice in packages.gitHosts", clip(&key))));
        }
        Ok(self)
    }

    /// Adds the token of `host[:port]` (`packages.gitTokens`). Add the hosts of `packages.gitHosts` first.
    ///
    /// # Errors
    /// `invalid_config`: not a host, a host that is not built in and has no item of `packages.gitHosts` (its token is
    /// never sent), a host given twice.
    pub fn with_token(mut self, host: &str, token: Zeroizing<String>) -> Result<GitSettings, NpmError> {
        let place = place(host).ok_or_else(|| bad_config("an item of packages.gitTokens does not start with a host or a host:port"))?;
        let key = place.key();
        let built_in = built_in(&place.host).is_some() && place.port.is_none();
        if !built_in && !self.hosts.contains_key(&key) {
            return Err(bad_config(format!(
                "the host {} of packages.gitTokens is not built in and has no item of packages.gitHosts",
                clip(&key)
            )));
        }
        if self.tokens.insert(key.clone(), token).is_some() {
            return Err(bad_config(format!("the host {} is given twice in packages.gitTokens", clip(&key))));
        }
        Ok(self)
    }

    /// The `fetch.allowCidr` ranges of the guard.
    #[must_use]
    pub fn with_allow(mut self, allow: Vec<IpNet>) -> GitSettings {
        self.allow = allow;
        self
    }

    /// The `fetch.allowCidr` ranges.
    #[must_use]
    pub fn allow(&self) -> &[IpNet] {
        &self.allow
    }

    /// The largest archive, packed and unpacked, in bytes.
    #[must_use]
    pub fn max_archive_bytes(&self) -> u64 {
        self.max_archive_bytes
    }

    /// Host names that the guard answers with an address, with no lookup. Feature `test-support`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_test_hosts(mut self, hosts: Vec<(String, IpAddr)>) -> GitSettings {
        self.test_hosts = hosts;
        self
    }

    /// The host names of `packages.gitHosts`, with no port: the open hosts of the guard of the client of the configured
    /// origins.
    pub(crate) fn open_hosts(&self) -> BTreeSet<String> {
        self.hosts.keys().filter_map(|key| place(key)).map(|place| place.host).collect()
    }

    /// The host names of [`GitSettings::with_test_hosts`]. Feature `test-support`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn test_hosts(&self) -> &[(String, IpAddr)] {
        &self.test_hosts
    }
}

/// One repo of a known forge: the parts from which each of its URLs is built.
#[derive(Debug, Clone)]
pub struct GitRepo {
    kind: ForgeKind,
    /// `<host>[:<port>]`.
    host: String,
    parts: Vec<String>,
    /// The origin of the repo.
    origin: Url,
    /// The origin of the archive of a request with a token: `origin`, but for `github.com` its API.
    api: Url,
    /// The origin of the archive of a request with no token: `origin`, but for `github.com` its download host.
    download: Url,
}

impl GitRepo {
    /// The repo of a spec.
    ///
    /// # Errors
    /// `git_host_unknown` (first), `git_spec` (the number of parts of the repo path).
    pub fn of_spec(spec: &GitSpec, settings: &GitSettings) -> Result<GitRepo, NpmError> {
        let (host, port) = spec_host(spec);
        GitRepo::build(host, port, spec.parts.iter().map(String::as_str), settings)
    }

    /// True when `identity` names the repo and the directory of `spec`, with no settings: the host and the repo path as
    /// an identity holds them (lower case for a host whose kind folds case, R16). Any commit. The lock reuse of a git
    /// edge reads it (P4).
    #[must_use]
    pub fn spec_names(spec: &GitSpec, identity: &GitIdentity) -> bool {
        GitRepo::spec_location(spec)
            .is_some_and(|(host, repo, path)| identity.host() == host && identity.repo() == repo && identity.path() == path.as_deref())
    }

    /// The host, repo path and directory of `spec` as an identity holds them, with no settings: two specs of one location
    /// name one package. `None` for a host that no identity can hold.
    pub(crate) fn spec_location(spec: &GitSpec) -> Option<(String, String, Option<String>)> {
        let (host, port) = spec_host(spec);
        let place = place(&host_key(host, port))?;
        let folds = port.is_none() && built_in(&place.host).is_some_and(ForgeKind::folds_case);
        let repo = spec.parts.join("/");
        let repo = if folds { repo.to_ascii_lowercase() } else { repo };
        Some((place.key(), repo, spec.committish.path.as_ref().map(SubPath::as_text)))
    }

    /// The repo of a lock row, with the settings in force now.
    ///
    /// # Errors
    /// As [`GitRepo::of_spec`].
    pub fn of_identity(identity: &GitIdentity, settings: &GitSettings) -> Result<GitRepo, NpmError> {
        let (host, port) = host_item(identity.host()).ok_or_else(|| unknown_host(identity.host()))?;
        GitRepo::build(&host, port, identity.repo().split('/'), settings)
    }

    /// The one constructor. The host check is first: it comes before each other refusal and before each request.
    fn build<'a>(host: &str, port: Option<u16>, parts: impl Iterator<Item = &'a str>, settings: &GitSettings) -> Result<GitRepo, NpmError> {
        let unknown = || unknown_host(&host_key(host, port));
        let place = place(&host_key(host, port)).ok_or_else(unknown)?;
        let kind = match built_in(&place.host) {
            // An explicit port of a built-in host, also its default one.
            Some(_) if port.is_some() => return Err(unknown()),
            Some(kind) => kind,
            None => *settings.hosts.get(&place.key()).ok_or_else(unknown)?,
        };
        let parts: Vec<&str> = parts.collect();
        // A gitlab repo path has groups (the lock limit); each other forge has an owner and a repo.
        let max = if kind == ForgeKind::Gitlab { MAX_REPO_PARTS } else { 2 };
        if !(2..=max).contains(&parts.len()) || !parts.iter().all(|part| is_repo_part(part)) {
            return Err(NpmError::new("git_spec", format!("a repo path of {} has 2 to {max} parts", clip(&place.key()))));
        }
        let parts = parts.iter().map(|part| if kind.folds_case() { part.to_ascii_lowercase() } else { (*part).to_owned() }).collect();
        let (api, download) = if kind == ForgeKind::Github {
            (Url::parse(GITHUB_API).map_err(|_| unknown())?, Url::parse(GITHUB_DOWNLOAD).map_err(|_| unknown())?)
        } else {
            (place.origin.clone(), place.origin.clone())
        };
        Ok(GitRepo { kind, host: place.key(), parts, origin: place.origin, api, download })
    }

    /// The identity of the commit `sha` and the directory `path` of the repo.
    ///
    /// # Errors
    /// `git_spec`. The parts of a `GitRepo`, a `Sha40` and a `SubPath` are all of the grammar of an identity.
    pub fn identity(&self, sha: &Sha40, path: Option<&SubPath>) -> Result<GitIdentity, NpmError> {
        let path = path.map(SubPath::as_text);
        GitIdentity::new(&self.host, &self.parts.join("/"), path.as_deref(), sha.as_str())
            .map_err(|reason| NpmError::new("git_spec", reason))
    }

    /// The forge kind of the host of the repo.
    #[must_use]
    pub fn kind(&self) -> ForgeKind {
        self.kind
    }

    /// `<host>/<repo>`: the only text of the repo in an error.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.host, self.parts.join("/"))
    }

    /// The URL of the ref advertisement.
    #[must_use]
    pub fn refs_url(&self) -> Url {
        let mut url = url_at(&self.origin, &format!("{}.git/info/refs", self.parts.join("/")));
        url.set_query(Some("service=git-upload-pack"));
        url
    }

    /// The URL of the archive of `sha`.
    #[must_use]
    pub fn archive_url(&self, sha: &Sha40, with_token: bool) -> Url {
        let repo = self.parts.join("/");
        let sha = sha.as_str();
        match self.kind {
            ForgeKind::Github if with_token => url_at(&self.api, &format!("repos/{repo}/tarball/{sha}")),
            ForgeKind::Github => url_at(&self.download, &format!("{repo}/tar.gz/{sha}")),
            ForgeKind::GithubEnterprise => url_at(&self.api, &format!("api/v3/repos/{repo}/tarball/{sha}")),
            ForgeKind::Gitlab => {
                let project = self.parts.join("%2F");
                let mut url = url_at(&self.api, &format!("api/v4/projects/{project}/repository/archive.tar.gz"));
                url.set_query(Some(&format!("sha={sha}")));
                url
            }
            ForgeKind::Bitbucket => url_at(&self.origin, &format!("{repo}/get/{sha}.tar.gz")),
            ForgeKind::Gitea => url_at(&self.api, &format!("api/v1/repos/{repo}/archive/{sha}.tar.gz")),
        }
    }

    /// The origins that the token of the repo goes to.
    fn token_origins(&self) -> impl Iterator<Item = &Url> {
        // `api` is `origin` but for `github.com`.
        std::iter::once(&self.origin).chain((self.api != self.origin).then_some(&self.api))
    }

    /// The origins of the forge of the repo, as (scheme, host, port). Feature `test-support`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn origins(&self) -> Vec<(&'static str, String, u16)> {
        self.token_origins()
            .filter_map(|url| {
                let scheme = if url.scheme() == "http" { "http" } else { "https" };
                Some((scheme, url.host_str()?.to_owned(), url.port_or_known_default()?))
            })
            .collect()
    }

    /// The token of one hop: the token of the host of the repo, when the fetch is trusted and `hop` has an origin of its
    /// forge. Each redirect asks again.
    #[must_use]
    pub fn token_for_hop<'a>(&self, settings: &'a GitSettings, hop: &Url, trust: Trust) -> Option<&'a Zeroizing<String>> {
        if trust != Trust::Trusted || !self.token_origins().any(|origin| same_origin(origin, hop)) {
            return None;
        }
        settings.tokens.get(&self.host)
    }

    /// True when `url` has the origin (scheme, host, port) of a host of `packages.gitHosts`, which the guard of the
    /// requests opens.
    #[must_use]
    pub fn is_open_origin(&self, settings: &GitSettings, url: &Url) -> bool {
        settings.hosts.keys().filter_map(|key| place(key)).any(|place| same_origin(&place.origin, url))
    }
}

/// The host and the port that a spec names.
fn spec_host(spec: &GitSpec) -> (&str, Option<u16>) {
    match &spec.form {
        ForgeForm::Github => ("github.com", None),
        ForgeForm::Gitlab => ("gitlab.com", None),
        ForgeForm::Bitbucket => ("bitbucket.org", None),
        ForgeForm::Url { host, port, .. } => (host.as_str(), *port),
    }
}

fn unknown_host(host: &str) -> NpmError {
    NpmError::new(
        "git_host_unknown",
        format!("{} is not a known git host; name it and its kind in packages.gitHosts (a built-in host takes no port)", clip(host)),
    )
}

/// `origin` with the path `path`, of checked parts.
fn url_at(origin: &Url, path: &str) -> Url {
    let mut url = origin.clone();
    url.set_path(path);
    url
}

/// The header that carries `token` on a request of `request` to a forge of `kind`.
///
/// # Errors
/// `git_auth`: a token that a header cannot hold.
pub(crate) fn auth_header(kind: ForgeKind, request: GitRequest, token: &str) -> Result<(HeaderName, HeaderValue), NpmError> {
    // `user` is `None` when the token is the whole `<user>:<secret>` pair.
    let basic = |user: Option<&str>| {
        let mut pair = Zeroizing::new(String::with_capacity(user.map_or(0, str::len) + 1 + token.len()));
        if let Some(user) = user {
            pair.extend([user, ":"]);
        }
        pair.push_str(token);
        let mut value = Zeroizing::new(String::with_capacity("Basic ".len() + BASE64.encode_len(pair.len())));
        value.push_str("Basic ");
        BASE64.encode_append(pair.as_bytes(), &mut value);
        (AUTHORIZATION, value)
    };
    let plain = |name: HeaderName, scheme: &str| {
        let mut value = Zeroizing::new(String::with_capacity(scheme.len() + token.len()));
        value.extend([scheme, token]);
        (name, value)
    };
    let (name, value) = match (kind, request) {
        (ForgeKind::Github | ForgeKind::GithubEnterprise, GitRequest::Refs) => basic(Some("x-access-token")),
        (ForgeKind::Github | ForgeKind::GithubEnterprise, GitRequest::Archive) => plain(AUTHORIZATION, "Bearer "),
        // GitLab reads no user name for a token (docs: "any string that is not empty").
        (ForgeKind::Gitlab, GitRequest::Refs) => basic(Some("oauth2")),
        (ForgeKind::Gitlab, GitRequest::Archive) => plain(HeaderName::from_static("private-token"), ""),
        // An app password or an API token of Bitbucket goes with its user name. An access token (no `:`) is the
        // password of `x-token-auth` on the git route and a bearer token on any other request (Bitbucket docs).
        (ForgeKind::Bitbucket, _) if token.contains(':') => basic(None),
        (ForgeKind::Bitbucket, GitRequest::Refs) => basic(Some("x-token-auth")),
        (ForgeKind::Bitbucket, GitRequest::Archive) => plain(AUTHORIZATION, "Bearer "),
        (ForgeKind::Gitea, _) => plain(AUTHORIZATION, "token "),
    };
    // Accepted (security NOTE 9): `HeaderValue` holds its own copy of the token, which is not zeroed when the request
    // drops, as the header of `packages.npmTokens`. The copy is sensitive: its `Debug` text shows no token.
    let mut value = HeaderValue::from_str(&value)
        .map_err(|_| NpmError::new("git_auth", "a token of packages.gitTokens has a character that a header cannot hold"))?;
    value.set_sensitive(true);
    Ok((name, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_headers_of_each_kind() {
        use ForgeKind::{Bitbucket, Gitea, Github, GithubEnterprise, Gitlab};
        use GitRequest::{Archive, Refs};
        let basic = |pair: &str| format!("Basic {}", BASE64.encode(pair.as_bytes()));
        let table = [
            (Github, Refs, "authorization", basic("x-access-token:t0k")),
            (Github, Archive, "authorization", "Bearer t0k".to_owned()),
            (GithubEnterprise, Refs, "authorization", basic("x-access-token:t0k")),
            (GithubEnterprise, Archive, "authorization", "Bearer t0k".to_owned()),
            (Gitlab, Refs, "authorization", basic("oauth2:t0k")),
            (Gitlab, Archive, "private-token", "t0k".to_owned()),
            (Bitbucket, Refs, "authorization", basic("x-token-auth:t0k")),
            (Bitbucket, Archive, "authorization", "Bearer t0k".to_owned()),
            (Gitea, Refs, "authorization", "token t0k".to_owned()),
            (Gitea, Archive, "authorization", "token t0k".to_owned()),
        ];
        for (kind, request, name, expected) in table {
            let header = auth_header(kind, request, "t0k");
            let seen = header.as_ref().map(|(name, value)| (name.as_str(), value.to_str().unwrap_or_default(), value.is_sensitive()));
            assert_eq!(seen, Ok((name, expected.as_str(), true)), "{kind:?} {request:?}");
        }
        // A Bitbucket item `<user>:<secret>` (an app password or an API token) is the Basic pair of both requests.
        for request in [Refs, Archive] {
            let header = auth_header(Bitbucket, request, "ann:s3cret");
            let seen = header.as_ref().map(|(name, value)| (name.as_str(), value.to_str().unwrap_or_default()));
            assert_eq!(seen, Ok(("authorization", basic("ann:s3cret").as_str())), "{request:?}");
        }
        let error = auth_header(Gitea, Refs, "secret\ntext").err();
        assert_eq!(error.as_ref().map(|error| error.code), Some("git_auth"));
        assert!(!format!("{error:?}").contains("secret"));
    }
}
