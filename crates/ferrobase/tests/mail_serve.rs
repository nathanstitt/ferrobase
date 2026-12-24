//! The mail service in `serve` (plan 1e-3, Task 7): the mail of auth goes over SMTP with no secret or address in the
//! log, a bad template stops the start and the build, a refusal is one warning and one event, and a secret that is set
//! while the server runs reaches the next send.
//!
//! No test sleeps or polls. Each wait is an event of the sink, the mail queue or a child process (its ready line and its
//! exit); `HANG_GUARD` ends a wait on a failure path only. Each sink holds its port while a child uses it.
use crate::common;
use crate::key_routes;
use crate::log_lines::test_log;

use std::future::Future;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use common::{EXAMPLE, Server, auth_json, example_copy, exit_output, ferrobase, serve_command, serve_command_public, start_command};
use ferrobase::mail_service::{AuthCredentials, MailService};
use ferrobase::mail_settings::{MailSettings, MailTransport};
use ferrobase_auth::mail::{AUTH_TEMPLATES, Mail, MailKind, Mailer};
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use ferrobase_mail::sink::{RcptRefusal, SinkOptions, SmtpSink};
use ferrobase_mail::smtp::Security;
use ferrobase_mail::templates::Templates;
use ferrobase_sync::test_support::HANG_GUARD;
use zeroize::Zeroizing;

async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what} did not end"))
}

fn sink_options(user: &str, password: &str) -> SinkOptions {
    SinkOptions { auth: Some((user.to_owned(), password.to_owned())), ..SinkOptions::default() }
}

/// `serve` of the example app on `data` with `command` as it is, its stderr read on a thread of its own; waits for the
/// ready line.
fn start_with_stderr(command: &mut Command) -> (Server, std::thread::JoinHandle<String>) {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let reader = ferrobase_log::spawn_thread(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    (Server { child, url: ready["url"].as_str().unwrap().to_owned() }, reader)
}

/// The stderr of `server` after it stopped in order (SIGTERM, as an operator stops it).
fn stopped_stderr(server: Server, reader: std::thread::JoinHandle<String>) -> String {
    drop(server);
    reader.join().unwrap()
}

/// V1: `serve` with the SMTP transport sends the mail that auth makes (`reset-mfa` through the control socket makes the
/// `MfaReset` notice, fact B10). The sink takes the mail with the user and the password of the environment. The log of
/// `serve` holds neither the password nor the address, and the capture file does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_sends_the_mail_of_auth_over_smtp() {
    let sink = SmtpSink::start(sink_options("u", "pw-marker-v1")).await.unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let mut command = serve_command(Path::new(EXAMPLE), data.path());
    command
        .env("FERROBASE_MAIL_TRANSPORT", "smtp")
        .env("FERROBASE_MAIL_FROM", "Acme <noreply@a.example>")
        .env("FERROBASE_MAIL_SMTP_HOST", "127.0.0.1")
        .env("FERROBASE_MAIL_SMTP_PORT", sink.port().to_string())
        .env("FERROBASE_MAIL_SMTP_SECURITY", "none")
        .env("FERROBASE_MAIL_SMTP_USERNAME", "u")
        .env("FERROBASE_MAIL_SMTP_PASSWORD", "pw-marker-v1");
    let (server, stderr) = start_with_stderr(&mut command);
    let made = auth_json(
        data.path(),
        &["create-user", "--email", "ann@b.example", "--role", "member", "--password-stdin"],
        "a long password of a user\n",
    );
    assert_eq!(made["ok"], true, "{made}");
    let reset = auth_json(data.path(), &["reset-mfa", "--user", "ann@b.example"], "");
    assert_eq!(reset["ok"], true, "{reset}");
    guarded("the mail reaches the sink", sink.messages_reach(1)).await;
    let messages = sink.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].to, vec!["ann@b.example".to_owned()]);
    assert_eq!(messages[0].from, "noreply@a.example");
    assert_eq!(messages[0].auth, Some(("u".to_owned(), "pw-marker-v1".to_owned())));
    assert!(!data.path().join("captured-mail.jsonl").exists(), "the SMTP transport writes no capture file");
    let log = stopped_stderr(server, stderr);
    assert!(!log.is_empty() && log.contains("data directory locked"), "the log of the start is there: {log}");
    for secret in ["pw-marker-v1", "ann@b.example"] {
        assert!(!log.contains(secret), "{secret} is in the log of serve: {log}");
    }
}

