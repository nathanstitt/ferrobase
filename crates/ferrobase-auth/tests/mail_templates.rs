//! The templates of the mail of auth (part 1e-3, Task 5): the defaults keep the texts of part 1c, an app file replaces
//! a default, an unknown value stops the load, and the capture line and the `Debug` text of a mail hold what they
//! must. No test waits on real time: the server's clock is a `TestClock`.
use ferrobase_auth::{
    mail::{AUTH_TEMPLATES, MailKind, MailValues},
    test_support::{NewTestUser, SettingsPatch, TestAuth},
};
use ferrobase_mail::templates::{RenderFault, TEMPLATE_FUEL, TemplateError, Templates, to_value};
use serde_json::json;

const LINK: &str = "https://a.example/r?t=T";

/// The subject and the text that part 1c gave for each kind, for the issuer `Acme` and the link `LINK`.
const OF_1C: &[(&str, &str, &str)] = &[
    (
        "reset",
        "Reset your password",
        "Somebody asked to reset the password of your account at Acme. To set a new password, use this before it \
         expires:\n\nhttps://a.example/r?t=T\n\nIf you did not ask for this, do nothing: your password stays.",
    ),
    ("verify", "Verify your email address", "To verify the email address of your account at Acme, use this:\n\nhttps://a.example/r?t=T"),
    (
        "email_change",
        "Confirm your new email address",
        "Somebody asked to change the email address of an account at Acme to this address. To confirm the change, \
         use this before it expires:\n\nhttps://a.example/r?t=T\n\nIf you did not ask for this, do nothing.",
    ),
    (
        "email_change_notice",
        "Your email address is changing",
        "Somebody asked to change the email address of your account at Acme to another address. The change happens \
         only when the new address confirms it. If you did not ask for this, change your password and sign out \
         everywhere.",
    ),
    (
        "email_in_use",
        "An account has this address",
        "Somebody asked to change the email address of an account at Acme to this address, but an account with \
         this address exists. Nothing was changed. If you did not ask for this, do nothing.",
    ),
    (
        "email_changed",
        "Your email address changed",
        "The email address of your account at Acme changed to another address. This address no longer signs \
         in and gets no more mail of the account. If you did not do this, contact an administrator of Acme at \
         once.",
    ),
    ("invite", "You are invited", "You are invited to Acme. To accept, use this:\n\nhttps://a.example/r?t=T"),
    (
        "password_changed",
        "Your password changed",
        "The password of your account at Acme changed. Each other session of your account ended. If you did not \
         do this, reset your password at once.",
    ),
    ("recovery_used", "A recovery code was used", "A recovery code of your account at Acme was used to sign in."),
    (
        "mfa_reset",
        "Your second factor was removed",
        "A manager removed the second factor of your account at Acme. Each session of your account ended.",
    ),
    (
        "impersonation_notice",
        "An administrator signed in as you",
        "An administrator of Acme, Bob, signed in as you at 1970-01-01 00:00 UTC to give support. The session ends \
         after at most one hour. If you did not expect this, contact another administrator of Acme.",
    ),
    ("otp", "Your sign-in code", "Your code to sign in to Acme is:\n\n123456"),
];

fn values_for(name: &str) -> MailValues {
    match name {
        "otp" => MailValues { code: Some("123456".into()), ..MailValues::default() },
        "impersonation_notice" => {
            MailValues { actor: Some("Bob".into()), at: Some("1970-01-01 00:00 UTC".into()), ..MailValues::default() }
        }
        _ => MailValues { link: Some(LINK.into()), token: Some("T".into()), ..MailValues::default() },
    }
}

/// A1: each default renders the text of part 1c, with no HTML part.
#[test]
fn the_defaults_keep_the_texts_of_1c() {
    let templates = Templates::load(None, AUTH_TEMPLATES).expect("the defaults load");
    assert_eq!(OF_1C.len(), 12);
    for (name, subject, text) in OF_1C {
        let rendered = templates.render(name, &values_for(name).json("Acme")).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(&rendered.subject, subject, "{name}");
        assert_eq!(&rendered.text, text, "{name}");
        assert_eq!(rendered.html, None, "{name}");
    }
}

/// A1, second case: a token kind with no link shows the token where the link was.
#[test]
fn a_kind_with_no_link_shows_the_token() {
    let templates = Templates::load(None, AUTH_TEMPLATES).expect("the defaults load");
    let values = MailValues { token: Some("T".into()), ..MailValues::default() };
    for name in ["reset", "verify", "email_change", "invite"] {
        let rendered = templates.render(name, &values.json("Acme")).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(rendered.text.contains("\n\nT"), "{name}: {}", rendered.text);
        assert!(!rendered.text.contains("https://"), "{name}: {}", rendered.text);
    }
}

