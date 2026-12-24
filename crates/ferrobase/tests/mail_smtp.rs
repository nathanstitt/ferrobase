//! The SMTP sender (part 1e-3, Task 4): required TLS, checked certificates, a changed password, bounded connections,
//! and no secret or address in a log.
//!
//! No test sleeps or polls. Each wait is an event of the sink or of the sender, with `HANG_GUARD` as the failure path.

use crate::log_lines::test_log_all;

use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ferrobase::dev::ca::{DevCa, ServerName};
use ferrobase::dev::tls::server_config;
use ferrobase_mail::message::{OutgoingMail, Recipient, Sender, build, parse_address, random_id};
use ferrobase_mail::sink::{RcptRefusal, SinkEvent, SinkOptions, SmtpSink};
use ferrobase_mail::smtp::{Credentials, Delivered, Lane, Roots, Security, SendError, SmtpConfig, SmtpSender, is_loopback_host};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::Capturing;
use tempfile::TempDir;
use time::OffsetDateTime;
use zeroize::Zeroizing;

async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what} did not end"))
}

struct TestCredentials {
    generation: AtomicU64,
    password: Mutex<Option<String>>,
    reads: AtomicUsize,
}

impl TestCredentials {
    fn new(password: Option<&str>) -> Arc<TestCredentials> {
        Arc::new(TestCredentials {
            generation: AtomicU64::new(1),
            password: Mutex::new(password.map(str::to_owned)),
            reads: AtomicUsize::new(0),
        })
    }

    fn change(&self, generation: u64, password: &str) {
        *self.password.lock().unwrap() = Some(password.to_owned());
        self.generation.store(generation, Ordering::SeqCst);
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl Credentials for TestCredentials {
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn password(&self) -> Result<Option<Zeroizing<String>>, SendError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.password.lock().unwrap().clone().map(Zeroizing::new))
    }
}

fn config(port: u16, security: Security, roots: Roots) -> SmtpConfig {
    SmtpConfig {
        host: "localhost".to_owned(),
        port,
        security,
        username: Some("u".to_owned()),
        timeout: std::time::Duration::from_secs(30),
        pool: 2,
        hello: "a.example".to_owned(),
        roots,
    }
}

fn message(subject: &str) -> ferrobase_mail::Message {
    message_to(subject, &["ann@b.example"])
}

/// A message to each address of `to`, in order: the envelope holds them in that order.
fn message_to(subject: &str, to: &[&str]) -> ferrobase_mail::Message {
    let sender = Sender::new("noreply@a.example", None).unwrap();
    let mut mail = OutgoingMail::single(parse_address(to[0]).unwrap(), None, subject.to_owned(), "Hello".to_owned(), None);
    mail.to = to.iter().map(|address| Recipient { address: parse_address(address).unwrap(), name: None }).collect();
    build(&sender, &mail, random_id().unwrap()).unwrap()
}

/// A sender config for a plain sink on loopback, with no user name.
fn plain(port: u16) -> SmtpConfig {
    SmtpConfig { host: "127.0.0.1".to_owned(), username: None, ..config(port, Security::None, Roots::Webpki) }
}

fn refusal(address: &str, code: u16, text: &str) -> RcptRefusal {
    RcptRefusal { address: address.to_owned(), code, text: text.to_owned() }
}

/// The refusals of the sink of the partial tests: each text repeats the address, as real servers do.
fn partial_refusals() -> Vec<RcptRefusal> {
    vec![
        refusal("r550@b.example", 550, "5.1.1 <r550@b.example> marker-reply-550"),
        refusal("R450@b.example", 450, "4.2.0 r450@b.example: marker-reply-450"),
    ]
}

/// The warn lines of the refused recipients, and no text of any event holds an address.
fn refused_recipient_lines(log: &Capturing) -> Vec<ferrobase_testlog::Event> {
    for event in log.all() {
        let text = format!("{} {:?}", event.message, event.fields);
        for marker in ["@", "r550", "r450"] {
            assert!(!text.contains(marker), "{marker} is in a log record: {text}");
        }
    }
    log.named("the SMTP server refused a recipient")
}

struct Ca {
    _dir: TempDir,
    ca: DevCa,
}

fn make_ca() -> Ca {
    // The development CA refuses a parent that the group can write: the directory is private (mode 0700).
    let dir = ferrobase_testlog::private_tempdir();
    let ca = DevCa::load_or_create(&dir.path().join("dev-ca"), OffsetDateTime::now_utc()).unwrap();
    Ca { _dir: dir, ca }
}

impl Ca {
    fn roots(&self) -> Roots {
        Roots::Only(vec![self.ca.cert_der().clone()])
    }

