//! The hand-off of a mail link to the native app (`auth.app.scheme`, `auth.app.link`): the links of the mails and of
//! the setup line go to the page `/api/auth/open/<page>` of the server, with the token after `#`; the page is fixed HTML
//! with strict headers, and it is not there while the hand-off is off.
use data_encoding::BASE64;
use ferrobase_auth::{
    app_link::AppPage,
    mail_tokens::{MailTokenKind, link},
    settings::AuthSettings,
    test_support::{Reply, SettingsPatch, TestAuth},
};
use ferrobase_config::Layers;
use sha2::{Digest as _, Sha256};

const PUBLIC: &str = "https://app.example.test";

/// The link of the app in the tests. The `&` shows that the page escapes the text of an attribute.
const LINK: &str = "tinycld://a/{page}?server={server}&v=1";

fn settings(pairs: &[(&str, &str)]) -> AuthSettings {
    let mut flags = vec![("http.publicUrl".to_string(), PUBLIC.to_string())];
    flags.extend(pairs.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())));
    let layers = Layers { flags, flag_names: AuthSettings::flag_names(), ..Layers::default() };
    AuthSettings::load(&layers, &AuthSettings::test_registry())
        .unwrap_or_else(|error| panic!("the settings do not load: {}", error.message))
}

const APP: [(&str, &str); 2] = [("auth.app.scheme", "tinycld"), ("auth.app.link", LINK)];

/// Each mail kind, its page, its key of `auth.urls.*`, and a token of its prefix.
const KINDS: [(MailTokenKind, &str, &str, &str); 4] = [
    (MailTokenKind::Reset, "reset", "auth.urls.reset", "fb_reset_abc"),
    (MailTokenKind::Verify, "verify", "auth.urls.verify", "fb_verify_abc"),
    (MailTokenKind::EmailChange, "email-change", "auth.urls.emailChange", "fb_email_abc"),
    (MailTokenKind::Invite, "invite", "auth.urls.invite", "fb_invite_abc"),
];

/// With the hand-off on, the link of each mail kind is the page of the server, with or without a template of the kind.
/// With it off, the link is the one of the template, or none (the positive control: nothing changes).
#[test]
fn mail_links_with_and_without_the_app() {
    for (kind, page, key, token) in KINDS {
        let template = format!("{PUBLIC}/{page}#token={{token}}");
        let web = format!("{PUBLIC}/{page}#token={token}");
        let open = format!("{PUBLIC}/api/auth/open/{page}#token={token}");
        assert_eq!(link(kind, &settings(&[]), token), None, "{page}: off, no template");
        assert_eq!(link(kind, &settings(&[(key, &template)]), token), Some(web), "{page}: off, a template");
        assert_eq!(link(kind, &settings(&APP), token), Some(open.clone()), "{page}: on, no template");
        let both = [APP[0], APP[1], (key, template.as_str())];
        assert_eq!(link(kind, &settings(&both), token), Some(open), "{page}: on, a template");
    }
}

fn app_patch() -> SettingsPatch {
    SettingsPatch::default().set("auth.app.scheme", "tinycld").set("auth.app.link", LINK)
}

/// With the hand-off on, the setup line has the page of the server, with the setup token after `#`; the token is the
/// one that R21 takes.
#[tokio::test]
async fn setup_line_with_the_app() {
    let auth = TestAuth::start(app_patch().set("auth.urls.setup", "https://app.example.test/setup#token={token}")).await;
    let line = auth.auth().setup_token_line().expect("a read").expect("the setup line");
    let shown = line.strip_prefix(ferrobase_auth::setup::SETUP_LINE_PREFIX).expect("the prefix");
    let token = shown.strip_prefix("https://app.example.test/api/auth/open/setup#token=").unwrap_or_else(|| panic!("the line: {shown}"));
    assert!(token.starts_with("fb_setup_") && token.len() > 20, "{token}");
    let body = serde_json::json!({
        "token": token,
        "id": ferrobase_data::test_id("owner"),
        "email": "owner@example.test",
        "name": "owner",
        "password": "a long password of the first owner",
    });
    let reply = auth.http().post("/api/auth/setup", &body).await;
    assert_eq!(reply.status, 200, "R21 takes the token of the line: {reply:?}");
}

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

fn text(reply: &Reply) -> String {
    String::from_utf8_lossy(&reply.body).into_owned()
}