/// V2: a public server with the capture transport warns at each start; a loopback public host does not (both write the
/// warning of 1c that mail is captured).
#[test]
fn capture_on_a_public_host_warns() {
    let warning = "mail.transport is capture";
    for (url, warns) in [("https://a.example", true), (common::PUBLIC_URL, false)] {
        let data = ferrobase_testlog::private_tempdir();
        let (server, stderr) = start_with_stderr(&mut serve_command_public(Path::new(EXAMPLE), data.path(), url));
        let log = stopped_stderr(server, stderr);
        assert!(log.contains("mail is captured"), "{url}: the warning of 1c: {log}");
        assert_eq!(log.contains(warning), warns, "{url}: {log}");
    }
}

/// V3: a template that the rules refuse stops `serve` and `ferrobase build` with the path of the file; the twin with a
/// good template starts and builds.
#[test]
fn a_bad_template_stops_serve_and_build() {
    let app = example_copy();
    let dir = app.path().join("mail");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("welcome.txt"), "Hello").unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let out = ferrobase_testlog::private_tempdir();
    let served = exit_output(&mut serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&served.stderr);
    assert_eq!(served.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("mail/welcome.txt"), "{stderr}");
    let build = |out: &Path| {
        exit_output(&mut ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", out.join("web").to_str().unwrap()]))
    };
    let built = build(out.path());
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("mail/welcome.txt"), "{stderr}");
    assert!(!out.path().join("web").exists(), "a failed check writes no output");
    // The error code is public: `--json` gives it with the path of the file.
    let json = exit_output(&mut ferrobase(&[
        "build",
        "--app",
        app.path().to_str().unwrap(),
        "--out",
        out.path().join("web").to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(json.status.code(), Some(1), "{}", String::from_utf8_lossy(&json.stderr));
    let answer: serde_json::Value = serde_json::from_slice(&json.stdout).expect("one JSON object");
    assert_eq!(answer["error"]["code"], "mail_template_invalid", "{answer}");
    assert!(answer["error"]["message"].as_str().is_some_and(|text| text.contains("mail/welcome.txt")), "{answer}");
    assert!(!out.path().join("web").exists(), "a failed check writes no output (--json)");

    std::fs::write(dir.join("welcome.txt"), "Subject: Hi\n\nHello").unwrap();
    let built = build(out.path());
    assert_eq!(built.status.code(), Some(0), "{}", String::from_utf8_lossy(&built.stderr));
    let server = start_command(&mut serve_command(app.path(), data.path()));
    drop(server);
}

fn smtp_settings(port: u16, username: Option<&str>) -> MailSettings {
    MailSettings {
        transport: MailTransport::Smtp,
        from: Some("noreply@a.example".to_owned()),
        host: Some("127.0.0.1".to_owned()),
        port,
        security: Security::None,
        username: username.map(str::to_owned),
        ..MailSettings::default()
    }
}

fn service(settings: &MailSettings, credentials: &Arc<AuthCredentials>) -> Arc<MailService> {
    let data = ferrobase_testlog::private_tempdir();
    let templates = Arc::new(Templates::load(None, AUTH_TEMPLATES).unwrap());
    MailService::open(settings, data.path(), templates, "a.example", credentials.clone(), Arc::new(ferrobase_data::SystemClock)).unwrap()
}

/// V4: a refusal of the server is one warning with the kind and the code, one event `mail.failed` with the kind, and no
/// address anywhere. The warning comes from a thread of the mail queue, which the server starts in the span of the test,
/// so the line is in the log of the test (`crate::log_lines`). V4 counts only the warnings with its own marker too: the
/// reply code 551, which no other test here gives.
#[tokio::test]
async fn a_refusal_is_one_warning_and_mail_failed() {
    let log = test_log("mail_serve::a_refusal_is_one_warning_and_mail_failed");
    let sink = SmtpSink::start(SinkOptions { refuse_rcpt: Some(551), ..SinkOptions::default() }).await.unwrap();
    let credentials = AuthCredentials::new("probe.secret");
    let service = service(&smtp_settings(sink.port(), None), &credentials);
    let auth = TestAuth::start_with_mailer(SettingsPatch::default(), service.mailer()).await;
    auth.auth().send_test_mail("ann@b.example");
    guarded("the mail queue", auth.auth().mails_settled()).await;
    let failed: Vec<_> = auth.events().into_iter().filter(|event| event.event == "mail.failed").collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].detail["kind"], "password_changed");
    let text = log.text();
    let warnings: Vec<&str> = text.lines().filter(|line| line.contains("a mail was not sent") && line.contains("551")).collect();
    assert_eq!(warnings.len(), 1, "{text}");
    assert!(warnings[0].starts_with(" WARN ") || warnings[0].starts_with("WARN "), "{}", warnings[0]);
    // The kind has the same name as in the event row, and the transport is there (ruling 16).
    assert!(warnings[0].contains("kind=\"password_changed\""), "{}", warnings[0]);
    assert!(warnings[0].contains("transport=\"smtp\""), "{}", warnings[0]);
    // An address is in no line of the process.
    assert!(!log.all_text().contains("ann@b.example"), "an address is in a log line");
    assert!(!format!("{:?}", auth.events()).contains("ann@b.example"), "an address is in an event");
}