    fn options(&self, names: &[ServerName], auth: Option<(&str, &str)>) -> SinkOptions {
        let certificate = self.ca.server_certificate(names, OffsetDateTime::now_utc()).unwrap();
        SinkOptions {
            tls: Some(server_config(certificate).unwrap()),
            offer_starttls: true,
            auth: auth.map(|(user, password)| (user.to_owned(), password.to_owned())),
            ..SinkOptions::default()
        }
    }

    fn localhost(&self, auth: Option<(&str, &str)>) -> SinkOptions {
        self.options(&[ServerName::Dns("localhost".to_owned())], auth)
    }
}

fn start(config: SmtpConfig, credentials: &Arc<TestCredentials>) -> Arc<SmtpSender> {
    Arc::new(SmtpSender::start(config, credentials.clone()).unwrap())
}

fn no_auth_or_mail_from(sink: &SmtpSink) {
    let events = sink.events();
    assert!(!events.contains(&SinkEvent::Auth), "AUTH ran: {events:?}");
    assert!(!events.contains(&SinkEvent::MailFrom), "MAIL FROM ran: {events:?}");
    assert!(sink.messages().is_empty());
}

/// E1: STARTTLS with the dev CA; the password reaches the server over TLS. The twin of E2, E3 and E4.
#[tokio::test]
async fn starttls_with_the_dev_ca() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw-marker-e1")))).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw-marker-e1")));
    let sent = guarded("send", sender.send(Lane::Auth, message("Hi"))).await;
    assert_eq!(sent, Ok(Delivered { code: 250, refused: Vec::new() }));
    let messages = sink.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].tls);
    assert_eq!(messages[0].auth, Some(("u".to_owned(), "pw-marker-e1".to_owned())));
}

/// E2: a certificate of another CA is refused before `AUTH`.
#[tokio::test]
async fn another_ca_is_refused() {
    let ca = make_ca();
    let other = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw")))).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, other.roots()), &TestCredentials::new(Some("pw")));
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Err(SendError::Tls));
    no_auth_or_mail_from(&sink);
}

/// E3: a relay that does not offer STARTTLS gets no password. Its twin is E1.
#[tokio::test]
async fn no_starttls_is_refused() {
    let ca = make_ca();
    let mut options = ca.localhost(Some(("u", "pw")));
    options.offer_starttls = false;
    let sink = SmtpSink::start(options).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Err(SendError::Tls));
    no_auth_or_mail_from(&sink);
}

/// E4: a certificate for another host name is refused. `other.example` is outside the name constraints of the CA, so
/// the name is `other.local`, which is inside them.
#[tokio::test]
async fn another_host_name_is_refused() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.options(&[ServerName::Dns("other.local".to_owned())], Some(("u", "pw")))).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Err(SendError::Tls));
    no_auth_or_mail_from(&sink);
}

/// E5: TLS from the first byte.
#[tokio::test]
async fn implicit_tls() {
    let ca = make_ca();
    let mut options = ca.localhost(Some(("u", "pw")));
    options.implicit_tls = true;
    let sink = SmtpSink::start(options).await.unwrap();
    let sender = start(config(sink.port(), Security::Tls, ca.roots()), &TestCredentials::new(Some("pw")));
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250, refused: Vec::new() }));
    assert!(sink.messages()[0].tls);
}

/// E6: `none` is for a loopback host only.
#[tokio::test]
async fn none_only_for_a_loopback_host() {
    for host in ["localhost", "127.0.0.1", "127.1.2.3", "::1", "[::1]"] {
        assert!(is_loopback_host(host), "{host}");
    }
    for host in ["mail.example", "127.0.0.1.example", "10.0.0.1", "localhost.example", ""] {
        assert!(!is_loopback_host(host), "{host}");
    }
    let mut remote = config(25, Security::None, Roots::Webpki);
    remote.host = "mail.example".to_owned();
    let error = remote.check().unwrap_err();
    assert!(error.contains("mail.smtp.security"), "{error}");
    let mut local = config(25, Security::None, Roots::Webpki);
    local.host = "127.0.0.1".to_owned();
    local.check().unwrap();

    let sink = SmtpSink::start(SinkOptions::default()).await.unwrap();
    local.port = sink.port();
    local.username = None;
    let sender = start(local, &TestCredentials::new(None));
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250, refused: Vec::new() }));
    let messages = sink.messages();
    assert!(!messages[0].tls);
    assert_eq!(messages[0].auth, None);
}