/// The text between `start` and `end` in `body`.
fn between<'a>(body: &'a str, start: &str, end: &str) -> &'a str {
    let from = body.find(start).unwrap_or_else(|| panic!("no {start} in {body}")) + start.len();
    let to = body[from..].find(end).unwrap_or_else(|| panic!("no {end} after {start}")) + from;
    &body[from..to]
}

fn hash(text: &str) -> String {
    format!("'sha256-{}'", BASE64.encode(&Sha256::digest(text.as_bytes())))
}

/// With the hand-off off, the page is 404 `not_found` as JSON.
#[tokio::test]
async fn open_page_is_not_found_when_off() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    for page in AppPage::ALL {
        let reply = auth.http().get(&format!("/api/auth/open/{}", page.name())).await;
        assert_eq!((reply.status, code(&reply)), (404, "not_found".to_string()), "{page:?}");
    }
}

/// With the hand-off on, a page that is not one of the pages is 404, and a method other than GET and HEAD is the JSON
/// 404 of the router.
#[tokio::test]
async fn open_page_unknown_page_and_method() {
    let auth = TestAuth::start(app_patch()).await;
    let paths = ["/api/auth/open/nope", "/api/auth/open/email_change", "/api/auth/open/Reset", "/api/auth/open/", "/api/auth/open/reset/x"];
    for path in paths {
        let reply = auth.http().get(path).await;
        assert_eq!((reply.status, code(&reply)), (404, "not_found".to_string()), "{path}");
    }
    let reply = auth.http().send("POST", "/api/auth/open/reset", Some("application/json"), b"{}".to_vec()).await;
    assert_eq!((reply.status, code(&reply)), (404, "not_found".to_string()), "POST");
    // The positive control.
    assert_eq!(auth.http().get("/api/auth/open/reset").await.status, 200);
}

/// With the hand-off on, each page is the fixed HTML with its headers. The policy has the hash of the one inline script
/// and of the one inline style. The attributes hold the app URL of the page, the prefix of its tokens and the web
/// template of its kind, escaped; the body holds no token.
#[tokio::test]
async fn open_page_for_each_page() {
    let auth = TestAuth::start(app_patch().set("auth.urls.reset", "https://app.example.test/reset?x=1#token={token}")).await;
    for page in AppPage::ALL {
        let reply = auth.http().get(&format!("/api/auth/open/{}", page.name())).await;
        assert_eq!(reply.status, 200, "{page:?}: {reply:?}");
        for (name, value) in [
            ("content-type", "text/html; charset=utf-8"),
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
            ("x-content-type-options", "nosniff"),
            ("x-frame-options", "DENY"),
        ] {
            assert_eq!(reply.header(name), Some(value), "{page:?}: {name}");
        }
        let body = text(&reply);
        let policy = reply.header("content-security-policy").unwrap_or_else(|| panic!("{page:?}: no policy"));
        let script = between(&body, "<script>", "</script>");
        let style = between(&body, "<style>", "</style>");
        assert_eq!(body.matches("<script").count(), 1, "one script");
        assert_eq!(body.matches("<style").count(), 1, "one style");
        assert_eq!(
            policy,
            format!(
                "default-src 'none'; script-src {}; style-src {}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
                hash(script),
                hash(style)
            ),
            "{page:?}"
        );
        let app = format!("tinycld://a/{}?server=https%3A%2F%2Fapp.example.test&amp;v=1", page.name());
        assert!(body.contains(&format!("data-app=\"{app}\"")), "{page:?}: the app URL, escaped: {body}");
        assert!(body.contains(&format!("data-prefix=\"{}\"", page.prefix())), "{page:?}: the prefix");
        let web = if page == AppPage::Reset { "https://app.example.test/reset?x=1#token={token}" } else { "" };
        assert!(body.contains(&format!("data-web=\"{web}\"")), "{page:?}: the web template");
        assert!(!body.contains("&v=1") && !body.contains("token=fb_"), "{page:?}: no raw & and no token");
        assert!(!script.contains("tinycld") && !script.contains("fb_"), "{page:?}: no data in the script");
        assert!(!body.contains("http-equiv=\"refresh\"") && !script.contains("setTimeout"), "{page:?}: no automatic move");
        let head = auth.http().send("HEAD", &format!("/api/auth/open/{}", page.name()), None, Vec::new()).await;
        assert_eq!((head.status, head.header("content-type")), (200, Some("text/html; charset=utf-8")), "{page:?}: HEAD");
        assert!(head.body.is_empty(), "{page:?}: HEAD has no body");
    }
}
