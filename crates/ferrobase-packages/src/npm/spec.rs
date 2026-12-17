//! The spec of a dependency and the npm form of an install spec.

use super::{NpmError, NpmName, NpmRange, clip};
use crate::version::VersionRange;

/// The longest dist-tag, in bytes.
const MAX_TAG_BYTES: usize = 64;
/// The prefixes of the specs that Ferrobase does not support, each with the kind that the message names. An `npm:`
/// prefix is an alias; `git+` and `git://` come before `http(s)://`.
const UNSUPPORTED_PREFIXES: [(&str, &str); 13] = [
    ("npm:", "alias"),
    ("workspace:", "workspace"),
    ("file:", "file"),
    ("link:", "link"),
    ("catalog:", "catalog"),
    ("jsr:", "jsr"),
    ("git+", "git"),
    ("git://", "git"),
    ("github:", "git"),
    ("gitlab:", "git"),
    ("bitbucket:", "git"),
    ("http://", "url"),
    ("https://", "url"),
];

/// The spec of one dependency (ruling 4).
#[derive(Debug, Clone)]
pub enum DepSpec {
    /// A range of npm's loose syntax.
    Range(NpmRange),
    /// A dist-tag such as `latest`.
    Tag(String),
}

impl DepSpec {
    /// Parses the spec of a dependency.
    ///
    /// # Errors
    /// `npm_spec_unsupported` (the message names the kind: alias, workspace, file, link, git, url, catalog, jsr),
    /// `npm_range` for a text that is no range and no tag.
    pub fn parse(text: &str) -> Result<DepSpec, NpmError> {
        if let Some(kind) = unsupported_kind(text) {
            return Err(NpmError::new(
                "npm_spec_unsupported",
                format!("the {kind} spec \"{}\" is not supported; the package needs a version range", clip(text)),
            ));
        }
        match NpmRange::parse(text) {
            Ok(range) => Ok(DepSpec::Range(range)),
            Err(_) if is_tag(text) => Ok(DepSpec::Tag(text.to_owned())),
            Err(error) => Err(error),
        }
    }
}

/// The kind of an unsupported spec, or `None`. A range never holds `/`, so a text with one is the `user/repo` form of git.
fn unsupported_kind(text: &str) -> Option<&'static str> {
    let by_prefix = UNSUPPORTED_PREFIXES.iter().find(|(prefix, _)| text.starts_with(prefix)).map(|(_, kind)| *kind);
    by_prefix.or_else(|| text.contains('/').then_some("git"))
}

/// `^[A-Za-z][A-Za-z0-9._-]{0,63}$`.
fn is_tag(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_alphabetic())
        && text.len() <= MAX_TAG_BYTES
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// The npm form of an install spec (ruling 7).
#[derive(Debug, Clone)]
pub struct InstallSpec {
    /// The npm name.
    pub name: NpmName,
    /// The asked range or tag.
    pub request: DepSpec,
}

impl InstallSpec {
    /// Parses `npm:<name>[@<req>]`, `@scope/name[@<req>]` or `name@<req>`; no request is `Tag("latest")`. A request
    /// range is checked with the strict `VersionRange` (spec 9.1) and kept as `DepSpec::Range` of the same text.
    /// `None` for a text that is not an npm form (a bare name, a path).
    ///
    /// # Errors
    /// `npm_spec` (also `name@` with nothing after it), `npm_name`, `npm_range`.
    pub fn parse(text: &str) -> Result<Option<InstallSpec>, NpmError> {
        let (rest, prefixed) = match text.strip_prefix("npm:") {
            Some(rest) => (rest, true),
            None => (text, false),
        };
        if rest.is_empty() {
            return Err(NpmError::new("npm_spec", "\"npm:\" needs a package name"));
        }
        if !prefixed && !is_npm_form(rest) {
            return Ok(None);
        }
        let (name_text, request) = split_request(rest);
        let name = NpmName::parse(name_text)?;
        let request = match request {
            None => DepSpec::Tag("latest".to_owned()),
            Some("") => {
                return Err(NpmError::new("npm_spec", format!("\"{}\" has no version or tag after \"@\"", clip(text))));
            }
            Some(request) => request_spec(request)?,
        };
        Ok(Some(InstallSpec { name, request }))
    }
}

/// True for a text that is a scoped name, or an unscoped `name@req`; a path and a bare name are not.
fn is_npm_form(text: &str) -> bool {
    if text.starts_with('@') {
        return true;
    }
    !text.starts_with('.') && !text.contains('/') && text.contains('@')
}

/// Splits `name@req` at the `@` after the name (a scoped name starts with an `@` of its own).
fn split_request(text: &str) -> (&str, Option<&str>) {
    let skip = usize::from(text.starts_with('@'));
    match text.get(skip..).and_then(|tail| tail.find('@')) {
        Some(at) => (&text[..skip + at], Some(&text[skip + at + 1..])),
        None => (text, None),
    }
}

/// A request is a strict range (spec 9.1), else a dist-tag; a text that the loose syntax reads as a range but the strict
/// syntax refuses (`>=0`, `x`) is `npm_range` and never a tag.
fn request_spec(request: &str) -> Result<DepSpec, NpmError> {
    match VersionRange::parse(request) {
        Ok(_) => NpmRange::parse(request).map(DepSpec::Range),
        Err(_) if NpmRange::parse(request).is_ok() || !is_tag(request) => Err(NpmError::new(
            "npm_range",
            format!("\"{}\" is not a request that install accepts: use a range such as ^1.2, an exact version or a tag", clip(request)),
        )),
        Err(_) => Ok(DepSpec::Tag(request.to_owned())),
    }
}