/// The other rules of `check`.
#[test]
fn check_refuses_a_bad_pool_host_and_hello() {
    let good = config(587, Security::StartTls, Roots::Webpki);
    good.check().unwrap();
    for pool in [0, 65] {
        let mut bad = good.clone();
        bad.pool = pool;
        assert!(bad.check().unwrap_err().contains("mail.smtp.pool"));
    }
    for pool in [1, 64] {
        let mut ok = good.clone();
        ok.pool = pool;
        ok.check().unwrap();
    }
    let mut bad = good.clone();
    bad.host = String::new();
    assert!(bad.check().is_err());
    let mut bad = good.clone();
    bad.host = "a\r\nb".to_owned();
    assert!(bad.check().is_err());
    let mut bad = good.clone();
    bad.hello = String::new();
    assert!(bad.check().is_err());
    let mut bad = good;
    bad.hello = "a\nb".to_owned();
    assert!(bad.check().is_err());
}

/// E7: a refusal keeps its code, in the type and in the text.
#[tokio::test]
async fn refusals_keep_the_code() {
    let ca = make_ca();
    let mut options = ca.localhost(Some(("u", "pw")));
    options.refuse_rcpt = Some(550);
    let sink = SmtpSink::start(options).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    let refused = guarded("send", sender.send(Lane::Auth, message("Hi"))).await.unwrap_err();
    assert_eq!(refused, SendError::Refused { code: 550 });
    assert_eq!(refused.to_string(), "the SMTP server refused the mail (550)");
    assert_eq!((refused.code(), refused.smtp_code()), ("refused", Some(550)));

    let mut options = ca.localhost(Some(("u", "pw")));
    options.refuse_data = Some(451);
    let sink = SmtpSink::start(options).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    let deferred = guarded("send", sender.send(Lane::Auth, message("Hi"))).await.unwrap_err();
    assert_eq!(deferred, SendError::Deferred { code: 451 });
    assert_eq!((deferred.code(), deferred.smtp_code()), ("deferred", Some(451)));

    let sink = SmtpSink::start(ca.localhost(Some(("u", "other")))).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    let bad = guarded("send", sender.send(Lane::Auth, message("Hi"))).await.unwrap_err();
    assert_eq!(bad, SendError::Credentials);
    assert_eq!((bad.code(), bad.smtp_code()), ("credentials", None));
}

/// E8: the password is read once for each generation, and a new one reaches the server.
#[tokio::test]
async fn a_new_password_is_read_once() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw-a")))).await.unwrap();
    let credentials = TestCredentials::new(Some("pw-a"));
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &credentials);
    for _ in 0..2 {
        assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250, refused: Vec::new() }));
    }
    let seen: Vec<_> = sink.messages().into_iter().map(|message| message.auth.unwrap().1).collect();
    assert_eq!(seen, ["pw-a", "pw-a"]);
    assert_eq!(credentials.reads(), 1);

    sink.set_auth("u", "pw-b");
    credentials.change(2, "pw-b");
    for _ in 0..2 {
        assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250, refused: Vec::new() }));
    }
    let seen: Vec<_> = sink.messages().into_iter().map(|message| message.auth.unwrap().1).collect();
    assert_eq!(seen[2..], ["pw-b", "pw-b"]);
    assert_eq!(credentials.reads(), 2);
}

/// E9: no more than `pool` connections are open, whatever the count of sends.
#[tokio::test]
async fn connections_are_bounded() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw")))).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    sink.hold();
    let tasks: Vec<_> = (0..3)
        .map(|_| {
            let sender = sender.clone();
            ferrobase_log::spawn(async move { sender.send(Lane::Auth, message("Hi")).await })
        })
        .collect();
    guarded("two sessions", sink.sessions_reach(2)).await;
    let mut waiting = sender.waiting();
    guarded("one waiting send", waiting.wait_for(|count| *count == 1)).await.unwrap();
    assert_eq!(sink.max_sessions(), 2, "{:?}", sink.events());
    sink.open();
    for task in tasks {
        assert_eq!(guarded("send", task).await.unwrap(), Ok(Delivered { code: 250, refused: Vec::new() }));
    }
    assert_eq!(sink.max_sessions(), 2);
}

/// E10: mail of server code leaves one connection for the mail of auth.
#[tokio::test]
async fn app_mail_leaves_a_connection_for_auth() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw")))).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    sink.hold();
    let mut tasks = Vec::new();
    for lane in [Lane::App, Lane::App] {
        let sender = sender.clone();
        tasks.push(ferrobase_log::spawn(async move { sender.send(lane, message("Hi")).await }));
    }
    guarded("one session", sink.sessions_reach(1)).await;
    let mut waiting = sender.waiting();
    guarded("one waiting send", waiting.wait_for(|count| *count == 1)).await.unwrap();
    assert_eq!(sink.max_sessions(), 1);
    let auth = {
        let sender = sender.clone();
        ferrobase_log::spawn(async move { sender.send(Lane::Auth, message("Hi")).await })
    };
    tasks.push(auth);
    guarded("two sessions", sink.sessions_reach(2)).await;
    sink.open();
    for task in tasks {
        assert_eq!(guarded("send", task).await.unwrap(), Ok(Delivered { code: 250, refused: Vec::new() }));
    }
    assert_eq!(sink.max_sessions(), 2);
    guarded("the sockets close", sink.sessions_end(3)).await;
}

