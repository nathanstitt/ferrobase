//! The hand-off of a mail link to the native app (`auth.app.scheme` and `auth.app.link`). A mail keeps an https link
//! to the page `/api/auth/open/<page>` of the server, with the token after `#`. The page offers "Open in the app", and
//! only the press of the user gives the token to the app scheme. The token is never in a scheme link of a mail, so an
//! app that takes the scheme on another device cannot get it from the mail. The start fails when a value breaks a rule:
//! `settings` checks each with [`parse_scheme`] and [`AppLink::parse`].
use url::Url;

use crate::{AuthError, AuthResult};

/// A page of the hand-off: the kind of the link of a mail, or the setup line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppPage {
    /// A password reset (`fb_reset_`).
    Reset,
    /// An email verification (`fb_verify_`).
    Verify,
    /// An email change (`fb_email_`).
    EmailChange,
    /// An invite (`fb_invite_`).
    Invite,
    /// The first-run setup (`fb_setup_`).
    Setup,
}

impl AppPage {
    /// Each page.
    pub const ALL: [AppPage; 5] = [AppPage::Reset, AppPage::Verify, AppPage::EmailChange, AppPage::Invite, AppPage::Setup];

    /// The name of the page: the last part of its path, and the value of `{page}`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            AppPage::Reset => "reset",
            AppPage::Verify => "verify",
            AppPage::EmailChange => "email-change",
            AppPage::Invite => "invite",
            AppPage::Setup => "setup",
        }
    }

    /// The prefix of the tokens of the page (spec 7).
    #[must_use]
    pub fn prefix(self) -> &'static str {
        match self {
            AppPage::Reset => "fb_reset_",
            AppPage::Verify => "fb_verify_",
            AppPage::EmailChange => "fb_email_",
            AppPage::Invite => "fb_invite_",
            AppPage::Setup => crate::setup::SETUP_PREFIX,
        }
    }

    /// The page of `name`, or `None`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<AppPage> {
        AppPage::ALL.into_iter().find(|page| page.name() == name)
    }
}

/// The schemes that `auth.app.scheme` cannot be: a scheme of the web, or one that a browser, an app store or an
/// operating system opens itself. With one of them the "app" link would open a web page or a system tool, not the app.
const DENIED_SCHEMES: &[&str] = &[
    "http",
    "https",
    "ws",
    "wss",
    "ftp",
    "file",
    "data",
    "javascript",
    "vbscript",
    "blob",
    "about",
    "mailto",
    "tel",
    "sms",
    "intent",
    "content",
    "filesystem",
    "view-source",
    "chrome",
    "chrome-extension",
    "moz-extension",
    "safari-extension",
    "chrome-untrusted",
    "edge",
    "microsoft-edge",
    "resource",
    "res",
    "jar",
    "market",
    "android-app",
    "itms-services",
    "itms-apps",
];

/// The schemes of Windows system tools and of Apple system parts start with one of these texts.
const DENIED_SCHEME_STARTS: [&str; 2] = ["ms-", "x-apple-"];

/// The place of the page in `auth.app.link`.
const PAGE: &str = "{page}";

/// The place of the server origin in `auth.app.link`.
const SERVER: &str = "{server}";

fn refused(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// The scheme of `text` in lower case: `[a-z][a-z0-9+.-]*`, 2 to 64 characters, and not one of the denied schemes.
///
/// # Errors
///
/// `invalid_request` (400), with a message that says which rule failed.
pub fn parse_scheme(text: &str) -> AuthResult<String> {
    let scheme = text.trim().to_ascii_lowercase();
    let fit = (2..=64).contains(&scheme.len())
        && scheme.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && scheme.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '.' | '-'));
    if !fit {
        return Err(refused("must match [a-z][a-z0-9+.-]* with 2 to 64 characters, such as tinycld or com.example.app"));
    }
    if DENIED_SCHEMES.contains(&scheme.as_str()) || DENIED_SCHEME_STARTS.iter().any(|start| scheme.starts_with(start)) {
        return Err(refused(format!("cannot be {scheme}: a browser or the system opens it, not the app")));
    }
    Ok(scheme)
}

/// The checked `auth.app.link`, with the app URL of each page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLink {
    scheme: String,
    urls: AppUrls,
}

/// The app URL of each page: one field for each page, so each page has its URL.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AppUrls {
    reset: String,
    verify: String,
    email_change: String,
    invite: String,
    setup: String,
}

