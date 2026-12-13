//! The templates of the mail of auth (part 1e-3, Task 5): the defaults keep the texts of part 1c, an app file replaces
//! a default, an unknown value stops the load, and the capture line and the `Debug` text of a mail hold what they
//! must. No test waits on real time: the server's clock is a `TestClock`.
use ferrobase_auth::{
    mail::{AUTH_TEMPLATES, MailKind, MailValues},
    test_support::{NewTestUser, SettingsPatch, TestAuth},
};
use ferrobase_mail::templates::{RenderFault, TEMPLATE_FUEL, TemplateError, Templates};
use serde_json::json;
use std::{
    io::Write,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use zeroize::Zeroizing;

/// The log lines of this test binary (one global subscriber: a mail job runs on a thread of the blocking pool).
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The text that the global subscriber has caught so far.
fn logged() -> String {
    static LINES: OnceLock<Lines> = OnceLock::new();
    let lines = LINES.get_or_init(|| {
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt().with_writer(move || writer.clone()).with_ansi(false).finish();
        // Another test of the binary may have set one: then the text of this one stays empty and the test says so.
        let _ = tracing::subscriber::set_global_default(subscriber);
        lines
    });
    String::from_utf8_lossy(&lines.0.lock().expect("lock")).into_owned()
}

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
        "otp" => MailValues { code: Some(Zeroizing::new("123456".to_string())), ..MailValues::default() },
        "impersonation_notice" => {
            MailValues { actor: Some("Bob".into()), at: Some("1970-01-01 00:00 UTC".into()), ..MailValues::default() }
        }
        _ => MailValues { link: Some(LINK.into()), token: Some(Zeroizing::new("T".to_string())), ..MailValues::default() },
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
    let values = MailValues { token: Some(Zeroizing::new("T".to_string())), ..MailValues::default() };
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

/// A6: the templates of auth and the kinds of auth have one source. Each kind but `App` is in `MailKind::AUTH` and has
/// the template of its name, in the same order; the `match` has no `_` arm, so a new kind fails to compile here until
/// it is placed.
#[test]
fn each_kind_of_auth_has_its_template() {
    let is_auth = |kind: MailKind| match kind {
        MailKind::Reset
        | MailKind::Verify
        | MailKind::EmailChange
        | MailKind::EmailChangeNotice
        | MailKind::EmailInUse
        | MailKind::EmailChanged
        | MailKind::Invite
        | MailKind::PasswordChanged
        | MailKind::RecoveryUsed
        | MailKind::MfaReset
        | MailKind::ImpersonationNotice
        | MailKind::Otp => true,
        MailKind::App => false,
    };
    assert!(!MailKind::AUTH.is_empty());
    assert_eq!(MailKind::AUTH.len(), AUTH_TEMPLATES.len());
    assert!(MailKind::AUTH.iter().all(|kind| is_auth(*kind)));
    let names: Vec<_> = MailKind::AUTH.iter().map(|kind| kind.name()).collect();
    let templates: Vec<_> = AUTH_TEMPLATES.iter().map(|fixed| fixed.name).collect();
    assert_eq!(names, templates);
    assert_eq!(MailKind::AUTH.len(), 12);
}

/// B5 (carried from Task 1): the default reset template takes less than a tenth of the fuel limit. The test lowers the
/// fuel of the real engine until the render fails; the render of one part gets the whole limit, so the least fuel
/// that renders is the fuel of the part that takes the most.
#[test]
fn the_default_reset_takes_a_tenth_of_the_fuel() {
    let reset = AUTH_TEMPLATES.iter().find(|fixed| fixed.name == "reset").expect("the default reset template");
    let sample = (reset.sample)();
    let renders = |fuel: u64| {
        let templates = Templates::load(None, AUTH_TEMPLATES).expect("the defaults load").with_fuel(fuel);
        templates.render("reset", &sample).is_ok()
    };
    assert!(renders(TEMPLATE_FUEL), "the template renders with the whole fuel");
    assert!(!renders(0), "no fuel: no render");
    let (mut low, mut high) = (0, TEMPLATE_FUEL);
    while low < high {
        let middle = low + (high - low) / 2;
        if renders(middle) {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    assert!(low > 0 && low < TEMPLATE_FUEL / 10, "the default reset takes {low} of {TEMPLATE_FUEL}");
}

/// A user with `email` and the shown name `name`, signed in.
async fn named_user(auth: &TestAuth, email: &str, name: &str) -> ferrobase_auth::test_support::Signed {
    let user = auth.make_user_with(NewTestUser { email: Some(email.into()), ..NewTestUser::default() }).await;
    let signed = auth.sign_in(&user).await;
    let renamed = auth
        .http()
        .with_bearer(&signed.access_token)
        .send("PATCH", "/api/auth/me", Some("application/json"), serde_json::to_vec(&json!({"name": name})).expect("json"))
        .await;
    assert_eq!(renamed.status, 200, "{renamed:?}");
    signed
}

/// The directory of an app with the given mail files.
fn app_mail(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a directory");
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).expect("a template file");
    }
    dir
}

/// Review 1, items 1 and 5: the mail "an account has this address" greets the holder of the taken address by the
/// holder's own name, never the name of the caller; the mail to a new address that is not verified yet has no name.
#[tokio::test]
async fn the_holder_gets_the_name_of_the_holder() {
    let dir = app_mail(&[
        ("email_in_use.txt", "Subject: Taken\n\nHi [{{ user.name }}]"),
        ("email_change.txt", "Subject: Confirm\n\nHi [{{ user.name }}] {{ token }}"),
    ]);
    let auth = TestAuth::start(SettingsPatch::default().mail_dir(dir.path())).await;
    named_user(&auth, "holder@example.test", "Holly Holder").await;
    let caller = named_user(&auth, "caller@example.test", "Carl Caller").await;
    let bearer = auth.http().with_bearer(&caller.access_token);
    let taken = bearer.post("/api/auth/email/change/request", &json!({"email": "holder@example.test"})).await;
    assert_eq!(taken.status, 202, "{taken:?}");
    let fresh = bearer.post("/api/auth/email/change/request", &json!({"email": "fresh@example.test"})).await;
    assert_eq!(fresh.status, 202, "{fresh:?}");
    let mails = auth.mails().await;
    let in_use: Vec<_> = mails.iter().filter(|mail| mail.kind == MailKind::EmailInUse && mail.to == "holder@example.test").collect();
    assert_eq!(in_use.len(), 1, "{mails:?}");
    assert_eq!(in_use[0].text, "Hi [Holly Holder]");
    let change: Vec<_> = mails.iter().filter(|mail| mail.kind == MailKind::EmailChange && mail.to == "fresh@example.test").collect();
    assert_eq!(change.len(), 1, "{mails:?}");
    assert!(change[0].text.starts_with("Hi [] fb_email_"), "{}", change[0].text);
}

/// A template that passes the sample of the load but fails for a real mail: here the sample has a link and the server
/// has no URL template, so `link` is none and `nothere` has no value.
const FAILS_WITHOUT_A_LINK: &str = "Subject: Reset\n\n{% if link is not none %}{{ link }}{% else %}{{ nothere }}{% endif %}";

/// Review 1, item 3: a render that fails sends no mail, writes one `mail.failed` event, leaves the operation done, and
/// puts no address or token in the event or the log.
#[tokio::test]
async fn a_failed_render_sends_nothing_and_leaks_nothing() {
    let _ = logged();
    let dir = app_mail(&[("reset.txt", FAILS_WITHOUT_A_LINK)]);
    let auth = TestAuth::start(SettingsPatch::default().mail_dir(dir.path())).await;
    let user = auth.make_user_with(NewTestUser { email: Some("fail.one@example.test".into()), ..NewTestUser::default() }).await;
    let asked = auth.http().post("/api/auth/password/reset/request", &json!({"email": user.email})).await;
    assert_eq!(asked.status, 202, "{asked:?}");
    let mails = auth.mails().await;
    auth.mail_events_settled().await;
    assert!(mails.iter().all(|mail| mail.kind != MailKind::Reset), "{mails:?}");
    let failed: Vec<_> = auth.events().into_iter().filter(|event| event.event == "mail.failed").collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].detail, json!({"kind": "reset"}));
    let text = format!("{failed:?}");
    assert!(!text.contains("fail.one") && !text.contains("fb_reset"), "{text}");
    let log = logged();
    assert!(log.contains("a mail was not rendered"), "the warning: {log}");
    assert!(!log.contains("fail.one@example.test") && !log.contains("fb_reset"), "{log}");
}

