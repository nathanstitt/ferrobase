//! The mail of server code in the binary (plan 1e-3, Task 9, a security task): what server code may send, to whom, and
//! how often. The calls are `AppMail::send` on a `MailService` made with `open`.
//!
//! No test sleeps or polls. The rate window runs on a `TestClock` that the test moves; each wait is an event of the sink
//! or an answer, and `HANG_GUARD` ends a wait on a failure path only. Each sink holds its port for the whole test.
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use ferrobase::mail_service::{AuthCredentials, MailService};
use ferrobase::mail_settings::{MailSettings, MailTransport};
use ferrobase_auth::mail::{AUTH_TEMPLATES, Mail, MailKind};
use ferrobase_data::TestClock;
use ferrobase_js::mail::{AppMail, AppMailContent, AppMailRefusal, AppMailRequest, AppMailSent};
use ferrobase_mail::sink::{SinkOptions, SmtpSink};
use ferrobase_mail::smtp::Security;
use ferrobase_mail::templates::Templates;
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::Capturing;
use serde_json::{Value, json};

async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what} did not end"))
}

/// A service, with the data directory and the app directory that it reads.
struct Scene {
    data: tempfile::TempDir,
    _app: tempfile::TempDir,
    clock: TestClock,
    service: Arc<MailService>,
}

fn smtp_settings(port: u16) -> MailSettings {
    MailSettings {
        transport: MailTransport::Smtp,
        from: Some("Acme <noreply@a.example>".to_owned()),
        reply_to: Some("help@a.example".to_owned()),
        host: Some("127.0.0.1".to_owned()),
        port,
        security: Security::None,
        ..MailSettings::default()
    }
}

fn scene(settings: &MailSettings) -> Scene {
    let app = ferrobase_testlog::private_tempdir();
    let mail = app.path().join("mail");
    std::fs::create_dir(&mail).unwrap();
    std::fs::write(mail.join("welcome.txt"), "Subject: Hi {{ name }}\n\nHello {{ name }}").unwrap();
    let nested = "{% for i in range(100000) %}{% for j in range(100000) %}x{% endfor %}{% endfor %}";
    std::fs::write(mail.join("loop.txt"), format!("Subject: Loop\n\n{nested}")).unwrap();
    let templates = Arc::new(Templates::load(Some(&mail), AUTH_TEMPLATES).unwrap());
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(1_000_000);
    let service = MailService::open(
        settings,
        data.path(),
        templates,
        "a.example",
        AuthCredentials::new("probe.secret"),
        Arc::new(clock.clone()),
        None,
    )
    .unwrap();
    Scene { data, _app: app, clock, service }
}

fn given(to: &str, subject: &str) -> AppMailRequest {
    AppMailRequest {
        to: to.to_owned(),
        reply_to: None,
        content: AppMailContent::Given { subject: subject.to_owned(), text: "Hello".to_owned(), html: None },
    }
}

fn template(to: &str, name: &str, data: Value) -> AppMailRequest {
    AppMailRequest { to: to.to_owned(), reply_to: None, content: AppMailContent::Template { name: name.to_owned(), data } }
}

async fn send(scene: &Scene, request: AppMailRequest) -> Result<AppMailSent, AppMailRefusal> {
    guarded("the send", AppMail::send(&*scene.service, request)).await
}

fn refusal_code(answer: Result<AppMailSent, AppMailRefusal>) -> &'static str {
    answer.expect_err("the mail was refused").code
}

