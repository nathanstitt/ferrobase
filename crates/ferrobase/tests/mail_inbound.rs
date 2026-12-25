//! The listener `smtp` of `mailproto` in a server (plan mail-3, Task 13; spec 7.1, 12.1, 13.1; security C39): a bound
//! `smtp` serves the SMTP session of inbound mail, a message reaches the web app of the recipient, a TLS bind offers
//! STARTTLS and the trace block names the TLS version, the caps of the package apply to the listener, and a package with
//! no bind or an inactive package binds nothing.
//!
//! Each test starts `ferrobase-test serve` of an app that names `mailproto` (the harness `MailServer`), with the domain
//! `example.test` (inbound) and the users `mgr` and `ann`. The DNS of the package is the empty table of the test network.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each bind
//! uses port 0.
use crate::mailproto_server::{InboundScene, MailServer, MailServerOptions, empty_net, message, smtp_transaction};
use crate::tls;

use ferrobase_pkg_mailproto::test_support::SmtpClient;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::Value;

const SMTP_PLAIN: &str = "mailproto.smtp=127.0.0.1:0/plain";
const ANN: &str = "ann@example.test";

/// The options of an inbound server with `binds` and the empty test network.
fn options(binds: &[&str]) -> MailServerOptions {
    MailServerOptions {
        binds: binds.iter().map(|bind| (*bind).to_string()).collect(),
        net: Some(empty_net()),
        ..MailServerOptions::default()
    }
}

/// The first `Received` field of the raw message `raw`, unfolded.
fn received_of(raw: &str) -> String {
    let unfolded = raw.replace("\r\n ", " ").replace("\r\n\t", " ");
    let line = unfolded.lines().find(|line| line.starts_with("Received:"));
    line.unwrap_or_else(|| panic!("no Received field: {raw}")).to_string()
}

/// The raw bytes of the message `id` as `ann` reads them (`GET /api/mailproto/messages/{id}/raw`).
fn raw_of(s: &InboundScene, id: &str) -> String {
    let answer = s.server.call("GET", &format!("/api/mailproto/messages/{id}/raw"), &[("Authorization", &s.ann.bearer())], "");
    assert_eq!(answer.status, 200, "{}", answer.body);
    answer.body
}

/// The one message row that `ann` reads.
fn one_message(s: &InboundScene) -> Value {
    let messages = s.rows("mailproto/messages");
    let [message] = messages.as_slice() else { panic!("one message: {messages:?}") };
    message.clone()
}

/// E1: a message to ann on the plain bind is `250 2.0.0 Ok <id>`, and a sync client of ann sees one `mailproto/messages`
/// row and one `mailproto/states` row in the inbox of its mailbox. The trace block of the plain session says `ESMTP` (the
/// twin of E2).
#[test]
fn a_message_reaches_the_web_app() {
    let s = InboundScene::start(options(&[SMTP_PLAIN]));
    let (code, text) = s.server.send_mail(ANN, &message("e1", ANN, "Hello", "Hello Ann."));
    assert_eq!(code, 250, "{text}");
    assert!(text.starts_with("2.0.0 Ok "), "{text}");
    let row = one_message(&s);
    let (id, mailbox) = (row["id"].as_str().unwrap_or_default(), row["mailbox"].as_str().unwrap_or_default());
    assert_eq!(row["subject"], "Hello", "{row}");
    let states = s.rows("mailproto/states");
    let [state] = states.as_slice() else { panic!("one state row: {states:?}") };
    assert_eq!((state["message"].as_str(), state["folder"].as_str()), (Some(id), Some(s.folder(mailbox, "inbox").as_str())), "{state}");
    let received = received_of(&raw_of(&s, id));
    assert!(received.contains(" with ESMTP id "), "{received}");
    drop(s.server.stop());
}