/// The permit is the socket: after a send ends, on success or on an SMTP error, its connection is closed.
#[tokio::test]
async fn a_send_closes_its_connection_on_success_and_on_error() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw")))).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250, refused: Vec::new() }));
    guarded("the socket closes", sink.sessions_end(1)).await;

    let mut options = ca.localhost(Some(("u", "pw")));
    options.refuse_rcpt = Some(550);
    let refusing = SmtpSink::start(options).await.unwrap();
    let sender = start(config(refusing.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Err(SendError::Refused { code: 550 }));
    guarded("the socket closes", refusing.sessions_end(1)).await;
    assert_eq!(refusing.max_sessions(), 1);
}

/// A password change builds a new transport; no socket of the old one stays open.
#[tokio::test]
async fn a_password_change_leaves_no_socket_open() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw-a")))).await.unwrap();
    let credentials = TestCredentials::new(Some("pw-a"));
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &credentials);
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250, refused: Vec::new() }));
    guarded("the first socket closes", sink.sessions_end(1)).await;
    sink.set_auth("u", "pw-b");
    credentials.change(2, "pw-b");
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250, refused: Vec::new() }));
    guarded("the second socket closes", sink.sessions_end(2)).await;
    assert_eq!(sink.max_sessions(), 1);
}

/// The caller of `send` goes away (its task is aborted): the send goes on to its end on the runtime of the sender and
/// its socket closes.
#[tokio::test]
async fn a_cancelled_send_closes_its_connection() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw")))).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    sink.hold();
    let caller = {
        let sender = sender.clone();
        ferrobase_log::spawn(async move { sender.send(Lane::Auth, message("Hi")).await })
    };
    guarded("one session", sink.sessions_reach(1)).await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    sink.open();
    guarded("the socket closes", sink.sessions_end(1)).await;
    assert_eq!(sink.max_sessions(), 1);
}

/// A send that times out is dropped with its connection; the next send on the same sender gets a new one and is
/// delivered once. The test fires the deadline itself (`start_with_cut`), after the sink holds the whole first mail at
/// its gate, so the cut always lands at the same step and no clock is involved. The cut comes after the dot, so the
/// answer is `Unconfirmed`, not `Timeout`: the server can still take the mail when it answers late, and `Unconfirmed`
/// does not mean "not sent". The twin before the dot is `a_cut_before_the_dot_is_a_timeout`.
#[tokio::test]
async fn a_timed_out_send_is_not_reused() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw")))).await.unwrap();
    let cut = Arc::new(tokio::sync::Notify::new());
    let sender = Arc::new(
        SmtpSender::start_with_cut(config(sink.port(), Security::StartTls, ca.roots()), TestCredentials::new(Some("pw")), cut.clone())
            .unwrap(),
    );
    sink.hold();
    let first = {
        let sender = sender.clone();
        ferrobase_log::spawn(async move { sender.send(Lane::Auth, message("first-marker")).await })
    };
    guarded("the first mail at the gate", sink.held_reach(1)).await;
    cut.notify_one();
    assert_eq!(guarded("first send", first).await.unwrap(), Err(SendError::Unconfirmed));
    sink.open();
    guarded("the first socket closes", sink.sessions_end(1)).await;
    guarded("the late mail", sink.messages_reach(1)).await;

    assert_eq!(
        guarded("second send", sender.send(Lane::Auth, message("second-marker"))).await,
        Ok(Delivered { code: 250, refused: Vec::new() })
    );
    guarded("the second socket closes", sink.sessions_end(2)).await;
    assert_eq!(sink.max_sessions(), 1);
    let messages = sink.messages();
    let count = |marker: &str| messages.iter().filter(|message| message.data.contains(marker)).count();
    assert_eq!((count("first-marker"), count("second-marker")), (1, 1), "{messages:?}");
}