fn captured_lines(scene: &Scene) -> Vec<Value> {
    let text = std::fs::read_to_string(scene.data.path().join("captured-mail.jsonl")).unwrap();
    text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

/// P1: the capture transport keeps the mail of server code, and sends none.
#[tokio::test]
async fn capture_keeps_the_app_mail() {
    let scene = scene(&MailSettings::default());
    let sent = send(&scene, template("ann@b.example", "welcome", json!({ "name": "Ann" }))).await;
    assert_eq!(sent, Ok(AppMailSent { transport: "capture", code: None }));
    let lines = captured_lines(&scene);
    let last = lines.last().expect("a line was captured");
    assert_eq!(last["kind"], "app");
    assert_eq!(last["to"], "ann@b.example");
    assert_eq!(last["subject"], "Hi Ann");
}

/// P2: the SMTP transport gives the answer code; the From is always `mail.from`, the Reply-To is the one of the call or
/// else `mail.replyTo`.
#[tokio::test]
async fn smtp_to_the_sink() {
    let sink = SmtpSink::start(SinkOptions::default()).await.unwrap();
    let scene = scene(&smtp_settings(sink.port()));
    let mut request = given("ann@b.example", "Hi");
    request.reply_to = Some("r@b.example".to_owned());
    assert_eq!(send(&scene, request).await, Ok(AppMailSent { transport: "smtp", code: Some(250) }));
    assert_eq!(send(&scene, given("ann@b.example", "Hi")).await, Ok(AppMailSent { transport: "smtp", code: Some(250) }));
    let messages = sink.messages();
    assert_eq!(messages.len(), 2, "{messages:?}");
    for message in &messages {
        assert!(message.data.contains("From: Acme <noreply@a.example>"), "{}", message.data);
        assert!(message.data.contains("To: ann@b.example"), "{}", message.data);
    }
    assert!(messages[0].data.contains("Reply-To: r@b.example"), "{}", messages[0].data);
    assert!(messages[1].data.contains("Reply-To: help@a.example"), "{}", messages[1].data);
    assert!(!messages[1].data.contains("r@b.example"), "{}", messages[1].data);
}

/// P3: the rate window. A send that fails on its address counts too.
#[tokio::test]
async fn the_rate() {
    let settings = MailSettings { sends_per_minute: 2, ..MailSettings::default() };
    let scene = scene(&settings);
    assert!(send(&scene, given("ann@b.example", "Hi")).await.is_ok());
    assert!(send(&scene, given("ann@b.example", "Hi")).await.is_ok());
    let over = send(&scene, given("ann@b.example", "Hi")).await.expect_err("the third send is over the rate");
    assert_eq!(over.code, "rate_limited");
    assert_eq!(over.message, "server code sends at most 2 mails a minute (mail.sendsPerMinute)");
    scene.clock.advance(Duration::from_millis(60_000));
    assert!(send(&scene, given("ann@b.example", "Hi")).await.is_ok(), "a new window starts");

    // The twin: a bad address uses one of the two sends of the window.
    let scene = self::scene(&settings);
    assert_eq!(refusal_code(send(&scene, given("not an address", "Hi")).await), "invalid_request");
    assert!(send(&scene, given("ann@b.example", "Hi")).await.is_ok());
    assert_eq!(refusal_code(send(&scene, given("ann@b.example", "Hi")).await), "rate_limited");
}

/// P4: server code cannot use a template of auth; an unknown name, a loop and bad addresses and subjects are refused with
/// their own codes, each before a transport.
#[tokio::test]
async fn templates_of_auth_and_unknown_names() {
    let scene = scene(&MailSettings::default());
    // The probe of the review: a phishing reset mail with a link of the attacker.
    let probe = template("ann@b.example", "reset", json!({ "link": "https://evil.example/x" }));
    let refused = send(&scene, probe).await.expect_err("a template of auth is refused");
    assert_eq!(refused.code, "invalid_request");
    assert_eq!(refused.message, "a template of auth cannot be sent by server code");
    assert!(!MailKind::AUTH.is_empty());
    for kind in MailKind::AUTH {
        let name = kind.name();
        assert_eq!(refusal_code(send(&scene, template("ann@b.example", name, json!({}))).await), "invalid_request", "{name}");
    }
    assert_eq!(refusal_code(send(&scene, template("ann@b.example", "nope", json!({}))).await), "not_found");
    let looped = send(&scene, template("ann@b.example", "loop", json!({}))).await.expect_err("the loop runs out of fuel");
    assert_eq!(looped.code, "invalid_request");
    assert!(looped.message.contains("out_of_fuel"), "{}", looped.message);
    assert!(!scene.data.path().join("captured-mail.jsonl").exists() || captured_lines(&scene).is_empty(), "no mail was captured");
    // The twin: an app template goes.
    assert!(send(&scene, template("ann@b.example", "welcome", json!({ "name": "Ann" }))).await.is_ok());
}

/// P4b: a subject with a line break, and an address that is a name, a list or a bracket form, are refused with
/// `invalid_request` on each transport, never `mail_failed`.
#[tokio::test]
async fn hidden_header_text_and_address_forms() {
    let sink = SmtpSink::start(SinkOptions::default()).await.unwrap();
    for settings in [MailSettings::default(), smtp_settings(sink.port())] {
        let scene = scene(&settings);
        let bad_subjects = ["s\r\nBcc: x@y", "s\nBcc: x@y", "s\u{2028}x", "s\u{202e}x", ""];
        for subject in bad_subjects {
            let answer = send(&scene, given("ann@b.example", subject)).await;
            assert_eq!(refusal_code(answer), "invalid_request", "{subject:?}");
        }
        for to in ["A <a@b.example>", "a@b.example, c@d.example", "<a@b.example>", "a@b.example\r\nBcc: x@y", "a@ü.example"] {
            assert_eq!(refusal_code(send(&scene, given(to, "Hi")).await), "invalid_request", "{to:?}");
            let mut request = given("ann@b.example", "Hi");
            request.reply_to = Some(to.to_owned());
            assert_eq!(refusal_code(send(&scene, request).await), "invalid_request", "replyTo {to:?}");
        }
        // The twin: one good mail goes.
        assert!(send(&scene, given("ann@b.example", "Hi")).await.is_ok());
    }
    assert_eq!(sink.messages().len(), 1, "the sink took only the good mail");
}

/// P5: a refusal of the server is `mail_refused` with the code and no address; a deferral is `mail_failed`.
#[tokio::test]
async fn refusals() {
    let refusing = SmtpSink::start(SinkOptions { refuse_rcpt: Some(550), ..SinkOptions::default() }).await.unwrap();
    let scene_refused = scene(&smtp_settings(refusing.port()));
    let refused = send(&scene_refused, given("ann@b.example", "Hi")).await.expect_err("the server refuses");
    assert_eq!(refused.code, "mail_refused");
    assert!(refused.message.contains("550") && !refused.message.contains('@'), "{}", refused.message);

    let deferring = SmtpSink::start(SinkOptions { refuse_data: Some(451), ..SinkOptions::default() }).await.unwrap();
    let scene_deferred = scene(&smtp_settings(deferring.port()));
    let deferred = send(&scene_deferred, given("ann@b.example", "Hi")).await.expect_err("the server defers");
    assert_eq!(deferred.code, "mail_failed");
    assert!(deferred.message.contains("451") && !deferred.message.contains('@'), "{}", deferred.message);
}

/// P6: with a pool of 2, server code holds one connection, and a mail of auth still gets the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_connection_stays_for_auth() {
    let sink = SmtpSink::start(SinkOptions::default()).await.unwrap();
    let settings = MailSettings { pool: 2, ..smtp_settings(sink.port()) };
    let scene = scene(&settings);
    sink.hold();
    let first = ferrobase_log::spawn(AppMail::send(&*scene.service, given("ann@b.example", "One")));
    guarded("the first app mail at the gate", sink.held_reach(1)).await;
    // The app share (1 of 2) is in use: this send waits for a permit and opens no session.
    let second = ferrobase_log::spawn(AppMail::send(&*scene.service, given("ann@b.example", "Two")));

    let (answer, receive) = tokio::sync::oneshot::channel();
    let mailer = scene.service.mailer();
    ferrobase_log::spawn_thread(move || {
        let mail = Mail {
            to: "ann@b.example".to_owned(),
            kind: MailKind::PasswordChanged,
            subject: "Auth".to_owned(),
            text: "Hello".to_owned(),
            html: None,
            link: None,
            reply_to: None,
        };
        let _ = answer.send(mailer.send(mail).map_err(|error| error.0));
    });
    // With the reserve, the second held mail is the one of auth. Without it, the waiting app send would hold the second
    // connection, and the mail of auth would wait behind it.
    guarded("the mail of auth at the gate", sink.held_reach(2)).await;
    sink.open();
    assert_eq!(guarded("the auth mail", receive).await.expect("the thread answers"), Ok(()));
    assert!(guarded("the first app mail", first).await.unwrap().is_ok());
    assert!(guarded("the second app mail", second).await.unwrap().is_ok());
    guarded("the three mails", sink.messages_reach(3)).await;
    assert_eq!(sink.max_sessions(), 2, "the pool of 2 was never passed");
    // The waiting app send went last: the two held mails are the first app mail and the mail of auth.
    let messages = sink.messages();
    assert!(messages[2].data.contains("Subject: Two"), "{}", messages[2].data);
    assert!(messages[..2].iter().any(|message| message.data.contains("Subject: Auth")), "the mail of auth was not among the first two");
}

