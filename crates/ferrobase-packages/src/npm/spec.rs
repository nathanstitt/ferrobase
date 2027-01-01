//! The spec of a dependency and the npm form of an install spec.

use super::git::GitSpec;
use super::{NpmError, NpmName, NpmRange, clip};

/// The longest dist-tag, in bytes.
const MAX_TAG_BYTES: usize = 128;
/// The prefixes of the specs that Ferrobase does not support, with the kind that the message names. A prefix is matched
/// in any case. `git+`, `git://`, `git@` and `ssh://` come before the paths and the `user/repo` rule. `DepSpec::parse`
/// reads a git spec before these; the git rows refuse a git form in the request of an alias or an install spec.
const UNSUPPORTED_PREFIXES: [(&str, &str); 17] = [
    ("workspace:", "workspace"),
    ("file:", "file"),
    ("link:", "link"),
    ("catalog:", "catalog"),
    ("jsr:", "jsr"),
    ("git+", "git"),
    ("git://", "git"),
    ("git@", "git"),
    ("ssh://", "git"),
    ("github:", "git"),
    ("gitlab:", "git"),
    ("bitbucket:", "git"),
    ("gist:", "git"),
    ("http://", "url"),
    ("https://", "url"),
    ("./", "file"),
    ("../", "file"),
];

/// The request part of a spec: a loose range or a dist-tag.
#[derive(Debug, Clone)]
pub enum Request {
    /// A range of npm's loose syntax.
    Range(NpmRange),
    /// A dist-tag such as `latest`.
    Tag(String),
}

impl Request {
    /// The request that a text asks: a loose range, else a dist-tag. The text is read once.
    fn parse(text: &str) -> Result<Request, NpmError> {
        if let Some(kind) = unsupported_kind(text) {
            return Err(unsupported(kind, text));
        }
        match NpmRange::parse(text) {
            Ok(range) => Ok(Request::Range(range)),
            Err(_) if is_tag(text) => Ok(Request::Tag(text.to_owned())),
            Err(error) => Err(error),
        }
    }

    /// The request of an optional text: none, and an empty text, is the tag `latest`. The binary reads the text after the
    /// `@` of `upgrade crm@<req>` with it.
    ///
    /// # Errors
    /// `npm_spec_unsupported` (a spec such as `file:..`), `npm_range` (a text that is no range and no tag).
    pub fn parse_optional(text: Option<&str>) -> Result<Request, NpmError> {
        match text {
            None | Some("") => Ok(Request::Tag("latest".to_owned())),
            Some(text) => Request::parse(text),
        }
    }
}

/// The spec of one dependency (ruling 4).
#[derive(Debug, Clone)]
pub enum DepSpec {
    /// A range of npm's loose syntax.
    Range(NpmRange),
    /// A dist-tag such as `latest`.
    Tag(String),
    /// `npm:<target>[@<request>]` (no request is the tag `latest`).
    Alias {
        /// The real package.
        target: NpmName,
        /// The range or tag asked of the target.
        request: Request,
    },
    /// A git spec: `github:`, `gitlab:`, `bitbucket:`, `git+https://` or `owner/repo` (GitHub).
    Git(GitSpec),
}

impl DepSpec {
    /// The spec of the value `text` of one dependency entry: an alias, else a git spec (`GitSpec::parse_dep`), else a
    /// range or a tag. The git part of an alias (`npm:a@github:u/r`) is no git spec: it is refused as unsupported.
    ///
    /// # Errors
    /// `npm_spec_unsupported` (the message names the kind: alias of alias, workspace, file, link, git, url, catalog,
    /// jsr), `npm_name` (an alias target that is not a name), `npm_range` for a text that is no range and no tag;
    /// `git_spec`, `git_spec_unsupported` (`git://`, `ssh://`, `git@`, `gist:`), `git_url_credentials`.
    pub fn parse(text: &str) -> Result<DepSpec, NpmError> {
        if let Some(rest) = strip_prefix_ci(text, "npm:") {
            return parse_alias(rest);
        }
        if let Some(git) = GitSpec::parse_dep(text)? {
            return Ok(DepSpec::Git(git));
        }
        Ok(match Request::parse(text)? {
            Request::Range(range) => DepSpec::Range(range),
            Request::Tag(tag) => DepSpec::Tag(tag),
        })
    }

    /// The target name (the alias target, or `key` itself) and the request; `None` for a git spec, which asks no
    /// registry request.
    #[must_use]
    pub fn target<'a>(&'a self, key: &'a NpmName) -> Option<(&'a NpmName, Request)> {
        match self {
            DepSpec::Range(range) => Some((key, Request::Range(range.clone()))),
            DepSpec::Tag(tag) => Some((key, Request::Tag(tag.clone()))),
            DepSpec::Alias { target, request } => Some((target, request.clone())),
            DepSpec::Git(_) => None,
        }
    }
}