/// A2: a file of the app replaces the default, the HTML part escapes the name, and the minutes are the minutes of the
/// token.
#[tokio::test]
async fn an_app_template_with_html() {
    let dir = tempfile::tempdir().expect("a directory");
    std::fs::write(
        dir.path().join("reset.txt"),
        "Subject: Reset at {{ issuer }}\n\nHi {{ user.name }}, use {{ link }} within {{ minutes }} minutes",
    )
    .expect("reset.txt");
    std::fs::write(dir.path().join("reset.html"), "<p>Hi {{ user.name }}</p>").expect("reset.html");
    let auth = TestAuth::start(
        SettingsPatch::default().mail_dir(dir.path()).set("auth.urls.reset", "https://app.example.test/reset#token={token}"),
    )
    .await;
    let user = auth.make_user_with(NewTestUser { email: Some("ann@example.test".into()), ..NewTestUser::default() }).await;
    let signed = auth.sign_in(&user).await;
    let renamed = auth
        .http()
        .with_bearer(&signed.access_token)
        .send("PATCH", "/api/auth/me", Some("application/json"), serde_json::to_vec(&json!({"name": "<b>Ann</b>"})).expect("json"))
        .await;
    assert_eq!(renamed.status, 200, "{renamed:?}");
    let asked = auth.http().post("/api/auth/password/reset/request", &json!({"email": "ann@example.test"})).await;
    assert_eq!(asked.status, 202, "{asked:?}");
    let mails: Vec<_> = auth.mails().await.into_iter().filter(|mail| mail.kind == MailKind::Reset).collect();
    assert_eq!(mails.len(), 1, "{mails:?}");
    let mail = &mails[0];
    assert_eq!(mail.subject, "Reset at app.example.test");
    assert!(mail.text.contains("Hi <b>Ann</b>"), "{}", mail.text);
    assert!(mail.text.contains("within 30 minutes"), "{}", mail.text);
    // `minijinja` escapes the slash too (`&#x2f;`); the text is still plain HTML escape.
    assert_eq!(mail.html.as_deref(), Some("<p>Hi &lt;b&gt;Ann&lt;&#x2f;b&gt;</p>"));
}

/// A3: a file of a kind that names an unknown value stops the load.
#[test]
fn an_unknown_value_stops_the_load() {
    let dir = tempfile::tempdir().expect("a directory");
    std::fs::write(dir.path().join("otp.txt"), "Subject: x\n\n{{ secret }}").expect("otp.txt");
    let error = Templates::load(Some(dir.path()), AUTH_TEMPLATES).expect_err("the load fails");
    assert!(matches!(&error, TemplateError::Render { name, fault: RenderFault::Undefined } if name == "otp"), "{error:?}");
}

/// A4: the capture line of a default mail has no `html` and no `reply_to`, and its `Debug` text has the kind only.
#[tokio::test]
async fn the_capture_line_and_debug() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user_with(NewTestUser { email: Some("bea@example.test".into()), ..NewTestUser::default() }).await;
    let asked = auth.http().post("/api/auth/password/reset/request", &json!({"email": user.email})).await;
    assert_eq!(asked.status, 202, "{asked:?}");
    let mails: Vec<_> = auth.mails().await.into_iter().filter(|mail| mail.kind == MailKind::Reset).collect();
    assert_eq!(mails.len(), 1, "{mails:?}");
    let line = serde_json::to_value(&mails[0]).expect("json");
    let keys = line.as_object().expect("an object");
    assert!(keys.contains_key("subject") && keys.contains_key("text"), "{line}");
    assert!(!keys.contains_key("html") && !keys.contains_key("reply_to"), "{line}");
    assert_eq!(line["subject"], "Reset your password");
    let debug = format!("{:?}", mails[0]);
    assert!(!debug.contains("Reset your password"), "{debug}");
    assert!(debug.contains("Reset"), "{debug}");
}

/// A5: the kind of a mail of server code.
#[test]
fn the_kind_app() {
    assert_eq!(serde_json::to_value(MailKind::App).expect("json"), json!("app"));
    assert_eq!(MailKind::App.name(), "app");
    for (name, ..) in OF_1C {
        assert!(AUTH_TEMPLATES.iter().any(|fixed| fixed.name == *name), "{name}");
    }
}

/// B5 (carried from Task 1): the default reset template takes less than a tenth of the fuel limit. The test lowers the
/// fuel until the render fails.
#[test]
fn the_default_reset_takes_a_tenth_of_the_fuel() {
    let reset = AUTH_TEMPLATES.iter().find(|fixed| fixed.name == "reset").expect("the default reset template");
    let (subject, body) = reset.text.strip_prefix("Subject: ").and_then(|rest| rest.split_once("\n\n")).expect("a subject and a body");
    let context = to_value(&(reset.sample)());
    let fuel_of = |source: &str| {
        let renders = |fuel: u64| {
            let mut env = minijinja::Environment::new();
            env.set_fuel(Some(fuel));
            env.set_undefined_behavior(minijinja::UndefinedBehavior::Strict);
            env.render_str(source, &context).is_ok()
        };
        let (mut low, mut high) = (0, TEMPLATE_FUEL);
        assert!(renders(high), "the template renders with the whole fuel");
        while low < high {
            let middle = low + (high - low) / 2;
            if renders(middle) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        low
    };
    let (for_subject, for_body) = (fuel_of(subject), fuel_of(body));
    assert!(for_body > 0, "the body takes some fuel");
    assert!(for_subject < TEMPLATE_FUEL / 10 && for_body < TEMPLATE_FUEL / 10, "subject {for_subject}, body {for_body}");
}
