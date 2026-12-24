//! The mail of server code in the binary (plan 1e-3, Task 9, a security task): what server code may send, to whom, and
//! how often. The calls are `AppMail::send` on a `MailService` made with `open`.
//!
//! No test sleeps or polls. The rate window runs on a `TestClock` that the test moves; each wait is an event of the sink
//! or an answer, and `HANG_GUARD` ends a wait on a failure path only. Each sink holds its port for the whole test.
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase::mail_service::{AuthCredentials, MailService};
use ferrobase::mail_settings::{MailSettings, MailTransport};
use ferrobase_auth::mail::{AUTH_TEMPLATES, Mail, MailKind};
use ferrobase_data::PackageName;
use ferrobase_data::TestClock;
use ferrobase_js::mail::{
    AppMail, AppMailAttachment, AppMailContent, AppMailRefusal, AppMailRequest, AppMailSent, MailOrigin, MailRecipient,
};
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
    let service =
        MailService::open(settings, data.path(), templates, "a.example", AuthCredentials::new("probe.secret"), Arc::new(clock.clone()))
            .unwrap();
    Scene { data, _app: app, clock, service }
}

fn demo() -> MailOrigin {
    MailOrigin::Package(PackageName::parse("demo").unwrap())
}

fn recipient(email: &str) -> MailRecipient {
    MailRecipient { email: email.to_owned(), name: None }
}

fn named(email: &str, name: &str) -> MailRecipient {
    MailRecipient { email: email.to_owned(), name: Some(name.to_owned()) }
}

fn recipients(emails: &[&str]) -> Vec<MailRecipient> {
    emails.iter().map(|email| recipient(email)).collect()
}

/// A request of the package `demo` to the one address `to`, with `content`.
fn request(to: &str, content: AppMailContent) -> AppMailRequest {
    AppMailRequest {
        origin: demo(),
        to: vec![recipient(to)],
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: None,
        from_name: None,
        content,
        attachments: Vec::new(),
    }
}

fn given(to: &str, subject: &str) -> AppMailRequest {
    request(to, AppMailContent::Given { subject: subject.to_owned(), text: "Hello".to_owned(), html: None })
}

fn template(to: &str, name: &str, data: Value) -> AppMailRequest {
    request(to, AppMailContent::Template { name: name.to_owned(), data })
}

/// A given mail to the addresses `to`, `cc` and `bcc`.
fn many(to: &[&str], cc: &[&str], bcc: &[&str]) -> AppMailRequest {
    AppMailRequest { to: recipients(to), cc: recipients(cc), bcc: recipients(bcc), ..given("unused@b.example", "Hi") }
}

/// An attachment `filename` of `text/plain` with `bytes`.
fn attachment(filename: &str, bytes: Vec<u8>) -> AppMailAttachment {
    AppMailAttachment { filename: filename.to_owned(), content_type: "text/plain".to_owned(), bytes: Bytes::from(bytes) }
}

/// One mail to `ann@b.example` with the attachments `attachments`.
fn with_attachments(attachments: Vec<AppMailAttachment>) -> AppMailRequest {
    AppMailRequest { attachments, ..given("ann@b.example", "Hi") }
}

/// The refusal of `answer`, which must be `code`; its message.
fn refused_with(answer: Result<AppMailSent, AppMailRefusal>, code: &str) -> String {
    let refusal = answer.expect_err("the mail was refused");
    assert_eq!(refusal.code, code, "{}", refusal.message);
    refusal.message
}