/// The part of an alias after `npm:`: `<target>[@<request>]`, split at the last `@` that is not the first character.
fn parse_alias(rest: &str) -> Result<DepSpec, NpmError> {
    if is_alias_of_alias(rest) {
        return Err(unsupported("alias of alias", rest));
    }
    let (target, request) = match rest.rfind('@').filter(|at| *at > 0) {
        Some(at) => (&rest[..at], Some(&rest[at + 1..])),
        None => (rest, None),
    };
    let target = NpmName::parse(target)?;
    let request = Request::parse_optional(request)?;
    Ok(DepSpec::Alias { target, request })
}

fn is_alias_of_alias(rest: &str) -> bool {
    strip_prefix_ci(rest, "npm:").is_some() || rest.to_ascii_lowercase().contains("@npm:")
}

/// The kind of an unsupported spec, or `None`. A text that starts with `~/`, `./`, `../` or `/` is a path (kind `file`;
/// `~1.2` is a range, not a home path). A range never holds `/`, so another text with one is `user/repo` (kind `git`).
fn unsupported_kind(text: &str) -> Option<&'static str> {
    let by_prefix = UNSUPPORTED_PREFIXES.iter().find(|(prefix, _)| strip_prefix_ci(text, prefix).is_some());
    if let Some((_, kind)) = by_prefix {
        return Some(kind);
    }
    if text.starts_with('/') || text.starts_with("~/") {
        return Some("file");
    }
    text.contains('/').then_some("git")
}

fn unsupported(kind: &str, text: &str) -> NpmError {
    NpmError::new("npm_spec_unsupported", format!("the {kind} spec \"{}\" is not supported; the package needs a version range", clip(text)))
}

/// `text` without `prefix`, when it starts with it in any case.
pub(crate) fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

/// A dist-tag is any text that is no range and that a URL holds as it is: 1 to 128 bytes of `[A-Za-z0-9._~!'()*-]`.
fn is_tag(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_TAG_BYTES && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._~!'()*-".contains(&byte))
}

/// The npm form of an install spec (ruling 7). It names a real package: never an alias.
#[derive(Debug, Clone)]
pub struct InstallSpec {
    /// The npm name.
    pub name: NpmName,
    /// The asked range or tag.
    pub request: Request,
}

impl InstallSpec {
    /// Parses `npm:<name>[@<req>]`, `@scope/name[@<req>]` or `name@<req>`; no request, and `name@`, is the tag `latest`.
    /// The request is read with the loose `NpmRange` (as `npm install`), else as a tag. `None` for a text that is not an
    /// npm form (a bare name, a path).
    ///
    /// # Errors
    /// `npm_spec` (`npm:` alone, an alias form `npm:a@npm:b`), `npm_spec_unsupported` (a request such as `file:..`),
    /// `npm_name`, `npm_range`.
    pub fn parse(text: &str) -> Result<Option<InstallSpec>, NpmError> {
        let (rest, prefixed) = match strip_prefix_ci(text, "npm:") {
            Some(rest) => (rest, true),
            None => (text, false),
        };
        if rest.is_empty() {
            return Err(NpmError::new("npm_spec", "\"npm:\" needs a package name"));
        }
        if !prefixed && !is_npm_form(rest) {
            return Ok(None);
        }
        if is_alias_of_alias(rest) {
            return Err(NpmError::new("npm_spec", format!("\"{}\" is an alias; an install names a real package", clip(text))));
        }
        let (name_text, request) = split_request(rest);
        let name = NpmName::parse(name_text)?;
        let request = Request::parse_optional(request)?;
        Ok(Some(InstallSpec { name, request }))
    }
}

/// True for a scoped name, or an unscoped `name@req` whose name part is no path; a bare name and a path are not.
fn is_npm_form(text: &str) -> bool {
    if text.starts_with('@') {
        return true;
    }
    text.split_once('@').is_some_and(|(name, _)| !name.starts_with('.') && !name.contains('/'))
}

/// Splits `name@req` at the `@` after the name (a scoped name starts with an `@` of its own).
fn split_request(text: &str) -> (&str, Option<&str>) {
    let skip = usize::from(text.starts_with('@'));
    match text.get(skip..).and_then(|tail| tail.find('@')) {
        Some(at) => (&text[..skip + at], Some(&text[skip + at + 1..])),
        None => (text, None),
    }
}