/// The sender is dropped on a plain thread after a send: no panic (a pool of `lettre` would spawn in its drop).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sender_drops_on_a_plain_thread() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw")))).await.unwrap();
    let cfg = config(sink.port(), Security::StartTls, ca.roots());
    let thread = ferrobase_log::spawn_thread(move || {
        let sender = SmtpSender::start(cfg, TestCredentials::new(Some("pw"))).unwrap();
        let sent = sender.send_blocking(Lane::Auth, message("Hi"));
        drop(sender);
        sent
    });
    let joined = guarded("thread", ferrobase_log::spawn_blocking(move || thread.join())).await.unwrap();
    assert_eq!(joined.expect("the thread did not panic"), Ok(Delivered { code: 250, refused: Vec::new() }));
}

/// A server with no AUTH, when a user name is set, is a credentials fault and not a TLS fault.
#[tokio::test]
async fn no_auth_offered_is_a_credentials_error() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(None)).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Err(SendError::Credentials));
    assert!(!sink.events().contains(&SinkEvent::MailFrom));
}

/// More rules of `check`.
#[test]
fn check_refuses_a_zero_timeout_no_roots_and_a_bracket_host() {
    let mut zero = config(587, Security::StartTls, Roots::Webpki);
    zero.timeout = std::time::Duration::ZERO;
    assert!(zero.check().unwrap_err().contains("mail.smtp.timeoutSeconds"));
    let no_roots = config(587, Security::StartTls, Roots::Only(Vec::new()));
    assert!(no_roots.check().is_err());
    let mut bracket = config(587, Security::None, Roots::Webpki);
    bracket.host = "[::1]".to_owned();
    let error = bracket.check().unwrap_err();
    assert!(error.contains("mail.smtp.host") && error.contains("brackets"), "{error}");
}

/// E11: `send_blocking` works on a plain thread and on a blocking thread of a runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_blocking_off_and_on_a_blocking_thread() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw")))).await.unwrap();
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &TestCredentials::new(Some("pw")));

    let (done, answer) = tokio::sync::oneshot::channel();
    let thread_sender = sender.clone();
    ferrobase_log::spawn_thread(move || {
        let _ = done.send(thread_sender.send_blocking(Lane::Auth, message("Hi")));
    });
    assert_eq!(guarded("thread", answer).await.unwrap(), Ok(Delivered { code: 250, refused: Vec::new() }));

    let blocking_sender = sender.clone();
    let blocking = ferrobase_log::spawn_blocking(move || blocking_sender.send_blocking(Lane::App, message("Hi")));
    assert_eq!(guarded("blocking", blocking).await.unwrap(), Ok(Delivered { code: 250, refused: Vec::new() }));
}

/// E12: no record of the logs holds the password, an address, the subject or the host; the `Debug` text holds no user
/// name and no password.
#[tokio::test]
async fn no_secret_or_address_in_the_logs() {
    // Every level. The records of `rustls` go through `log`; the log of the tests has the bridge to `tracing` (fact B6).
    let log = test_log_all("mail_smtp::no_secret_or_address_in_the_logs");
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("user-marker-e12", "pw-marker-e1")))).await.unwrap();
    let mut with_user = config(sink.port(), Security::StartTls, ca.roots());
    with_user.username = Some("user-marker-e12".to_owned());
    let credentials = TestCredentials::new(Some("pw-marker-e1"));
    let sender = start(with_user.clone(), &credentials);
    assert_eq!(
        guarded("send", sender.send(Lane::Auth, message("subj-marker-e12"))).await,
        Ok(Delivered { code: 250, refused: Vec::new() })
    );

    let mut options = ca.localhost(Some(("user-marker-e12", "pw-marker-e1")));
    options.refuse_rcpt = Some(550);
    let refusing = SmtpSink::start(options).await.unwrap();
    let mut refused = with_user.clone();
    refused.port = refusing.port();
    let refuser = start(refused, &credentials);
    let error = guarded("send", refuser.send(Lane::Auth, message("subj-marker-e12"))).await.unwrap_err();
    assert_eq!(error, SendError::Refused { code: 550 });

    // The test is not empty: the debug line of the first send is there.
    let own = log.text();
    assert!(own.contains("a mail was sent"), "{own}");
    // Records at `info` and above hold none of the values. A debug record of `rustls` names the host ("No cached
    // session for DnsName(..)"), so at debug the check skips the lines of `rustls`; the default level of a release
    // build is `info` or above, and the filter of the server decides which debug lines appear.
    let below_info = |line: &str| ["DEBUG ", "TRACE "].iter().any(|level| line.trim_start().starts_with(level));
    let checked = |text: String| -> Vec<String> {
        text.lines().filter(|line| !(below_info(line) && line.contains("rustls"))).map(String::from).collect()
    };
    // The secrets are in no line of the process; the host is in no line of this test (other tests log their own
    // `localhost` servers).
    for line in checked(log.all_text()) {
        for secret in ["pw-marker-e1", "ann@b.example", "subj-marker-e12", "user-marker-e12"] {
            assert!(!line.contains(secret), "{secret} is in a log line: {line}");
        }
    }
    for line in checked(own) {
        assert!(!line.contains("localhost"), "the host is in a log line: {line}");
    }
    let debug = format!("{with_user:?} {sender:?}");
    assert!(!debug.contains("user-marker-e12") && !debug.contains("pw-marker-e1"), "{debug}");
    assert!(debug.contains("pool"), "{debug}");
}

