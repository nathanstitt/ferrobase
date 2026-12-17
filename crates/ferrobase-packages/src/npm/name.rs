//! npm package names that are safe as a path.

use super::{NpmError, clip};

/// The longest name, in bytes.
const MAX_NAME_BYTES: usize = 214;
/// Whole names that npm refuses (compared in lower case: a file system may fold case).
const RESERVED_NAMES: [&str; 2] = ["node_modules", "favicon.ico"];

/// An npm package name that is safe as a path: `name` or `@scope/name`, 1 to 214 bytes, each part of
/// `[A-Za-z0-9._~!'()*-]`, no part `.` or `..`, no `%`, no white space, no control character. As in
/// validate-npm-package-name, the whole name does not start with `.` or `_` and is not `node_modules` or `favicon.ico`.
/// Upper case is accepted (old names such as `JSONStream`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NpmName(String);

impl NpmName {
    /// Parses `text`.
    ///
    /// # Errors
    /// `npm_name`.
    pub fn parse(text: &str) -> Result<NpmName, NpmError> {
        check_name(text).map_err(|reason| refused(text, reason))?;
        Ok(NpmName(text.to_owned()))
    }

    /// The name as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `Some("@acme")` for a scoped name.
    #[must_use]
    pub fn scope(&self) -> Option<&str> {
        self.split().0
    }

    /// `["@acme", "crm"]` or `["debug"]`: the path parts below a `node_modules` directory.
    #[must_use]
    pub fn path_parts(&self) -> Vec<&str> {
        match self.split() {
            (Some(scope), name) => vec![scope, name],
            (None, name) => vec![name],
        }
    }

    /// The packument path: `@acme%2fcrm` or `debug`.
    #[must_use]
    pub fn url_part(&self) -> String {
        self.joined("%2f")
    }

    /// The module-tree directory name: `@acme+crm` or `debug`.
    #[must_use]
    pub fn dir_part(&self) -> String {
        self.joined("+")
    }

    /// `dir_part` in lower case: two names with one `case_key` share a directory on a case-insensitive file system
    /// (the module tree refuses the second, `npm_case_conflict`).
    #[must_use]
    pub fn case_key(&self) -> String {
        self.dir_part().to_ascii_lowercase()
    }

    /// The scope and the name below it; `parse` made sure that a scoped name has exactly one `/`.
    fn split(&self) -> (Option<&str>, &str) {
        match self.0.split_once('/') {
            Some((scope, name)) => (Some(scope), name),
            None => (None, &self.0),
        }
    }

    fn joined(&self, separator: &str) -> String {
        match self.split() {
            (Some(scope), name) => format!("{scope}{separator}{name}"),
            (None, name) => name.to_owned(),
        }
    }
}

/// The scope grammar alone (`@acme`), for `packages.npmScopes`.
///
/// # Errors
/// `npm_name`.
pub fn parse_scope(text: &str) -> Result<String, NpmError> {
    check_scope(text).map_err(|reason| refused(text, reason))?;
    Ok(text.to_owned())
}

fn refused(text: &str, reason: &str) -> NpmError {
    NpmError::new("npm_name", format!("\"{}\" is not a safe npm package name: {reason}", clip(text)))
}

fn check_name(text: &str) -> Result<(), &'static str> {
    if text.is_empty() || text.len() > MAX_NAME_BYTES {
        return Err("a name has 1 to 214 bytes");
    }
    // As validate-npm-package-name: the leading character and the reserved names are rules of the whole name.
    if text.starts_with(['.', '_']) {
        return Err("a name does not start with . or _");
    }
    if RESERVED_NAMES.iter().any(|reserved| text.eq_ignore_ascii_case(reserved)) {
        return Err("a reserved name");
    }
    if text.starts_with('@') {
        let (scope, name) = text.split_once('/').ok_or("a scoped name is @scope/name")?;
        check_scope(scope)?;
        check_part(name)
    } else {
        check_part(text)
    }
}

fn check_scope(text: &str) -> Result<(), &'static str> {
    let part = text.strip_prefix('@').ok_or("a scope starts with @")?;
    if text.len() > MAX_NAME_BYTES {
        return Err("a name has 1 to 214 bytes");
    }
    check_part(part)
}

/// One path part: never empty, never `.` or `..` (the part is a directory name), only URL-safe bytes.
fn check_part(part: &str) -> Result<(), &'static str> {
    if part.is_empty() {
        return Err("a part of a name is not empty");
    }
    if part == "." || part == ".." {
        return Err("a part of a name is not . or ..");
    }
    if !part.bytes().all(is_name_byte) {
        return Err("a name has only letters, digits and . _ ~ ! ' ( ) * -");
    }
    Ok(())
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"._~!'()*-".contains(&byte)
}