/// E2 (B7, ruling 12; Review Focus 3): with `tls.mode` files and a leaf of the test CA for `mx.example.test`, the TLS bind
/// `mailproto.smtp=127.0.0.1:0` starts and the ready line names its port; `EHLO` lists `STARTTLS`; after the upgrade the
/// message is stored, and its `Received` field says `with ESMTPS` and `TLSv1.3` (the mapped form of `TLSv1_3`). The twin
/// of the protocol word is E1 (`ESMTP`).
#[test]
fn tls_bind_offers_starttls() {
    let certs = ferrobase_testlog::private_tempdir();
    let ca = tls::test_ca();
    let (cert, key) = tls::files(certs.path(), &ca.leaf(&["a.test", "mx.example.test"], 1));
    let mut opts = options(&["mailproto.smtp=127.0.0.1:0"]);
    opts.set = [
        ("tls.mode", "files".to_string()),
        ("tls.port", "0".to_string()),
        ("tls.bind", "127.0.0.1".to_string()),
        ("tls.domains", "a.test".to_string()),
        ("tls.certFile", cert.display().to_string()),
        ("tls.keyFile", key.display().to_string()),
        ("http.publicUrl", tls::PUBLIC_URL.to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    let s = InboundScene::start(opts);
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], s.server.port("smtp")));
    let root = ca.root.as_ref().to_vec();
    let raw = message("e2", ANN, "Secure", "Over TLS.");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    let (ehlo, (code, text)) = runtime.block_on(async {
        let mut client = SmtpClient::connect(address).await;
        let (code, text) = client.reply().await;
        assert_eq!(code, 220, "the greeting: {text}");
        client.send(b"EHLO client.b.test\r\n").await;
        let (code, ehlo) = client.reply().await;
        assert_eq!(code, 250, "{ehlo}");
        let mut client = client.starttls(&root, "mx.example.test").await;
        let reply = smtp_transaction(&mut client, ANN, &raw).await;
        client.send(b"QUIT\r\n").await;
        (ehlo, reply)
    });
    assert!(ehlo.lines().any(|line| line == "STARTTLS"), "{ehlo}");
    assert_eq!(code, 250, "{text}");
    let row = one_message(&s);
    let received = received_of(&raw_of(&s, row["id"].as_str().unwrap_or_default()));
    assert!(received.contains(" with ESMTPS ") && received.contains("TLSv1.3"), "{received}");
    assert!(!received.contains("TLSv1_3"), "{received}");
    drop(s.server.stop());
}

/// E3: an active package with no bind serves nothing: the ready line has no `mailproto.smtp`. The twin is E1, whose
/// ready line names it.
#[test]
fn no_bind_serves_nothing() {
    let server = MailServer::start(options(&[]));
    let listeners = server.ready().get("listeners");
    assert!(listeners.and_then(|listeners| listeners.get("mailproto.smtp")).is_none(), "{}", server.ready());
    drop(server.stop());
    let server = MailServer::start(options(&[SMTP_PLAIN]));
    assert!(server.port("smtp") > 0, "the twin: the bind serves");
    drop(server.stop());
}

/// E3b (spec 13.1): with `inbound = webhook` a bound `smtp` still serves: the ready line names its port and a new
/// connection gets the `220` greeting. The value of `inbound` does not gate the listener.
#[test]
fn a_webhook_inbound_still_serves_smtp() {
    let mut opts = options(&[SMTP_PLAIN]);
    opts.env.push(("FERROBASE_PKG_MAILPROTO_INBOUND".to_string(), "webhook".to_string()));
    let server = MailServer::start(opts);
    assert!(server.port("smtp") > 0, "the bind serves: {}", server.ready());
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], server.port("smtp")));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    runtime.block_on(async {
        let mut client = SmtpClient::connect(address).await;
        let (code, text) = client.reply().await;
        assert_eq!(code, 220, "the greeting: {text}");
        client.send(b"QUIT\r\n").await;
        let (code, text) = client.reply().await;
        assert_eq!(code, 221, "{text}");
    });
    drop(server.stop());
}