/// E13: a user name with no password sends nothing, not even a connection.
#[tokio::test]
async fn a_username_with_no_password() {
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("u", "pw")))).await.unwrap();
    let credentials = TestCredentials::new(None);
    let sender = start(config(sink.port(), Security::StartTls, ca.roots()), &credentials);
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Err(SendError::Credentials));
    assert!(credentials.reads() >= 1);
    assert!(!sink.events().contains(&SinkEvent::Connected), "{:?}", sink.events());
}

/// One app send to `to` on a plain sink of `options`; the answer and the sink.
async fn send_to_sink(options: SinkOptions, to: &[&str]) -> (Result<Delivered, SendError>, SmtpSink) {
    let sink = SmtpSink::start(options).await.unwrap();
    let sender = start(plain(sink.port()), &TestCredentials::new(None));
    let sent = guarded("send", sender.send(Lane::App, message_to("Hi", to))).await;
    (sent, sink)
}

fn count(events: &[SinkEvent], wanted: &SinkEvent) -> usize {
    events.iter().filter(|event| *event == wanted).count()
}

/// R8: the send goes on to the accepted recipients and answers the indexes of the refused ones; a 4xx counts as refused.
/// Each refusal is one warn line with the cleaned reply of the server and no address (C21).
#[tokio::test]
async fn a_partial_refusal_sends_to_the_accepted_ones() {
    let log = Capturing::start();
    let options = SinkOptions { refuse_rcpt_to: partial_refusals(), ..SinkOptions::default() };
    let (sent, sink) = send_to_sink(options, &["r550@b.example", "ok@b.example", "r450@b.example"]).await;
    assert_eq!(sent, Ok(Delivered { code: 250, refused: vec![0, 2] }));
    let expected = [("r550@b.example", 550), ("ok@b.example", 250), ("r450@b.example", 450)].map(|(a, c)| (a.to_owned(), c));
    assert_eq!(sink.rcpt_replies(), expected);
    let events = sink.events();
    assert_eq!(count(&events, &SinkEvent::Data), 1, "{events:?}");
    let third_rcpt = events.iter().enumerate().filter(|(_, event)| **event == SinkEvent::RcptTo).nth(2).map(|(at, _)| at);
    let data = events.iter().position(|event| *event == SinkEvent::Data);
    assert!(third_rcpt.is_some() && data > third_rcpt, "{events:?}");
    let messages = sink.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].to, vec!["ok@b.example".to_owned()]);

    let lines = refused_recipient_lines(&log);
    assert_eq!(lines.len(), 2, "{lines:?}");
    let fields = |line: &ferrobase_testlog::Event| {
        let field = |name: &str| line.field(name).unwrap_or_default().to_owned();
        (line.level, field("kind"), field("index"), field("smtp_code"), field("reply"))
    };
    let warn = tracing::Level::WARN;
    let expected = |index: &str, code: &str, reply: &str| (warn, "app".to_owned(), index.to_owned(), code.to_owned(), reply.to_owned());
    assert_eq!(fields(&lines[0]), expected("0", "550", "5.1.1 <address> marker-reply-550"));
    assert_eq!(fields(&lines[1]), expected("2", "450", "4.2.0 <address> marker-reply-450"));
}

/// C19: every recipient refused, at least one with 5xx: `Refused` with the last 5xx code; no DATA.
#[tokio::test]
async fn every_refused_recipient_is_mail_refused() {
    let log = Capturing::start();
    let refusals = vec![
        refusal("a@b.example", 550, "5.1.1 <a@b.example> unknown"),
        refusal("c@b.example", 450, "4.2.0 <c@b.example> busy"),
        refusal("d@b.example", 553, "5.1.3 <d@b.example> bad"),
    ];
    let (sent, sink) =
        send_to_sink(SinkOptions { refuse_rcpt_to: refusals, ..SinkOptions::default() }, &["a@b.example", "c@b.example", "d@b.example"])
            .await;
    assert_eq!(sent, Err(SendError::Refused { code: 553 }));
    assert_eq!(count(&sink.events(), &SinkEvent::Data), 0, "{:?}", sink.events());
    assert!(sink.messages().is_empty());
    let lines: Vec<_> = log.named("the SMTP server refused a recipient");
    assert_eq!(lines.len(), 3, "{lines:?}");
    for line in &lines {
        assert!(!format!("{:?}", line.fields).contains('@'), "{:?}", line.fields);
    }
}