/// C1: a call that is cancelled ends its send, so its share of the connections is free at once and is never free while
/// its send still runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_call_ends_its_send() {
    let sink = SmtpSink::start(SinkOptions::default()).await.unwrap();
    let scene = scene(&MailSettings { pool: 2, ..smtp_settings(sink.port()) });
    sink.hold();
    let call = ferrobase_log::spawn(AppMail::send(&*scene.service, given("ann@b.example", "One")));
    guarded("the mail at the gate", sink.held_reach(1)).await;
    call.abort();
    // The app share is 1 of 2: a second send gets its own session only when the send of the cancelled call has ended and
    // its permit is free. (The sink does not see the close of the first socket while its session waits at the gate.)
    let next = ferrobase_log::spawn(AppMail::send(&*scene.service, given("ann@b.example", "Two")));
    guarded("the session of the next send", sink.sessions_reach(2)).await;
    sink.open();
    assert!(guarded("the next send", next).await.unwrap().is_ok());
}

/// P7: no address and no subject of a call is in a log record, and one warning of a refusal has the kind and the code.
#[tokio::test]
async fn no_address_or_subject_in_the_logs() {
    let log = Capturing::start();
    let sink = SmtpSink::start(SinkOptions::default()).await.unwrap();
    let scene_ok = scene(&smtp_settings(sink.port()));
    let mut request = given("ann@b.example", "subj-marker-p7");
    request.reply_to = Some("r@b.example".to_owned());
    send(&scene_ok, request).await.expect("the mail goes");
    let refusing = SmtpSink::start(SinkOptions { refuse_rcpt: Some(550), ..SinkOptions::default() }).await.unwrap();
    let scene_refused = scene(&smtp_settings(refusing.port()));
    let mut request = given("ann@b.example", "subj-marker-p7");
    request.reply_to = Some("r@b.example".to_owned());
    let refused = send(&scene_refused, request).await.expect_err("the server refuses");
    assert_eq!(refused.code, "mail_refused");

    let events = log.all();
    assert!(!events.is_empty(), "the capture saw events");
    for event in &events {
        let text = format!("{} {} {:?} {:?}", event.target, event.message, event.fields, event.spans);
        for marker in ["ann@b.example", "r@b.example", "subj-marker-p7"] {
            assert!(!text.contains(marker), "{marker} is in a log record: {text}");
        }
    }
    let warnings: Vec<_> = events.iter().filter(|event| event.message == "a mail of server code was not sent").collect();
    assert_eq!(warnings.len(), 1, "{events:?}");
    assert_eq!(warnings[0].level, tracing::Level::WARN);
    assert_eq!(warnings[0].field("kind"), Some("app"), "{:?}", warnings[0].fields);
    assert_eq!(warnings[0].field("code"), Some("refused"), "{:?}", warnings[0].fields);
    assert!(format!("{:?}", warnings[0].fields).contains("550"), "{:?}", warnings[0].fields);
}
