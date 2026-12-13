//! The URL templates of `auth.urls.*` (spec 15.2). A template is a URL with `{token}` one time, after `#`, so that a
//! token in a link never reaches a server log or a `Referer` header. A template of a mail has the origin of the public
//! URL; a native return template has a private-use scheme with a period (RFC 8252, sections 7.1 and 8.4). The start
//! fails when a template breaks a rule: `settings` checks each with [`Template::parse`].
use std::ops::Deref;

use url::Url;

use crate::{AuthError, AuthResult};

/// The place of the token in a template.
const TOKEN: &str = "{token}";

/// A checked URL template. Its text is the URL as the URL parser gives it, so the stored text is the URL that is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template(String);

fn refused(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

impl Template {
    /// The template of `text`. With `native` false the URL must have the origin of `public_url`; with `native` true it
    /// must have a private-use scheme with a period. Each template holds `{token}` one time, after the first `#`, and
    /// has no control character, no backslash, and no user name or password.
    ///
    /// # Errors
    ///
    /// `invalid_request` (400), with a message that says which rule failed. The message names no part of `text`.
    pub fn parse(text: &str, public_url: &Url, native: bool) -> AuthResult<Template> {
        if text.chars().any(|c| c.is_control() || c == '\\') {
            return Err(refused("has a control character or a backslash; write the URL with neither"));
        }
        let ok = matches!((text.find('#'), text.find(TOKEN)), (Some(hash), Some(at)) if at > hash) && text.matches(TOKEN).count() == 1;
        if !ok {
            return Err(refused("must hold {token} one time, after the #, such as https://app.example.com/reset#token={token}"));
        }
        let url = Url::parse(text).map_err(|error| refused(format!("is not a URL ({error})")))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(refused("must have no user name or password"));
        }
        // The parser keeps `{` and `}` in a fragment; a URL that lost the token is refused.
        if url.as_str().matches(TOKEN).count() != 1 || url.fragment().is_none_or(|fragment| !fragment.contains(TOKEN)) {
            return Err(refused("must keep {token} in the fragment"));
        }
        if native {
            if !url.scheme().contains('.') {
                return Err(refused("must use a private-use scheme with a period, such as com.example.app:/oauth#code={token}"));
            }
        } else if url.origin() != public_url.origin() {
            return Err(refused(format!("must have the origin of the public URL, {}", public_url.origin().ascii_serialization())));
        }
        Ok(Template(url.as_str().to_string()))
    }

    /// The link of `token`: the template with `token` in the place of `{token}`. A token is base64url text with a
    /// prefix, so it needs no escape in a fragment.
    #[must_use]
    pub fn fill(&self, token: &str) -> String {
        self.0.replacen(TOKEN, token, 1)
    }

    /// The text of the template.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Deref for Template {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}