/// C19, R12: every recipient refused with 4xx (greylisting) is `Deferred`, which a job can retry; no DATA.
#[tokio::test]
async fn every_refused_with_4xx_is_deferred() {
    let refusals = vec![refusal("a@b.example", 450, "greylisted"), refusal("c@b.example", 451, "greylisted")];
    let (sent, sink) =
        send_to_sink(SinkOptions { refuse_rcpt_to: refusals, ..SinkOptions::default() }, &["a@b.example", "c@b.example"]).await;
    assert_eq!(sent, Err(SendError::Deferred { code: 451 }));
    assert_eq!(count(&sink.events(), &SinkEvent::Data), 0, "{:?}", sink.events());
}

/// The mail of auth takes the same path: its one recipient refused is the whole send refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_auth_lane_with_one_refused_rcpt_is_refused() {
    let options = SinkOptions { refuse_rcpt_to: vec![refusal("ann@b.example", 550, "unknown")], ..SinkOptions::default() };
    let sink = SmtpSink::start(options).await.unwrap();
    let sender = start(plain(sink.port()), &TestCredentials::new(None));
    let blocking = ferrobase_log::spawn_blocking(move || sender.send_blocking(Lane::Auth, message("Hi")));
    assert_eq!(guarded("blocking", blocking).await.unwrap(), Err(SendError::Refused { code: 550 }));
    assert!(sink.messages().is_empty());
}

/// R12: the error follows the step where the send stood when it failed; only a failure after the dot with no reply is
/// `Unconfirmed`.
#[tokio::test]
async fn the_code_follows_where_the_send_stood() {
    // Connect: the port of a sink that is gone. The drop aborts the listener task, which the runtime drops later, so
    // the connect can reach the old backlog first and get a reset: that is `Network` too. A parallel test can bind the
    // port (an outgoing socket gets it as its local port): no listener, so still `Network`. Only a listener of another
    // test on this port would change the answer; the OS gives free ports from a large range, so that is very unlikely.
    let gone = SmtpSink::start(SinkOptions::default()).await.unwrap();
    let port = gone.port();
    drop(gone);
    let sender = start(plain(port), &TestCredentials::new(None));
    assert_eq!(guarded("send", sender.send(Lane::App, message("Hi"))).await, Err(SendError::Network));

    // AUTH: a wrong password gets 535.
    let sink = SmtpSink::start(SinkOptions { auth: Some(("u".to_owned(), "right".to_owned())), ..SinkOptions::default() }).await.unwrap();
    let with_user = SmtpConfig { username: Some("u".to_owned()), ..plain(sink.port()) };
    let sender = start(with_user, &TestCredentials::new(Some("wrong")));
    let error = guarded("send", sender.send(Lane::App, message("Hi"))).await.unwrap_err();
    assert_eq!(error, SendError::Credentials);
    let text = error.to_string();
    assert!(text.contains("mail.smtp.username") && text.contains("mail.smtp.password"), "{text}");

    // MAIL.
    let (sent, sink) = send_to_sink(SinkOptions { refuse_mail: Some(451), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Deferred { code: 451 }));
    assert_eq!(count(&sink.events(), &SinkEvent::RcptTo), 0, "{:?}", sink.events());
    let (sent, _sink) = send_to_sink(SinkOptions { refuse_mail: Some(550), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Refused { code: 550 }));

    // RCPT: every one 4xx.
    let (sent, _sink) = send_to_sink(SinkOptions { refuse_rcpt: Some(450), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Deferred { code: 450 }));

    // The reply to the dot.
    let (sent, _sink) = send_to_sink(SinkOptions { refuse_data: Some(451), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Deferred { code: 451 }));
    let (sent, _sink) = send_to_sink(SinkOptions { refuse_data: Some(554), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Refused { code: 554 }));

    // No reply after the dot.
    let (sent, sink) = send_to_sink(SinkOptions { close_after_dot: true, ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Unconfirmed));
    assert_eq!(count(&sink.events(), &SinkEvent::Data), 1, "{:?}", sink.events());
}