/// A mail of auth to `to`, as `Auth` makes it.
fn mail(to: &str) -> Mail {
    Mail::auth(to.to_owned(), MailKind::PasswordChanged, "Hello".to_owned(), "Hello".to_owned(), None, None)
}

/// Sends `mail` through `mailer` on a thread of its own (as a worker of the mail queue does), and waits for the answer
/// without blocking the runtime that the sink runs on.
async fn send_on_a_thread(mailer: &Arc<dyn Mailer>, mail: Mail) -> Result<(), String> {
    let (answer, receive) = tokio::sync::oneshot::channel();
    let mailer = mailer.clone();
    ferrobase_log::spawn_thread(move || {
        let _ = answer.send(mailer.send(mail).map_err(|error| error.0));
    });
    guarded("the send", receive).await.expect("the thread answers")
}

/// V5: a secret that is set while the server runs reaches the next send: no restart of the service. The twin: after the
/// sink takes a new password and no `set` happens, the next send fails and the sink takes no mail.
#[tokio::test]
async fn a_secret_change_reaches_the_next_send() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let credentials = AuthCredentials::new("probe.secret");
    credentials.bind(auth.auth());
    let sink = SmtpSink::start(sink_options("u", "pw-1")).await.unwrap();
    let service = service(&smtp_settings(sink.port(), Some("u")), &credentials);
    let mailer = service.mailer();
    let actor = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    let set = |password: &str| {
        auth.auth().secrets().set(auth.auth(), &actor, "probe.secret", Zeroizing::new(password.to_owned())).expect("a set");
    };

    set("pw-1");
    send_on_a_thread(&mailer, mail("ann@b.example")).await.expect("the first mail goes");
    let seen = |sink: &SmtpSink| sink.messages().into_iter().map(|message| message.auth.expect("an AUTH").1).collect::<Vec<_>>();
    assert_eq!(seen(&sink), ["pw-1"]);

    // The twin: the server has a new password, the secret has not changed.
    sink.set_auth("u", "pw-2");
    let error = send_on_a_thread(&mailer, mail("ann@b.example")).await.expect_err("the old password is refused");
    assert!(!error.contains("pw-1") && !error.contains("ann@b.example"), "{error}");
    assert_eq!(seen(&sink), ["pw-1"], "the sink took no mail");

    set("pw-2");
    send_on_a_thread(&mailer, mail("ann@b.example")).await.expect("the mail with the new secret goes");
    assert_eq!(seen(&sink), ["pw-1", "pw-2"]);
}

