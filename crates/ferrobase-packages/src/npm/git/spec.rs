//! The grammar of a git spec. A spec is hostile input, and a token can be in it by mistake, so no error of this file
//! holds a piece of it. Each part that can go into a URL or into the lock is checked here.

use ferrobase_data::package_lock::{MAX_REPO_PARTS, MAX_SUBDIR_BYTES, MAX_SUBDIR_PARTS, is_repo_part, is_subdir_part};
use url::Url;

use super::super::registry::is_loopback;
use super::super::spec::strip_prefix_ci;
use super::super::{NpmError, NpmRange};

/// The longest ref name, in bytes.
pub(super) const MAX_REF_BYTES: usize = 255;
/// The fewest hex digits that make an attribute a short SHA.
const SHORT_SHA_BYTES: usize = 7;
/// The ref names that a forge fills with the commits of other people.
pub(super) const STRANGER_REFS: [&str; 4] = ["refs/pull/", "refs/pull-requests/", "refs/merge-requests/", "refs/remotes/"];
/// The git forms that Ferrobase refuses. `git+` is last: it takes each protocol that the accepted forms do not name.
const REFUSED_PREFIXES: [&str; 7] = ["git+ssh://", "ssh://", "git://", "git+file:", "gist:", "git:", "git+"];

fn refused(message: impl Into<String>) -> NpmError {
    NpmError::new("git_spec", message)
}

fn unsupported(message: impl Into<String>) -> NpmError {
    NpmError::new("git_spec_unsupported", message)
}

/// A commit: 40 lower-case hex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sha40(String);

impl Sha40 {
    /// Parses `text`.
    ///
    /// # Errors
    /// `git_spec`.
    pub fn parse(text: &str) -> Result<Sha40, NpmError> {
        if text.len() != 40 || !is_lower_hex(text) {
            return Err(refused("a commit is 40 lower-case hex digits"));
        }
        Ok(Sha40(text.to_owned()))
    }

    /// The 40 digits.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The commit that a committish asks.
#[derive(Debug, Clone)]
pub enum Selector {
    /// The default branch of the repo.
    Default,
    /// A branch, a tag, or a full `refs/...` name.
    Ref(String),
    /// A commit.
    Sha(Sha40),
    /// The highest version tag in a range.
    Semver(NpmRange),
}

/// The subdirectory of a `path:` attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubPath(Vec<String>);

impl SubPath {
    /// Parses a relative path of at most 64 parts and 1024 bytes.
    ///
    /// # Errors
    /// `git_spec`.
    pub fn parse(text: &str) -> Result<SubPath, NpmError> {
        let parts = || text.split('/');
        if text.len() > MAX_SUBDIR_BYTES || parts().count() > MAX_SUBDIR_PARTS || !parts().all(is_subdir_part) {
            return Err(refused(format!(
                "a path: is relative, of at most {MAX_SUBDIR_PARTS} parts and {MAX_SUBDIR_BYTES} bytes of [A-Za-z0-9._@+-], with no . or .."
            )));
        }
        Ok(SubPath(parts().map(str::to_owned).collect()))
    }

    /// The parts joined by `/`.
    #[must_use]
    pub fn as_text(&self) -> String {
        self.0.join("/")
    }

    /// The parts.
    #[must_use]
    pub fn parts(&self) -> &[String] {
        &self.0
    }
}

/// The text after the `#` of a spec.
#[derive(Debug, Clone)]
pub struct Committish {
    /// The commit asked.
    pub selector: Selector,
    /// The directory of the package in the repo; `None` for the root.
    pub path: Option<SubPath>,
}

impl Committish {
    /// Parses `<attr>("::"<attr>)*`: at most one of a ref, a SHA and `semver:`, and at most one `path:`. An empty text is
    /// the default branch.
    ///
    /// # Errors
    /// `git_spec`, or `git_spec_unsupported` for another `::` attribute and for a ref of other people's commits.
    pub fn parse(text: &str) -> Result<Committish, NpmError> {
        let twice = || refused("a committish has at most one of a ref, a commit and semver:, and at most one path:");
        let mut selector = None;
        let mut path = None;
        // `repo#` is the default branch, as for npm.
        for attr in text.split("::").filter(|_| !text.is_empty()) {
            if let Some(rest) = attr.strip_prefix("path:") {
                if path.replace(SubPath::parse(rest)?).is_some() {
                    return Err(twice());
                }
            } else if selector.replace(parse_selector(attr)?).is_some() {
                return Err(twice());
            }
        }
        Ok(Committish { selector: selector.unwrap_or(Selector::Default), path })
    }