/// Review 1, item 6: a template that fails again and again writes one event and one warning for each kind in a
/// minute of the service clock; the next line tells how many failures it left out.
#[tokio::test]
async fn a_failing_template_is_reported_once_a_minute() {
    let _ = logged();
    let dir = app_mail(&[("reset.txt", FAILS_WITHOUT_A_LINK)]);
    let auth = TestAuth::start(SettingsPatch::default().mail_dir(dir.path())).await;
    let user = auth.make_user_with(NewTestUser { email: Some("cap@example.test".into()), ..NewTestUser::default() }).await;
    let count = |auth: &TestAuth| auth.events().into_iter().filter(|event| event.event == "mail.failed").count();
    // The mail limit of an address lets 3 requests of an hour send: two in the minute, one after it.
    for expected in [1, 1] {
        let asked = auth.http().post("/api/auth/password/reset/request", &json!({"email": user.email})).await;
        assert_eq!(asked.status, 202, "{asked:?}");
        auth.mails().await;
        auth.mail_events_settled().await;
        assert_eq!(count(&auth), expected);
    }
    auth.clock().advance(Duration::from_secs(61));
    let asked = auth.http().post("/api/auth/password/reset/request", &json!({"email": user.email})).await;
    assert_eq!(asked.status, 202, "{asked:?}");
    auth.mails().await;
    auth.mail_events_settled().await;
    assert_eq!(count(&auth), 2);
    assert!(logged().contains("suppressed_before=1"), "{}", logged());
}