/// V7: a route of the app sends a mail with `mail.send` on a real `serve` (the default transport, capture): the route
/// answers the result, and the capture file has the mail with the kind `app`. The twin: a template of auth is refused
/// with `invalid_request` and adds no line.
#[test]
fn a_route_sends_a_mail() {
    let app = example_copy();
    let routes = "import { mail, routes } from 'ferrobase:server'\n\
        routes.post('/mail/send', async () => Response.json({ sent: await mail.send({ to: 'ann@b.example', subject: 'Hi', text: 'Hello' }) }), { public: true })\n\
        routes.post('/mail/reset', async () => {\n\
            try { await mail.send({ to: 'ann@b.example', template: 'reset', data: { link: 'https://evil.example/x' } }); return Response.json({ sent: true }) }\n\
            catch (error) { return Response.json({ code: error.code }) }\n\
        }, { public: true })\n";
    std::fs::write(app.path().join("packages/notes/server/mail_route.ts"), routes).unwrap();
    let index = app.path().join("packages/notes/server/index.ts");
    let mut text = std::fs::read_to_string(&index).unwrap();
    text.push_str("\nimport './mail_route'\n");
    std::fs::write(index, text).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_command(&mut serve_command(app.path(), data.path()));

    let (status, body) = key_routes::call_json("POST", &format!("{}/api/notes/mail/reset", server.url));
    assert_eq!((status, &body), (200, &serde_json::json!({ "code": "invalid_request" })));
    let capture = data.path().join("captured-mail.jsonl");
    assert_eq!(std::fs::read_to_string(&capture).unwrap(), "", "the refused mail left no line");
    let (status, body) = key_routes::call_json("POST", &format!("{}/api/notes/mail/send", server.url));
    let sent = serde_json::json!({ "sent": { "transport": "capture", "code": null, "recipients": 1, "refused": [] } });
    assert_eq!((status, &body), (200, &sent));
    let text = std::fs::read_to_string(&capture).unwrap();
    let lines: Vec<serde_json::Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert_eq!(lines[0]["kind"], "app");
    assert_eq!(lines[0]["to"], "ann@b.example");
    drop(server);
}

/// A copy of the example app whose package `notes` has the route file `routes` (imported from its server index).
fn app_with_routes(routes: &str) -> tempfile::TempDir {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server/mail_route.ts"), routes).unwrap();
    let index = app.path().join("packages/notes/server/index.ts");
    let mut text = std::fs::read_to_string(&index).unwrap();
    text.push_str("\nimport './mail_route'\n");
    std::fs::write(index, text).unwrap();
    app
}

/// `serve` of `app` on `data` with the SMTP transport to the plain sink on `port`, its stderr read on a thread.
fn serve_over_smtp(app: &Path, data: &Path, port: u16) -> (Server, std::thread::JoinHandle<String>) {
    let mut command = serve_command(app, data);
    command
        .env("FERROBASE_MAIL_TRANSPORT", "smtp")
        .env("FERROBASE_MAIL_FROM", "Acme <noreply@a.example>")
        .env("FERROBASE_MAIL_SMTP_HOST", "127.0.0.1")
        .env("FERROBASE_MAIL_SMTP_PORT", port.to_string())
        .env("FERROBASE_MAIL_SMTP_SECURITY", "none");
    start_with_stderr(&mut command)
}

/// A POST to `url` on a blocking thread, so the runtime of the sink goes on.
async fn post_json(url: String) -> (u16, serde_json::Value) {
    guarded("the route", ferrobase_log::spawn_blocking(move || key_routes::call_json("POST", &url))).await.unwrap()
}