impl AppLink {
    /// The link of `text` for the checked scheme `scheme` ([`parse_scheme`]). `public_origin` fills `{server}`.
    ///
    /// # Errors
    ///
    /// `invalid_request` (400), with a message that says which rule failed. The message names no part of `text`.
    pub fn parse(scheme: &str, text: &str, public_origin: &str) -> AuthResult<AppLink> {
        if text.chars().any(|c| c.is_control() || c == '\\') {
            return Err(refused("has a control character or a backslash; write the URL with neither"));
        }
        if text.contains('#') {
            return Err(refused("must have no #: the page adds the token after #"));
        }
        if text.contains("{token}") {
            return Err(refused("must not hold {token}: the page adds the token after #, when the user presses the button"));
        }
        if text.matches(PAGE).count() != 1 || text.matches(SERVER).count() > 1 {
            return Err(refused("must hold {page} one time, and {server} at most one time, such as tinycld://open/{page}?server={server}"));
        }
        if text.replacen(PAGE, "", 1).replacen(SERVER, "", 1).contains(['{', '}']) {
            return Err(refused("can hold only the placeholders {page} and {server}"));
        }
        // The scheme is the text before the first `:`, so a placeholder cannot be in it.
        if text.split_once(':').is_none_or(|(head, _)| !head.eq_ignore_ascii_case(scheme)) {
            return Err(refused(format!("must use the scheme of auth.app.scheme, such as {scheme}://open/{{page}}")));
        }
        // The value of a query component: the parser keeps `%`, so the app reads the origin back with one decode.
        let server: String = url::form_urlencoded::byte_serialize(public_origin.as_bytes()).collect();
        let url = |page: AppPage| -> AuthResult<String> {
            let filled = text.replacen(PAGE, page.name(), 1).replacen(SERVER, &server, 1);
            let url = Url::parse(&filled).map_err(|error| refused(format!("is not a URL ({error})")))?;
            if !url.username().is_empty() || url.password().is_some() {
                return Err(refused("must have no user name or password"));
            }
            if url.scheme() != scheme || url.fragment().is_some() {
                return Err(refused(format!("must use the scheme of auth.app.scheme, such as {scheme}://open/{{page}}")));
            }
            Ok(url.as_str().to_string())
        };
        let urls = AppUrls {
            reset: url(AppPage::Reset)?,
            verify: url(AppPage::Verify)?,
            email_change: url(AppPage::EmailChange)?,
            invite: url(AppPage::Invite)?,
            setup: url(AppPage::Setup)?,
        };
        Ok(AppLink { scheme: scheme.to_string(), urls })
    }

    /// The scheme of the app, in lower case.
    #[must_use]
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// The app URL of `page`: the template with the page and the server, with no fragment.
    #[must_use]
    pub fn app_url(&self, page: AppPage) -> &str {
        let urls = &self.urls;
        match page {
            AppPage::Reset => &urls.reset,
            AppPage::Verify => &urls.verify,
            AppPage::EmailChange => &urls.email_change,
            AppPage::Invite => &urls.invite,
            AppPage::Setup => &urls.setup,
        }
    }
}