/// The lines of the capture file; none when the file is absent.
fn captured_count(scene: &Scene) -> usize {
    std::fs::read_to_string(scene.data.path().join("captured-mail.jsonl")).map_or(0, |text| text.lines().count())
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
    assert_eq!(sent, Ok(AppMailSent { transport: "capture", code: None, recipients: 1 }));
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
    request.reply_to = Some(recipient("r@b.example"));
    assert_eq!(send(&scene, request).await, Ok(AppMailSent { transport: "smtp", code: Some(250), recipients: 1 }));
    assert_eq!(send(&scene, given("ann@b.example", "Hi")).await, Ok(AppMailSent { transport: "smtp", code: Some(250), recipients: 1 }));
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
    assert_eq!(over.message, "server code sends to at most 2 recipients a minute (mail.sendsPerMinute)");
    scene.clock.advance(Duration::from_millis(60_000));
    assert!(send(&scene, given("ann@b.example", "Hi")).await.is_ok(), "a new window starts");

    // The twin: a bad address uses its slots of the window.
    let scene = self::scene(&settings);
    assert_eq!(refusal_code(send(&scene, given("not an address", "Hi")).await), "invalid_email");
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

/// P4b: a subject with a line break is refused with `invalid_request`, and an address that is a name, a list or a bracket
/// form with `invalid_email`, on each transport, never `mail_failed`.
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
            assert_eq!(refusal_code(send(&scene, given(to, "Hi")).await), "invalid_email", "{to:?}");
            let mut request = given("ann@b.example", "Hi");
            request.reply_to = Some(recipient(to));
            assert_eq!(refusal_code(send(&scene, request).await), "invalid_email", "replyTo {to:?}");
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
        let mail = Mail::auth("ann@b.example".to_owned(), MailKind::PasswordChanged, "Auth".to_owned(), "Hello".to_owned(), None, None);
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
    request.reply_to = Some(recipient("r@b.example"));
    send(&scene_ok, request).await.expect("the mail goes");
    let refusing = SmtpSink::start(SinkOptions { refuse_rcpt: Some(550), ..SinkOptions::default() }).await.unwrap();
    let scene_refused = scene(&smtp_settings(refusing.port()));
    let mut request = given("ann@b.example", "subj-marker-p7");
    request.reply_to = Some(recipient("r@b.example"));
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

/// G1: each recipient (to, cc and bcc) takes one slot of `mail.sendsPerMinute`, all of them or none.
#[tokio::test]
async fn each_recipient_takes_a_slot() {
    let scene = scene(&MailSettings { sends_per_minute: 5, ..MailSettings::default() });
    let four = many(&["ann@b.example", "amy@b.example"], &["cat@b.example"], &["bob@b.example"]);
    assert_eq!(send(&scene, four).await, Ok(AppMailSent { transport: "capture", code: None, recipients: 4 }));
    let over = refused_with(send(&scene, many(&["ann@b.example", "amy@b.example"], &[], &[])).await, "rate_limited");
    assert_eq!(over, "server code sends to at most 5 recipients a minute (mail.sendsPerMinute)");
    // The refused send took no slot: 4 + 1 fit in 5.
    assert_eq!(send(&scene, given("ann@b.example", "Hi")).await.map(|sent| sent.recipients), Ok(1));
    scene.clock.advance(Duration::from_millis(60_000));
    let five = many(&["a1@b.example", "a2@b.example"], &["a3@b.example", "a4@b.example"], &["a5@b.example"]);
    assert_eq!(send(&scene, five).await.map(|sent| sent.recipients), Ok(5), "a new window holds 5");
}

/// G2 (ruling C2): a mail to more recipients than `mail.sendsPerMinute` can never pass a window: it is `limit_exceeded`,
/// not `rate_limited`, and takes no slot.
#[tokio::test]
async fn more_recipients_than_the_rate_is_limit_exceeded() {
    let scene = scene(&MailSettings { sends_per_minute: 3, ..MailSettings::default() });
    let four = many(&["a1@b.example", "a2@b.example"], &["a3@b.example"], &["a4@b.example"]);
    let message = refused_with(send(&scene, four).await, "limit_exceeded");
    assert!(message.contains("mail.sendsPerMinute"), "{message}");
    let three = many(&["a1@b.example"], &["a2@b.example"], &["a3@b.example"]);
    assert_eq!(send(&scene, three).await.map(|sent| sent.recipients), Ok(3), "the refused mail took no slot");
}

/// G3: each limit of the settings is `limit_exceeded`, with a message that names its key and holds no value, and takes
/// no slot: with a rate of 1, one send goes after each refusal.
#[tokio::test]
async fn each_setting_limit_is_limit_exceeded_and_takes_no_slot() {
    let cases = [
        (
            MailSettings { max_recipients: 2, ..MailSettings::default() },
            many(&["a1@b.example", "a2@b.example", "a3@b.example"], &[], &[]),
            "mail.maxRecipients",
        ),
        (
            MailSettings { max_attachments: 1, ..MailSettings::default() },
            with_attachments(vec![attachment("a.txt", b"a".to_vec()), attachment("b.txt", b"b".to_vec())]),
            "mail.maxAttachments",
        ),
        (
            MailSettings { max_attachment_bytes: 10, ..MailSettings::default() },
            with_attachments(vec![attachment("a.txt", vec![b'a'; 6]), attachment("b.txt", vec![b'b'; 6])]),
            "mail.maxAttachmentBytes",
        ),
    ];
    for (settings, request, key) in cases {
        let scene = scene(&MailSettings { sends_per_minute: 1, ..settings });
        let message = refused_with(send(&scene, request).await, "limit_exceeded");
        assert!(message.contains(key), "{key}: {message}");
        assert!(!message.chars().any(|c| c.is_ascii_digit()) && !message.contains('@'), "{key}: a value is in {message}");
        assert!(send(&scene, given("ann@b.example", "Hi")).await.is_ok(), "{key}: the refused mail took no slot");
    }
}

/// G4: the size of the encoded message is checked on each transport after the build: a mail over `mail.maxMessageBytes`
/// leaves no capture line and reaches no SMTP server. The twin, under the limit, goes.
#[tokio::test]
async fn the_message_size_is_checked_on_each_transport() {
    let sink = SmtpSink::start(SinkOptions::default()).await.unwrap();
    for settings in [MailSettings::default(), smtp_settings(sink.port())] {
        let scene = scene(&MailSettings { max_message_bytes: 1_048_576, ..settings });
        // 900 000 bytes are 1 200 000 bytes of base64: over 1 MiB, though the attachment itself is under it.
        let message = refused_with(send(&scene, with_attachments(vec![attachment("big.bin", vec![7; 900_000])])).await, "limit_exceeded");
        assert!(message.contains("mail.maxMessageBytes"), "{message}");
        assert_eq!(captured_count(&scene), 0, "the refused mail left no capture line");
        assert!(sink.messages().is_empty(), "the refused mail reached no server");
        assert!(send(&scene, with_attachments(vec![attachment("small.bin", vec![7; 600_000])])).await.is_ok(), "the twin goes");
    }
    assert_eq!(sink.messages().len(), 1, "the sink took the twin only");
}

/// G5: an address that is not one bare address is `invalid_email` as a to, a cc, a bcc and a replyTo address, on each
/// transport. The twin goes.
#[tokio::test]
async fn a_bad_address_is_invalid_email() {
    let sink = SmtpSink::start(SinkOptions::default()).await.unwrap();
    for settings in [MailSettings::default(), smtp_settings(sink.port())] {
        let scene = scene(&settings);
        for bad in ["A <a@b.example>", "a@b.example, c@d.example", "a@ü.example"] {
            let as_cc = AppMailRequest { cc: vec![recipient(bad)], ..given("ann@b.example", "Hi") };
            let as_bcc = AppMailRequest { bcc: vec![recipient(bad)], ..given("ann@b.example", "Hi") };
            let as_reply = AppMailRequest { reply_to: Some(recipient(bad)), ..given("ann@b.example", "Hi") };
            for (field, request) in [("to", given(bad, "Hi")), ("cc", as_cc), ("bcc", as_bcc), ("replyTo", as_reply)] {
                let message = refused_with(send(&scene, request).await, "invalid_email");
                assert_eq!(message, format!("an address of {field} is not one bare address"), "{bad:?}");
            }
        }
        assert!(send(&scene, given("ann@b.example", "Hi")).await.is_ok(), "the twin goes");
    }
    assert_eq!(sink.messages().len(), 1, "the sink took only the good mail");
}

/// G6 (ruling C7): the capture line of a mail of server code holds each recipient, the names, the two headers and what
/// each attachment is, never its content.
#[tokio::test]
async fn the_capture_line_holds_the_new_fields() {
    let scene = scene(&MailSettings::default());
    let request = AppMailRequest {
        to: vec![named("ann@b.example", "Ann")],
        cc: vec![recipient("cat@b.example")],
        bcc: vec![recipient("bob@b.example")],
        reply_to: Some(named("r@b.example", "Desk")),
        from_name: Some("Support".to_owned()),
        attachments: vec![attachment("a.txt", b"hi".to_vec())],
        ..given("unused@b.example", "Hi")
    };
    assert_eq!(send(&scene, request).await.map(|sent| sent.recipients), Ok(3));
    let text = std::fs::read_to_string(scene.data.path().join("captured-mail.jsonl")).unwrap();
    assert!(!text.contains("aGk="), "the line holds no content of an attachment: {text}");
    let line: Value = serde_json::from_str(text.trim_end()).unwrap();
    assert_eq!(line["to"], "ann@b.example");
    assert_eq!(
        line["recipients"],
        json!({ "to": [{ "email": "ann@b.example", "name": "Ann" }], "cc": [{ "email": "cat@b.example" }], "bcc": [{ "email": "bob@b.example" }] })
    );
    assert_eq!((&line["reply_to"], &line["reply_to_name"], &line["from_name"]), (&json!("r@b.example"), &json!("Desk"), &json!("Support")));
    assert_eq!(line["headers"], json!({ "Auto-Submitted": "auto-generated", "X-Ferrobase-Origin": "package/demo" }));
    assert_eq!(
        line["attachments"],
        json!([{
            "filename": "a.txt",
            "content_type": "text/plain",
            "bytes": 2,
            "sha256": "8f434346648f6b96df89dda901c5176b10a6d83961dd3c1ac88b59b2dc327aa4",
        }])
    );
}

/// G7 (ruling C15): the service refuses a mail with no `to` and a mail with one address twice (in another case), so a
/// direct `AppMail::send` cannot skip the checks of the read. Neither takes a slot.
#[tokio::test]
async fn a_duplicate_or_no_to_is_refused_in_the_service() {
    let scene = scene(&MailSettings { sends_per_minute: 1, ..MailSettings::default() });
    let no_to = AppMailRequest { to: Vec::new(), ..given("ann@b.example", "Hi") };
    let no_to = refused_with(send(&scene, no_to).await, "invalid_request");
    assert!(no_to.contains("to"), "{no_to}");
    let twice = many(&["Ann@b.example"], &[], &["ann@b.example"]);
    let twice = refused_with(send(&scene, twice).await, "invalid_request");
    assert!(!twice.contains('@'), "{twice}");
    assert!(send(&scene, given("ann@b.example", "Hi")).await.is_ok(), "the refused mails took no slot");
}

/// G8: the SMTP server gets each to, cc and bcc address in the envelope, and no `Bcc` header; the message has the `Cc`
/// header, the two headers of server code and the From name of the call with the address of `mail.from`.
#[tokio::test]
async fn smtp_gets_the_rcpt_set_and_no_bcc_header() {
    let sink = SmtpSink::start(SinkOptions::default()).await.unwrap();
    let scene = scene(&smtp_settings(sink.port()));
    let request =
        AppMailRequest { from_name: Some("Support".to_owned()), ..many(&["ann@b.example"], &["cat@b.example"], &["bob@b.example"]) };
    assert_eq!(send(&scene, request).await, Ok(AppMailSent { transport: "smtp", code: Some(250), recipients: 3 }));
    let messages = sink.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    let rcpt: std::collections::BTreeSet<&str> = messages[0].to.iter().map(String::as_str).collect();
    assert_eq!(rcpt, std::collections::BTreeSet::from(["ann@b.example", "bob@b.example", "cat@b.example"]));
    let data = &messages[0].data;
    assert!(!data.contains("Bcc") && !data.contains("bob@b.example"), "{data}");
    for header in
        ["Cc: cat@b.example", "X-Ferrobase-Origin: package/demo", "Auto-Submitted: auto-generated", "From: Support <noreply@a.example>"]
    {
        assert!(data.contains(header), "{header}: {data}");
    }
}

/// The Rust read of `ferrobase-js` has its own copy of the set of characters that no header text holds (it does not
/// depend on `ferrobase-mail`): the two copies agree on every `char`.
#[test]
fn the_header_rules_of_the_read_and_the_builder_agree() {
    let differ: Vec<u32> = ('\0'..=char::MAX)
        .filter(|&c| ferrobase_js::mail::hidden_in_header(c) != ferrobase_mail::message::hidden_in_header(c))
        .map(u32::from)
        .take(8)
        .collect();
    assert!(differ.is_empty(), "the sets differ at {differ:x?}");
}