    /// The committish as the source of a package stores it: the selector, then the path. `None` for the default branch
    /// with no path.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        let selector = match &self.selector {
            Selector::Default => None,
            Selector::Ref(name) => Some(name.clone()),
            Selector::Sha(sha) => Some(sha.as_str().to_owned()),
            Selector::Semver(range) => Some(format!("semver:{}", range.as_str())),
        };
        let path = self.path.as_ref().map(|path| format!("path:{}", path.as_text()));
        let attrs: Vec<String> = selector.into_iter().chain(path).collect();
        (!attrs.is_empty()).then(|| attrs.join("::"))
    }
}

/// The selector of one attribute that is not `path:`.
fn parse_selector(attr: &str) -> Result<Selector, NpmError> {
    if let Some(range) = attr.strip_prefix("semver:") {
        // An empty range is `*` to `NpmRange`; here it is a mistake.
        let range = (!range.is_empty()).then(|| NpmRange::parse(range).ok()).flatten();
        return range.map(Selector::Semver).ok_or_else(|| refused("semver: needs a version range"));
    }
    if attr.contains(':') {
        return Err(unsupported("a committish takes no attribute but semver: and path:"));
    }
    if STRANGER_REFS.iter().any(|prefix| attr.starts_with(prefix)) {
        return Err(unsupported("a ref under refs/pull/, refs/pull-requests/, refs/merge-requests/ or refs/remotes/ is not supported"));
    }
    if (SHORT_SHA_BYTES..=40).contains(&attr.len()) && is_lower_hex(attr) {
        // A short SHA cannot be resolved from the refs; `Sha40` refuses it.
        return Sha40::parse(attr).map(Selector::Sha);
    }
    if !is_ref_name(attr) {
        return Err(refused(format!(
            "a ref is 1 to {MAX_REF_BYTES} bytes of [A-Za-z0-9._/-], with no .. or //, no leading / or -, and no .lock end"
        )));
    }
    Ok(Selector::Ref(attr.to_owned()))
}

fn is_ref_name(text: &str) -> bool {
    (1..=MAX_REF_BYTES).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._/-".contains(&byte))
        && !text.contains("..")
        && !text.contains("//")
        && !text.starts_with(['/', '-'])
        && !text.ends_with(".lock")
}

/// The forge that a spec names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgeForm {
    /// `github:`, and `owner/repo` in a dependency.
    Github,
    /// `gitlab:`.
    Gitlab,
    /// `bitbucket:`.
    Bitbucket,
    /// `git+https://` or `git+http://`.
    Url {
        /// True for `git+http`, which only a loopback host takes.
        http: bool,
        /// The lower-case host; an IPv6 host in brackets.
        host: String,
        /// The port as the spec writes it, also the default one of the scheme (a built-in host refuses each port).
        port: Option<u16>,
    },
}

/// A git spec.
#[derive(Debug, Clone)]
pub struct GitSpec {
    /// The forge.
    pub form: ForgeForm,
    /// The repo path with no `.git` end: owner and repo, or the gitlab groups and the repo.
    pub parts: Vec<String>,
    /// The commit and the directory asked.
    pub committish: Committish,
    text: String,
}

impl GitSpec {
    /// The git spec of a command of the operator; `None` for a text with no git prefix.
    ///
    /// # Errors
    /// `git_spec`, `git_spec_unsupported`, `git_url_credentials`.
    pub fn parse_top(text: &str) -> Result<Option<GitSpec>, NpmError> {
        let forges =
            [("github:", ForgeForm::Github, 2), ("gitlab:", ForgeForm::Gitlab, MAX_REPO_PARTS), ("bitbucket:", ForgeForm::Bitbucket, 2)];
        for (prefix, form, max_parts) in forges {
            if let Some(rest) = strip_prefix_ci(text, prefix) {
                return short_form(text, rest, form, max_parts).map(Some);
            }
        }
        for (prefix, http) in [("git+https://", false), ("git+http://", true)] {
            if let Some(rest) = strip_prefix_ci(text, prefix) {
                return url_form(text, rest, http).map(Some);
            }
        }
        if let Some(prefix) = REFUSED_PREFIXES.iter().find(|prefix| strip_prefix_ci(text, prefix).is_some()) {
            return Err(unsupported(format!("a {prefix} spec is not supported; use git+https or a forge prefix such as github:")));
        }
        // `git@1.0.0` is the npm package `git`; a `git@host:repo` address has a `:` or a `/`.
        if strip_prefix_ci(text, "git@").is_some_and(|rest| rest.contains([':', '/'])) {
            return Err(unsupported("a git@ (ssh) spec is not supported; use git+https or a forge prefix such as github:"));
        }
        Ok(None)
    }