/// The bytes of the first read of a new connection to `address`: empty when the server closes it with no byte (a reset
/// is a close too).
async fn first_read(address: std::net::SocketAddr) -> Vec<u8> {
    use tokio::io::AsyncReadExt as _;
    let mut stream = tokio::net::TcpStream::connect(address).await.expect("the client connects");
    let mut chunk = [0_u8; 512];
    let read = tokio::time::timeout(HANG_GUARD, stream.read(&mut chunk)).await.expect("the server writes or closes in the hang guard");
    match read {
        Ok(count) => chunk[..count].to_vec(),
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => Vec::new(),
        Err(error) => panic!("the read failed: {error}"),
    }
}

/// E4 (security C39): with `listen.maxPerAddress = 1` a second connection from `127.0.0.1` reads the end of the stream
/// with no byte, while the first one still gets its greeting and its session (the caps of the package reach the
/// listener).
#[test]
fn caps_apply() {
    let mut opts = options(&[SMTP_PLAIN]);
    opts.env.push(("FERROBASE_PKG_MAILPROTO_LISTEN_MAX_PER_ADDRESS".to_string(), "1".to_string()));
    let server = MailServer::start(opts);
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], server.port("smtp")));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    runtime.block_on(async {
        let mut first = SmtpClient::connect(address).await;
        let (code, text) = first.reply().await;
        assert_eq!(code, 220, "the first connection gets its greeting: {text}");
        assert_eq!(first_read(address).await, Vec::<u8>::new(), "the second connection reads no byte");
        first.send(b"EHLO client.b.test\r\n").await;
        let (code, text) = first.reply().await;
        assert_eq!(code, 250, "the first session goes on: {text}");
        first.send(b"QUIT\r\n").await;
        let (code, text) = first.reply().await;
        assert_eq!(code, 221, "{text}");
    });
    drop(server.stop());
}

/// E4b (security C39): with `listen.maxConnections = 1` and the default per-address cap, a second connection reads the
/// end of the stream with no byte, while the first one keeps its session (the total cap of the package reaches the
/// listener). The twin is E4, which checks the per-address cap.
#[test]
fn the_total_cap_applies() {
    let mut opts = options(&[SMTP_PLAIN]);
    opts.env.push(("FERROBASE_PKG_MAILPROTO_LISTEN_MAX_CONNECTIONS".to_string(), "1".to_string()));
    let server = MailServer::start(opts);
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], server.port("smtp")));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    runtime.block_on(async {
        let mut first = SmtpClient::connect(address).await;
        let (code, text) = first.reply().await;
        assert_eq!(code, 220, "the first connection gets its greeting: {text}");
        assert_eq!(first_read(address).await, Vec::<u8>::new(), "the second connection reads no byte");
        first.send(b"EHLO client.b.test\r\n").await;
        let (code, text) = first.reply().await;
        assert_eq!(code, 250, "the first session goes on: {text}");
        first.send(b"QUIT\r\n").await;
        let (code, text) = first.reply().await;
        assert_eq!(code, 221, "{text}");
    });
    drop(server.stop());
}

/// E5: an inactive package (no `hostname`, no `outbound`) with a bind of `mailproto.smtp`: the server starts, the ready
/// line has no `listeners`, and one `listener_not_bound` line names `mailproto.smtp` and `inactive`. The twin is E1.
#[test]
fn an_inactive_package_binds_nothing() {
    let server = MailServer::start(MailServerOptions { active: false, ..options(&[SMTP_PLAIN]) });
    assert!(server.ready().get("listeners").is_none(), "{}", server.ready());
    let log = server.stop();
    let lines: Vec<&str> = log.lines().filter(|line| line.contains("listener_not_bound")).collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("mailproto.smtp") && lines[0].contains("inactive"), "{}", lines[0]);
}