/// R12 (final fix F1): a 4xx or 5xx reply before the mail (the greeting, `AUTH` other than 535) is `Deferred`: the
/// mail was certainly not sent, and a later retry can pass. Only 535 to `AUTH` is a credentials fault.
#[tokio::test]
async fn a_refusal_at_the_connect_or_auth_is_deferred() {
    let (sent, sink) = send_to_sink(SinkOptions { greeting: Some(554), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Deferred { code: 554 }));
    assert!(!sink.events().contains(&SinkEvent::Ehlo), "{:?}", sink.events());

    let auth = |code| SinkOptions { auth: Some(("u".to_owned(), "pw".to_owned())), auth_reply: Some(code), ..SinkOptions::default() };
    for (code, expected) in
        [(534, SendError::Deferred { code: 534 }), (454, SendError::Deferred { code: 454 }), (535, SendError::Credentials)]
    {
        let sink = SmtpSink::start(auth(code)).await.unwrap();
        let with_user = SmtpConfig { username: Some("u".to_owned()), ..plain(sink.port()) };
        let sender = start(with_user, &TestCredentials::new(Some("pw")));
        assert_eq!(guarded("send", sender.send(Lane::App, message("Hi"))).await, Err(expected), "AUTH {code}");
        assert!(!sink.events().contains(&SinkEvent::MailFrom), "{:?}", sink.events());
    }
}

/// R12: a cut before the dot (the server sent nothing, not even its greeting) is `Timeout`: the mail was certainly not
/// sent. The twin after the dot is `a_timed_out_send_is_not_reused` (`Unconfirmed`).
#[tokio::test]
async fn a_cut_before_the_dot_is_a_timeout() {
    let sink = SmtpSink::start(SinkOptions { silent: true, ..SinkOptions::default() }).await.unwrap();
    let cut = Arc::new(tokio::sync::Notify::new());
    let sender = Arc::new(SmtpSender::start_with_cut(plain(sink.port()), TestCredentials::new(None), cut.clone()).unwrap());
    let send = {
        let sender = sender.clone();
        ferrobase_log::spawn(async move { sender.send(Lane::App, message("Hi")).await })
    };
    guarded("the silent session", sink.sessions_reach(1)).await;
    cut.notify_one();
    assert_eq!(guarded("send", send).await.unwrap(), Err(SendError::Timeout));
}

/// Fix round 1: once the outcome of a send is known, a server that never answers `QUIT` cannot change it. The test cut
/// fires while the sink holds the `QUIT`, as the deadline would.
#[tokio::test]
async fn a_known_outcome_survives_a_stalled_quit() {
    let cases = [
        (
            SinkOptions { refuse_rcpt_to: vec![refusal("r550@b.example", 550, "unknown")], ..SinkOptions::default() },
            Ok(Delivered { code: 250, refused: vec![0] }),
        ),
        (SinkOptions { refuse_rcpt: Some(550), ..SinkOptions::default() }, Err(SendError::Refused { code: 550 })),
        (SinkOptions { refuse_data: Some(451), ..SinkOptions::default() }, Err(SendError::Deferred { code: 451 })),
    ];
    for (options, expected) in cases {
        let sink = SmtpSink::start(SinkOptions { stall_quit: true, ..options }).await.unwrap();
        let cut = Arc::new(tokio::sync::Notify::new());
        let sender = Arc::new(SmtpSender::start_with_cut(plain(sink.port()), TestCredentials::new(None), cut.clone()).unwrap());
        let send = {
            let sender = sender.clone();
            ferrobase_log::spawn(async move { sender.send(Lane::App, message_to("Hi", &["r550@b.example", "ok@b.example"])).await })
        };
        guarded("the QUIT", sink.quits_reach(1)).await;
        cut.notify_one();
        assert_eq!(guarded("send", send).await.unwrap(), expected);
    }
}

/// Fix round 1: a 535 after `AUTH` (to `MAIL` here) is a refusal like any 5xx; only the reply to `AUTH` is a
/// credentials fault.
#[tokio::test]
async fn a_535_after_auth_is_a_refusal() {
    let (sent, _sink) = send_to_sink(SinkOptions { refuse_mail: Some(535), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Refused { code: 535 }));
}

/// Fix round 1: a 4xx or 5xx reply to the `DATA` command itself defers or refuses; a positive reply that is not 354 is
/// a connection out of step: `Network` (no byte of the mail went), and the connection is dropped with no `QUIT`.
#[tokio::test]
async fn the_reply_to_the_data_command() {
    let (sent, _sink) = send_to_sink(SinkOptions { data_reply: Some(451), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Deferred { code: 451 }));
    let (sent, _sink) = send_to_sink(SinkOptions { data_reply: Some(554), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Refused { code: 554 }));
    let (sent, sink) = send_to_sink(SinkOptions { data_reply: Some(250), ..SinkOptions::default() }, &["ann@b.example"]).await;
    assert_eq!(sent, Err(SendError::Network));
    guarded("the socket closes", sink.sessions_end(1)).await;
    assert!(!sink.events().contains(&SinkEvent::Quit), "{:?}", sink.events());
}