    /// The git spec of a dependency: [`GitSpec::parse_top`], and `owner/repo[#committish]` for GitHub. A path, a scoped
    /// name and a text with another prefix are `None`.
    ///
    /// # Errors
    /// As [`GitSpec::parse_top`].
    pub fn parse_dep(text: &str) -> Result<Option<GitSpec>, NpmError> {
        if let Some(spec) = GitSpec::parse_top(text)? {
            return Ok(Some(spec));
        }
        let location = text.split_once('#').map_or(text, |(location, _)| location);
        let is_owner_repo = !location.starts_with(['@', '.', '/', '~'])
            && location.split_once('/').is_some_and(|(owner, repo)| !owner.contains(':') && !repo.contains('/'));
        if !is_owner_repo {
            return Ok(None);
        }
        short_form(text, text, ForgeForm::Github, 2).map(Some)
    }

    /// The text as written.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text up to the `#`: the `git` field of the source of a package.
    #[must_use]
    pub fn without_committish(&self) -> String {
        self.text.split_once('#').map_or(self.text.as_str(), |(location, _)| location).to_owned()
    }
}

/// The location and the committish of the part of a spec after its prefix.
fn split_committish(rest: &str) -> Result<(&str, Committish), NpmError> {
    match rest.split_once('#') {
        Some((location, committish)) => Ok((location, Committish::parse(committish)?)),
        None => Ok((rest, Committish { selector: Selector::Default, path: None })),
    }
}

/// The parts of a repo path, with the `.git` end of the last one cut.
fn repo_parts(path: &str, max: usize) -> Result<Vec<String>, NpmError> {
    // In any case: `Repo.GIT` and `Repo` would be two identities of one repo.
    let path = match path.split_at_checked(path.len().saturating_sub(4)) {
        Some((head, end)) if end.eq_ignore_ascii_case(".git") => head,
        _ => path,
    };
    let parts = || path.split('/');
    if !(2..=max).contains(&parts().count()) || !parts().all(is_repo_part) {
        return Err(refused(format!("a repo path has 2 to {max} parts, each of 1 to 100 bytes of [A-Za-z0-9._-] and not . or ..")));
    }
    Ok(parts().map(str::to_owned).collect())
}

fn short_form(text: &str, rest: &str, form: ForgeForm, max_parts: usize) -> Result<GitSpec, NpmError> {
    let (location, committish) = split_committish(rest)?;
    let parts = repo_parts(location, max_parts)?;
    Ok(GitSpec { form, parts, committish, text: text.to_owned() })
}

/// A `git+http(s)://` spec. The `url` crate reads only the authority: it resolves `..` and `\` of a path and drops
/// tabs, so the path is split as it was written.
fn url_form(text: &str, rest: &str, http: bool) -> Result<GitSpec, NpmError> {
    let location = rest.split_once('#').map_or(rest, |(location, _)| location);
    let authority = location.split(['/', '?']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(NpmError::new(
            "git_url_credentials",
            "a git URL takes no user or password; set the token of the host in packages.gitTokens",
        ));
    }
    let is_plain = |byte: u8| byte.is_ascii_graphic() && !b"?\\".contains(&byte);
    if text.contains('%') || !location.bytes().all(is_plain) {
        return Err(refused("a git URL takes no query, percent-escape, backslash, space or non-ASCII character"));
    }
    let (location, committish) = split_committish(rest)?;
    let (authority, path) = location.split_once('/').ok_or_else(|| refused("a git URL needs a host and a repo path"))?;
    let scheme = if http { "http" } else { "https" };
    let bad_host = || refused("a git URL needs a host of [a-z0-9.-] or an IPv6 address, and a port of 1 to 65535");
    if authority.is_empty() {
        return Err(bad_host());
    }
    let url = Url::parse(&format!("{scheme}://{authority}/")).map_err(|_| bad_host())?;
    let host = url.host_str().ok_or_else(bad_host)?.to_owned();
    // The characters of a host of the lock identity.
    let is_host = host.starts_with('[')
        || (host.bytes().all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte)) && !host.split('.').any(str::is_empty));
    // The port as written: `url` drops a default port, but a built-in host refuses each explicit port.
    let port_text = match authority.strip_prefix('[') {
        Some(inner) => inner.split_once(']').and_then(|(_, rest)| rest.strip_prefix(':')),
        None => authority.split_once(':').map(|(_, port)| port),
    };
    if !is_host || url.port() == Some(0) || port_text == Some("") {
        return Err(bad_host());
    }
    let port = match port_text {
        Some(_) => url.port_or_known_default(),
        None => None,
    };
    if http && !is_loopback(&url) {
        return Err(unsupported("git+http is supported only for a loopback host; use git+https"));
    }
    let parts = repo_parts(path, MAX_REPO_PARTS)?;
    let form = ForgeForm::Url { http, host, port };
    Ok(GitSpec { form, parts, committish, text: text.to_owned() })
}