/// R8, C21, end to end: a route gets the refused addresses of a partial refusal, and `mail_refused` when every recipient
/// is refused. The reply text of the server is in the log of `serve` with each address replaced, and never in an
/// answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_gets_the_refused_addresses() {
    let refusals = vec![
        RcptRefusal { address: "r550@b.example".to_owned(), code: 550, text: "5.1.1 <r550@b.example> marker-reply-550".to_owned() },
        RcptRefusal { address: "r450@b.example".to_owned(), code: 450, text: "4.2.0 r450@b.example: marker-reply-450".to_owned() },
    ];
    let sink = SmtpSink::start(SinkOptions { refuse_rcpt_to: refusals, ..SinkOptions::default() }).await.unwrap();
    let app = app_with_routes(
        "import { mail, routes } from 'ferrobase:server'\n\
        routes.post('/mail/partial', async () => Response.json({ sent: await mail.send({ to: ['r550@b.example', 'ok@b.example'], cc: 'r450@b.example', subject: 'Hi', text: 'Hello' }) }), { public: true })\n\
        routes.post('/mail/refused', async () => {\n\
            try { await mail.send({ to: 'r550@b.example', subject: 'Hi', text: 'Hello' }); return Response.json({ sent: true }) }\n\
            catch (error) { return Response.json({ code: error.code, message: error.message }) }\n\
        }, { public: true })\n",
    );
    let data = ferrobase_testlog::private_tempdir();
    let (server, stderr) = serve_over_smtp(app.path(), data.path(), sink.port());

    let (status, body) = post_json(format!("{}/api/notes/mail/partial", server.url)).await;
    let sent = serde_json::json!({ "sent": { "transport": "smtp", "code": 250, "recipients": 3, "refused": ["r550@b.example", "r450@b.example"] } });
    assert_eq!((status, &body), (200, &sent));
    assert!(!body.to_string().contains("marker-reply"), "{body}");
    let (status, body) = post_json(format!("{}/api/notes/mail/refused", server.url)).await;
    assert_eq!((status, &body["code"]), (200, &serde_json::json!("mail_refused")), "{body}");
    assert!(!body.to_string().contains("marker-reply"), "{body}");

    let log = stopped_stderr(server, stderr);
    for wanted in ["marker-reply-550", "marker-reply-450", "<address>"] {
        assert!(log.contains(wanted), "{wanted} is not in the log of serve: {log}");
    }
    for address in ["r550@b.example", "r450@b.example", "ok@b.example"] {
        assert!(!log.contains(address), "{address} is in the log of serve: {log}");
    }
}

/// R12, end to end: a route sees `mail_deferred` for a 451 to `MAIL` (the mail was certainly not sent) and `mail_failed`
/// when the connection closes after the dot (the outcome is unknown).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_sees_mail_deferred_and_mail_failed() {
    let routes = "import { mail, routes } from 'ferrobase:server'\n\
        routes.post('/mail/code', async () => {\n\
            try { await mail.send({ to: 'ann@b.example', subject: 'Hi', text: 'Hello' }); return Response.json({ code: null }) }\n\
            catch (error) { return Response.json({ code: error.code }) }\n\
        }, { public: true })\n";
    let app = app_with_routes(routes);
    let cases = [
        (SinkOptions { refuse_mail: Some(451), ..SinkOptions::default() }, "mail_deferred"),
        (SinkOptions { close_after_dot: true, ..SinkOptions::default() }, "mail_failed"),
    ];
    for (options, code) in cases {
        let sink = SmtpSink::start(options).await.unwrap();
        let data = ferrobase_testlog::private_tempdir();
        let (server, stderr) = serve_over_smtp(app.path(), data.path(), sink.port());
        let (status, body) = post_json(format!("{}/api/notes/mail/code", server.url)).await;
        assert_eq!((status, &body), (200, &serde_json::json!({ "code": code })));
        stopped_stderr(server, stderr);
    }
}
