//! The page `GET /api/auth/open/{page}` (and `HEAD`): the hand-off of a mail link to the native app (`auth.app.*`).
//! A mail link goes to this page, with the token after `#`, so the token reaches no server log and no `Referer`. The
//! page is fixed HTML. Its one script reads the token from the fragment, checks its syntax, and puts it into the links
//! "Open in the app" and "Continue in the browser". Only a press of the user opens a link: there is no automatic move.
//! The data of the page (the app URL, the token prefix and the web template) is in HTML attributes, never in the
//! script, so the hash of the script in the policy is fixed. The server never reads the token.
use axum::{
    Router,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderName, HeaderValue, header},
    response::{IntoResponse, Response},
    routing::get,
};
use data_encoding::BASE64;
use sha2::{Digest as _, Sha256};

use super::{HttpState, not_found_answer};
use crate::{AuthResult, app_link::AppPage, links::Template};

/// The one inline script of the page. It reads its data from the attributes of `#open`.
const SCRIPT: &str = r"(function () {
  var data = document.getElementById('open').dataset;
  var show = function (id) { document.getElementById(id).hidden = false; };
  var head = '#token=' + data.prefix;
  var hash = location.hash;
  var rest = hash.indexOf(head) === 0 ? hash.slice(head.length) : '';
  if (!data.prefix || !/^[A-Za-z0-9_-]{1,128}$/.test(rest)) {
    show('bad');
    return;
  }
  var token = data.prefix + rest;
  history.replaceState(null, '', location.pathname);
  document.getElementById('app').href = data.app + '#token=' + token;
  if (data.web) {
    document.getElementById('web').href = data.web.replace('{token}', function () { return token; });
    show('web-part');
  } else {
    show('no-web');
  }
  show('ok');
})();";

/// The one inline style of the page.
const STYLE: &str = "body{font-family:system-ui,sans-serif;margin:0;padding:2rem 1rem;line-height:1.5;color:#1a1a1a;background:#fff}\
main{max-width:28rem;margin:0 auto}\
[hidden]{display:none}\
.button{display:inline-block;padding:.75rem 1.25rem;border-radius:.5rem;background:#1f4fbf;color:#fff;text-decoration:none;font-weight:600}\
@media (prefers-color-scheme:dark){body{color:#eee;background:#111}a{color:#9cf}.button{color:#fff}}";

/// The page before the attributes of `#open`.
const PAGE_START: &str = "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"referrer\" content=\"no-referrer\">\n\
<meta name=\"robots\" content=\"noindex\">\n<title>Open the link</title>\n<style>";

/// The page after the attributes of `#open`, up to the script.
const PAGE_BODY: &str = ">\n<h1>Open the link</h1>\n<div id=\"ok\" hidden>\n\
<p><a id=\"app\" class=\"button\" href=\"#\" rel=\"noreferrer\">Open in the app</a></p>\n\
<div id=\"web-part\" hidden>\n<p>If nothing opens, the app is not on this device. Continue in the browser.</p>\n\
<p><a id=\"web\" href=\"#\" rel=\"noreferrer\">Continue in the browser</a></p>\n</div>\n\
<p id=\"no-web\" hidden>If nothing opens, the app is not on this device. Install the app, then open the link in the mail again.</p>\n\
</div>\n<p id=\"bad\" hidden>This link is not valid.</p>\n<noscript><p>This page needs JavaScript.</p></noscript>\n</main>\n<script>";

/// The route of the page. The policy is made one time, from the fixed script and style.
pub(crate) fn routes() -> Router<HttpState> {
    let policy = policy();
    Router::new().route(
        "/open/{page}",
        get(move |State(state): State<HttpState>, page: Result<Path<String>, PathRejection>| {
            let policy = policy.clone();
            async move { open(&state, page.ok().map(|Path(page)| page).as_deref(), policy) }
        }),
    )
}

/// The `sha256` source of `text` for a policy.
fn hash(text: &str) -> String {
    format!("'sha256-{}'", BASE64.encode(&Sha256::digest(text.as_bytes())))
}

/// The content security policy of the page: only the one script and the one style, no other source, no frame.
fn policy() -> HeaderValue {
    let text = format!(
        "default-src 'none'; script-src {}; style-src {}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        hash(SCRIPT),
        hash(STYLE)
    );
    // The text is ASCII, so it is always a header value; the stricter policy is only a guard.
    HeaderValue::try_from(text).unwrap_or_else(|_| HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"))
}

/// `text` for an HTML attribute in double quotes.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// The HTML of the page with its data: the app URL, the token prefix and the web template (empty for none).
fn page_html(app: &str, prefix: &str, web: &str) -> String {
    let mut html = String::from(PAGE_START);
    html.push_str(STYLE);
    html.push_str("</style>\n</head>\n<body>\n<main id=\"open\"");
    for (name, value) in [("data-app", app), ("data-prefix", prefix), ("data-web", web)] {
        html.push_str(&format!(" {name}=\"{}\"", escape(value)));
    }
    html.push_str(PAGE_BODY);
    html.push_str(SCRIPT);
    html.push_str("</script>\n</body>\n</html>\n");
    html
}

/// The page of `page`, or `not_found` when the hand-off is off or the page is not one of [`AppPage::ALL`].
fn open(state: &HttpState, page: Option<&str>, policy: HeaderValue) -> AuthResult<Response> {
    let (Some(app), Some(page)) = (&state.settings.app, page.and_then(AppPage::from_name)) else {
        return Err(not_found_answer());
    };
    let urls = &state.settings.urls;
    let web = match page {
        AppPage::Reset => urls.reset.as_ref(),
        AppPage::Verify => urls.verify.as_ref(),
        AppPage::EmailChange => urls.email_change.as_ref(),
        AppPage::Invite => urls.invite.as_ref(),
        AppPage::Setup => urls.setup.as_ref(),
    };
    let html = page_html(app.app_url(page), page.prefix(), web.map_or("", Template::as_str));
    let mut response = html.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(HeaderName::from_static("content-security-policy"), policy);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_are_escaped() {
        assert_eq!(escape(r#"a&b<c>d"e'f"#), "a&amp;b&lt;c&gt;d&quot;e&#39;f");
        let html = page_html("x\"><script>", "fb_reset_", "");
        assert!(html.contains("data-app=\"x&quot;&gt;&lt;script&gt;\""), "{html}");
        assert_eq!(html.matches("<script").count(), 1, "{html}");
    }

    #[test]
    fn the_script_and_the_style_have_no_data() {
        // The hash of the policy is of the fixed text: data in the script would change it at each answer.
        for text in [SCRIPT, STYLE] {
            assert!(!text.contains("</"), "no end tag in the inline text");
        }
        assert!(!SCRIPT.contains("setTimeout") && !SCRIPT.contains("location.href") && !SCRIPT.contains("location.assign"));
    }
}