/// The link of a mail or of the setup line when the hand-off is on: the page of the server, with `token` after `#`.
#[must_use]
pub fn open_url(public_origin: &str, page: AppPage, token: &str) -> String {
    // A token is base64url text with a prefix, so it needs no escape in a fragment.
    format!("{public_origin}/api/auth/open/{}#token={token}", page.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://app.example.test";

    fn scheme_refused(text: &str) -> bool {
        parse_scheme(text).is_err()
    }

    #[test]
    fn schemes_that_are_taken() {
        assert_eq!(parse_scheme("tinycld").map_err(|error| error.message), Ok("tinycld".to_string()));
        assert_eq!(parse_scheme("com.example.app").map_err(|error| error.message), Ok("com.example.app".to_string()));
        assert_eq!(parse_scheme("TinyCld").map_err(|error| error.message), Ok("tinycld".to_string()), "lower case");
        assert_eq!(parse_scheme("a+b-c.d9").map_err(|error| error.message), Ok("a+b-c.d9".to_string()));
        assert!(parse_scheme(&"a".repeat(64)).is_ok(), "64 characters");
        assert!(parse_scheme("ab").is_ok(), "2 characters");
    }

    #[test]
    fn schemes_that_are_refused() {
        for denied in DENIED_SCHEMES {
            assert!(scheme_refused(denied), "{denied}");
            assert!(scheme_refused(&denied.to_ascii_uppercase()), "{denied} in upper case");
        }
        for bad in ["ms-settings", "MS-Settings", "ms-word", "", "   ", "1ab", "a b", "a", "a_b", "a:b", "a/b", "ab\u{e9}"] {
            assert!(scheme_refused(bad), "{bad:?}");
        }
        assert!(scheme_refused(&"a".repeat(65)), "65 characters");
        // Schemes that an app store, an Android or Apple system part, or a browser opens itself.
        for denied in [
            "itms-services",
            "itms-apps",
            "market",
            "android-app",
            "microsoft-edge",
            "res",
            "resource",
            "jar",
            "chrome-untrusted",
            "edge",
            "x-apple-data-detectors",
            "x-apple-health",
        ] {
            assert!(scheme_refused(denied), "{denied}");
            assert!(scheme_refused(&denied.to_ascii_uppercase()), "{denied} in upper case");
        }
        // The positive control of the prefixes: a scheme that only has the text in it is taken.
        assert!(parse_scheme("app.x-apple-like").is_ok() && parse_scheme("forms-app").is_ok());
        let message = parse_scheme("https").err().map(|error| error.message).unwrap_or_default();
        assert!(message.contains("https"), "{message}");
    }

    fn link(text: &str) -> AuthResult<AppLink> {
        AppLink::parse("tinycld", text, ORIGIN)
    }

    #[test]
    fn links_that_are_taken() {
        let app = link("tinycld://a/{page}?server={server}").map_err(|error| error.message);
        let Ok(app) = app else { panic!("the link was refused: {app:?}") };
        assert_eq!(app.scheme(), "tinycld");
        assert_eq!(app.app_url(AppPage::Reset), "tinycld://a/reset?server=https%3A%2F%2Fapp.example.test");
        assert_eq!(app.app_url(AppPage::EmailChange), "tinycld://a/email-change?server=https%3A%2F%2Fapp.example.test");
        for page in AppPage::ALL {
            let url = app.app_url(page);
            assert!(url.contains(page.name()) && !url.contains('#'), "{page:?}: {url}");
        }
        // `{server}` is optional, and the scheme of the text may be in upper case.
        let plain = link("TinyCld:/{page}").map_err(|error| error.message);
        let Ok(plain) = plain else { panic!("the link was refused: {plain:?}") };
        assert_eq!(plain.app_url(AppPage::Invite), "tinycld:/invite");
        let dotted = AppLink::parse("com.example.app", "com.example.app:/open/{page}", ORIGIN).map_err(|error| error.message);
        assert_eq!(dotted.map(|app| app.app_url(AppPage::Setup).to_string()), Ok("com.example.app:/open/setup".to_string()));
    }

    #[test]
    fn links_that_are_refused() {
        for bad in [
            "",
            // No `{page}`, or two.
            "tinycld://a/open",
            "tinycld://a/{page}/{page}",
            // Two `{server}`.
            "tinycld://a/{page}?s={server}&t={server}",
            // `{token}`: the page adds the token, after `#`.
            "tinycld://a/{page}?t={token}",
            // A fragment: the page adds it.
            "tinycld://a/{page}#x",
            // Another placeholder, or a brace.
            "tinycld://a/{page}?u={user}",
            "tinycld://a/{page}}",
            "tinycld://a/{{page}",
            // A control character or a backslash.
            "tinycld://a/{page}\n",
            "tinycld://a\\{page}",
            // A user name or a password.
            "tinycld://user:pass@a/{page}",
            "tinycld://{server}@a/{page}",
            // Another scheme, or a placeholder in the scheme.
            "https://app.example.test/{page}",
            "other://a/{page}",
            "{page}://a",
            "tinycld{page}://a",
            // No scheme.
            "/a/{page}",
        ] {
            assert!(link(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn open_urls() {
        assert_eq!(open_url(ORIGIN, AppPage::Reset, "fb_reset_abc"), "https://app.example.test/api/auth/open/reset#token=fb_reset_abc");
        assert_eq!(
            open_url(ORIGIN, AppPage::EmailChange, "fb_email_x"),
            "https://app.example.test/api/auth/open/email-change#token=fb_email_x"
        );
        assert_eq!(open_url(ORIGIN, AppPage::Setup, "fb_setup_x"), "https://app.example.test/api/auth/open/setup#token=fb_setup_x");
    }

    #[test]
    fn pages() {
        for page in AppPage::ALL {
            assert_eq!(AppPage::from_name(page.name()), Some(page));
        }
        assert_eq!(AppPage::from_name("email_change"), None);
        assert_eq!(AppPage::from_name("Reset"), None);
        assert_eq!(AppPage::ALL.map(AppPage::prefix), ["fb_reset_", "fb_verify_", "fb_email_", "fb_invite_", "fb_setup_"]);
    }
}
