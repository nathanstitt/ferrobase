//! The SMTP sender (part 1e-3, Task 4): required TLS, checked certificates, a changed password, bounded connections,
//! and no secret or address in a log.
//!
//! No test sleeps or polls. Each wait is an event of the sink or of the sender, with `HANG_GUARD` as the failure path.

use crate::own_process;

use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ferrobase::dev::ca::{DevCa, ServerName};
use ferrobase::dev::tls::server_config;
use ferrobase_mail::message::{OutgoingMail, Sender, build, parse_address, random_id};
use ferrobase_mail::sink::{SinkEvent, SinkOptions, SmtpSink};
use ferrobase_mail::smtp::{Credentials, Delivered, Lane, Roots, Security, SendError, SmtpConfig, SmtpSender, is_loopback_host};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::Capturing;
use tempfile::TempDir;
use time::OffsetDateTime;
use tracing_subscriber::util::SubscriberInitExt;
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
    let sender = Sender::new("noreply@a.example", None).unwrap();
    let mail = OutgoingMail {
        to: parse_address("ann@b.example").unwrap(),
        reply_to: None,
        subject: subject.to_owned(),
        text: "Hello".to_owned(),
        html: None,
    };
    build(&sender, &mail, random_id().unwrap()).unwrap()
}

struct Ca {
    _dir: TempDir,
    ca: DevCa,
}

fn make_ca() -> Ca {
    // The development CA refuses a parent that the group can write, and `tempfile` makes a directory with the mode of
    // the umask (002 on a build machine gives 775): the directory is made private (as `common::dev::private_tempdir`).
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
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
    assert_eq!(sent, Ok(Delivered { code: 250 }));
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
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250 }));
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
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250 }));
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
        assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250 }));
    }
    let seen: Vec<_> = sink.messages().into_iter().map(|message| message.auth.unwrap().1).collect();
    assert_eq!(seen, ["pw-a", "pw-a"]);
    assert_eq!(credentials.reads(), 1);

    sink.set_auth("u", "pw-b");
    credentials.change(2, "pw-b");
    for _ in 0..2 {
        assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250 }));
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
        assert_eq!(guarded("send", task).await.unwrap(), Ok(Delivered { code: 250 }));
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
        assert_eq!(guarded("send", task).await.unwrap(), Ok(Delivered { code: 250 }));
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
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250 }));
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
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250 }));
    guarded("the first socket closes", sink.sessions_end(1)).await;
    sink.set_auth("u", "pw-b");
    credentials.change(2, "pw-b");
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("Hi"))).await, Ok(Delivered { code: 250 }));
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
/// its gate, so the cut always lands at the same step and no clock is involved. A mail that times out is still taken
/// by the server when it answers late: `Timeout` does not mean "not sent".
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
    assert_eq!(guarded("first send", first).await.unwrap(), Err(SendError::Timeout));
    sink.open();
    guarded("the first socket closes", sink.sessions_end(1)).await;
    guarded("the late mail", sink.messages_reach(1)).await;

    assert_eq!(guarded("second send", sender.send(Lane::Auth, message("second-marker"))).await, Ok(Delivered { code: 250 }));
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
    assert_eq!(joined.expect("the thread did not panic"), Ok(Delivered { code: 250 }));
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
    assert_eq!(guarded("thread", answer).await.unwrap(), Ok(Delivered { code: 250 }));

    let blocking_sender = sender.clone();
    let blocking = ferrobase_log::spawn_blocking(move || blocking_sender.send_blocking(Lane::App, message("Hi")));
    assert_eq!(guarded("blocking", blocking).await.unwrap(), Ok(Delivered { code: 250 }));
}

/// E12: no record of the logs holds the password, an address, the subject or the host; the `Debug` text holds no user
/// name and no password.
#[tokio::test]
async fn no_secret_or_address_in_the_logs() {
    // The bridge below sets the global subscriber of the process.
    if !own_process::is_child("mail_smtp::no_secret_or_address_in_the_logs") {
        return;
    }
    // The records of `rustls` go through `log`; this installs the bridge to `tracing` (fact B6).
    let _ = tracing_subscriber::registry().try_init();
    let log = Capturing::start();
    let ca = make_ca();
    let sink = SmtpSink::start(ca.localhost(Some(("user-marker-e12", "pw-marker-e1")))).await.unwrap();
    let mut with_user = config(sink.port(), Security::StartTls, ca.roots());
    with_user.username = Some("user-marker-e12".to_owned());
    let credentials = TestCredentials::new(Some("pw-marker-e1"));
    let sender = start(with_user.clone(), &credentials);
    assert_eq!(guarded("send", sender.send(Lane::Auth, message("subj-marker-e12"))).await, Ok(Delivered { code: 250 }));

    let mut options = ca.localhost(Some(("user-marker-e12", "pw-marker-e1")));
    options.refuse_rcpt = Some(550);
    let refusing = SmtpSink::start(options).await.unwrap();
    let mut refused = with_user.clone();
    refused.port = refusing.port();
    let refuser = start(refused, &credentials);
    let error = guarded("send", refuser.send(Lane::Auth, message("subj-marker-e12"))).await.unwrap_err();
    assert_eq!(error, SendError::Refused { code: 550 });

    let events = log.all();
    // The test is not empty: the debug line of the first send is there.
    assert!(events.iter().any(|event| event.message == "a mail was sent"), "{events:?}");
    // Records at `info` and above hold none of the values. A debug record of `rustls` names the host ("No cached
    // session for DnsName(..)"), so at debug the check skips the target `rustls`; the default level of a release
    // build is `info` or above, and the filter of the server decides which debug lines appear.
    let secrets = ["pw-marker-e1", "ann@b.example", "subj-marker-e12", "localhost", "user-marker-e12"];
    // The bridge files a `log` record under the target `log`; the real target is in the field `log.target`.
    let from_rustls = |event: &ferrobase_testlog::Event| event.field("log.target").is_some_and(|target| target.starts_with("rustls"));
    for event in events.iter().filter(|event| event.level <= tracing::Level::INFO || !from_rustls(event)) {
        let mut text = format!("{} {}", event.target, event.message);
        for (name, value) in &event.fields {
            text.push_str(&format!(" {name}={value}"));
        }
        for (name, fields) in &event.spans {
            text.push_str(&format!(" {name} {fields:?}"));
        }
        for secret in secrets {
            assert!(!text.contains(secret), "{secret} is in a log record: {text}");
        }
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
