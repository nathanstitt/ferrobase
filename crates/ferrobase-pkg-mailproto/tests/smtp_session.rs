//! The SMTP session of port 25 (plan mail-3, Task 2; spec 12.1; rulings 4-9, 25-27; security C1, C7, C19, C20, C30,
//! C39).
//!
//! Each test starts a `MailHarness` (its `hostname` is `mx.example.test`) with the `domains` row `a.test`
//! (`inbound = true`), and serves one `127.0.0.1:0` socket with `TlsMode::Plain`, no `MailTls`, a throttle that admits
//! each peer, `ListenLimits::mail()` and `InboundHandler`.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is the hang guard of `SmtpClient` (60 s), on the
//! failure path of a read only. Each "refused" case has a twin that passes.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Row, Value, test_id};
use ferrobase_listen::{ConnThrottle, ListenLimits, Listener, TlsMode};
use ferrobase_pkg_mailproto::MailInstance;
use ferrobase_pkg_mailproto::smtp::InboundHandler;
use ferrobase_pkg_mailproto::test_support::{MailHarness, SmtpClient};
use tokio::sync::watch;

const HOUR: Duration = Duration::from_secs(3600);

struct AdmitAll;

impl ConnThrottle for AdmitAll {
    fn admit(&self, _peer: SocketAddr) -> bool {
        true
    }
}

/// The harness, the listener and its address.
struct Fx {
    _h: MailHarness,
    listener: Listener,
    addr: SocketAddr,
    /// The stop watch of the owner: the test stops the listener with `Listener::stop`, so it never turns true.
    _stop: watch::Sender<bool>,
}

/// A fixture with `settings` as the settings of the package.
async fn fixture(settings: &[(&str, &str)]) -> Fx {
    let h = MailHarness::start(settings).await;
    let row: Row = [
        ("id", Value::Text(test_id("a"))),
        ("name", Value::Text("a.test".into())),
        ("status", Value::Text("active".into())),
        ("inbound", Value::Bool(true)),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    h.system().insert("mailproto/domains", row).expect("the domain row");
    let inst = MailInstance::of_context(h.cx()).expect("an instance");
    let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = socket.local_addr().expect("the address");
    let (stop, stopping) = watch::channel(false);
    let listener = Listener::serve(
        vec![socket],
        TlsMode::Plain,
        None,
        ListenLimits::mail(),
        Arc::new(AdmitAll),
        Arc::new(InboundHandler::new(inst)),
        stopping,
    )
    .expect("the listener");
    Fx { _h: h, listener, addr, _stop: stop }
}

impl Fx {
    /// A client that read the greeting.
    async fn client(&self) -> SmtpClient {
        let mut client = SmtpClient::connect(self.addr).await;
        assert_eq!(client.reply().await, (220, "mx.example.test ESMTP".to_string()), "the greeting");
        client
    }

    /// A client after `EHLO c.test`.
    async fn greeted(&self) -> SmtpClient {
        let mut client = self.client().await;
        client.send(b"EHLO c.test\r\n").await;
        assert_eq!(client.reply().await.0, 250, "EHLO");
        client
    }
}

/// Sends `line` and gives the reply.
async fn ask(client: &mut SmtpClient, line: &str) -> (u16, String) {
    client.send(line.as_bytes()).await;
    client.reply().await
}

/// The code and the enhanced status code of a reply (its text up to the first space).
fn codes(reply: &(u16, String)) -> (u16, &str) {
    (reply.0, reply.1.split(' ').next().unwrap_or_default())
}

/// P1 (C1): one write of five commands gets five replies in the order of the commands. The client reads after its one
/// write ends, so no reply came before it. The status codes show which command each reply answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pipelined_group_is_answered_in_order() {
    let fx = fixture(&[]).await;
    let mut client = fx.client().await;
    client.send(b"EHLO c.test\r\nMAIL FROM:<x@b.test>\r\nRCPT TO:<u@a.test>\r\nRCPT TO:<v@a.test>\r\nNOOP\r\n").await;
    let mut replies = Vec::new();
    for _ in 0..5 {
        replies.push(client.reply().await);
    }
    assert!(replies[0].1.starts_with("mx.example.test\n"), "the first reply is the EHLO list: {:?}", replies[0]);
    let rest: Vec<(u16, &str)> = replies[1..].iter().map(codes).collect();
    assert_eq!(rest, [(250, "2.1.0"), (250, "2.1.5"), (250, "2.1.5"), (250, "2.0.0")]);
    // No sixth reply: the next command gets its own.
    assert_eq!(codes(&ask(&mut client, "NOOP\r\n").await), (250, "2.0.0"));
}

/// P2 (B3): the EHLO list of spec 12.1, in order, with the size limit; no STARTTLS on a plain listener with no TLS, and
/// no AUTH on port 25.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ehlo_lists_the_extensions() {
    let fx = fixture(&[]).await;
    let mut client = fx.client().await;
    let (code, text) = ask(&mut client, "EHLO c.test\r\n").await;
    assert_eq!(code, 250);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines, ["mx.example.test", "PIPELINING", "SIZE 26214400", "8BITMIME", "SMTPUTF8", "ENHANCEDSTATUSCODES", "CHUNKING"]);
    // HELO gets one line with the host name.
    assert_eq!(ask(&mut client, "HELO c.test\r\n").await, (250, "mx.example.test".to_string()));
}

/// P3: each order check is `503 5.5.1`, and each has a twin in the right order that passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_order_is_checked() {
    let fx = fixture(&[]).await;
    let mut client = fx.client().await;
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (503, "5.5.1"), "MAIL before EHLO");
    assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250);
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (503, "5.5.1"), "RCPT before MAIL");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"), "twin: MAIL after EHLO");
    assert_eq!(codes(&ask(&mut client, "DATA\r\n").await), (503, "5.5.1"), "DATA with no RCPT");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<y@b.test>\r\n").await), (503, "5.5.1"), "a second MAIL");
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (250, "2.1.5"), "twin: RCPT after MAIL");
    assert_eq!(ask(&mut client, "DATA\r\n").await.0, 354, "twin: DATA after RCPT");
    assert_eq!(codes(&ask(&mut client, "Subject: x\r\n\r\nbody\r\n.\r\n").await), (554, "5.3.0"), "the end of the data");
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (503, "5.5.1"), "the data ended the transaction");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&ask(&mut client, "RSET\r\n").await), (250, "2.0.0"));
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<y@b.test>\r\n").await), (250, "2.1.0"), "twin: MAIL after RSET");
}

/// P4: a bad name of EHLO and a MAIL with no brackets are `501 5.5.4`; an address literal passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_arguments_are_501() {
    let fx = fixture(&[]).await;
    let mut client = fx.client().await;
    assert_eq!(codes(&ask(&mut client, "EHLO\r\n").await), (501, "5.5.4"), "EHLO with no name");
    assert_eq!(codes(&ask(&mut client, "EHLO a_b.test\r\n").await), (501, "5.5.4"), "a name with _");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (503, "5.5.1"), "a refused EHLO sets no name");
    assert_eq!(ask(&mut client, "EHLO [192.0.2.1]\r\n").await.0, 250, "twin: an address literal");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:x@b.test\r\n").await), (501, "5.5.4"), "MAIL with no brackets");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test> BODY=BINARYMIME\r\n").await), (555, "5.5.4"), "a BODY not offered");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"), "twin: MAIL with brackets");
}

/// P10 (placeholder of Task 4): a recipient of a domain that is not a domain of the app is `550 5.7.1`; a recipient of
/// `a.test` passes (twin).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_domain_that_is_not_ours_is_relay() {
    let fx = fixture(&[]).await;
    let mut client = fx.greeted().await;
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@b.test>\r\n").await), (550, "5.7.1"), "a domain with no row");
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (250, "2.1.5"), "twin: a.test");
}

/// P11 (RFC 3030 2): the bytes of a refused `BDAT` are read and dropped, so they never reach the parser as a command.
/// Here the chunk holds `QUIT\r\n`: the session answers the next `NOOP`, not the `QUIT`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bytes_of_a_refused_bdat_are_dropped() {
    let fx = fixture(&[]).await;
    let mut client = fx.greeted().await;
    client.send(b"BDAT 6\r\nQUIT\r\nNOOP\r\n").await;
    assert_eq!(codes(&client.reply().await), (503, "5.5.1"), "BDAT with no transaction");
    assert_eq!(codes(&client.reply().await), (250, "2.0.0"), "the NOOP after the chunk");
    // Twin: a QUIT outside a chunk ends the session.
    assert_eq!(codes(&ask(&mut client, "QUIT\r\n").await), (221, "2.0.0"));
    assert_eq!(client.rest().await, b"");
}

/// P5 (C19): a line of 4097 bytes with its CRLF is `500 5.5.2` and the connection closes. Twin: a line of 4096 bytes
/// with its CRLF reaches the parser.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_line_closes() {
    let fx = fixture(&[]).await;
    let line = |len: usize| format!("NOOP {}\r\n", "a".repeat(len - 7));
    let mut client = fx.greeted().await;
    let long = line(4097);
    assert_eq!(long.len(), 4097);
    assert_eq!(ask(&mut client, &long).await, (500, "5.5.2 Line too long".to_string()));
    assert_eq!(client.rest().await, b"", "the connection closes after the reply");

    let mut twin = fx.greeted().await;
    let fits = line(4096);
    assert_eq!(fits.len(), 4096);
    let reply = ask(&mut twin, &fits).await;
    assert_ne!(reply, (500, "5.5.2 Line too long".to_string()));
    assert_eq!(codes(&reply), (250, "2.0.0"), "the parser read the line");
}

/// P6 (C20): a `SIZE` above `maxMessageBytes` is `552 5.3.4`; the limit itself passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_size_over_the_limit_is_552() {
    let fx = fixture(&[]).await;
    let mut client = fx.greeted().await;
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test> SIZE=26214401\r\n").await), (552, "5.3.4"));
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test> SIZE=26214400\r\n").await), (250, "2.1.0"), "twin: the limit");
}

/// P7 (C30, ruling 25): with `smtpIdle = "0s"` the client reads the greeting, then `421 4.4.2` and the end of the
/// stream. Twin with `"1h"`: `NOOP` gets `250`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_closes_with_421() {
    let fx = fixture(&[("smtpIdle", "0s")]).await;
    let mut client = fx.client().await;
    assert_eq!(client.reply().await, (421, "4.4.2 Idle timeout".to_string()));
    assert_eq!(client.rest().await, b"", "the connection closes after the reply");

    let twin = fixture(&[("smtpIdle", "1h")]).await;
    let mut client = twin.client().await;
    assert_eq!(codes(&ask(&mut client, "NOOP\r\n").await), (250, "2.0.0"));
}

/// P8 (C7, C39): a stop of the listener while a session waits between commands: the client reads `421 4.3.2` and the
/// end of the stream, and the session ended before the grace (no connection was aborted). The stop returns only when
/// each connection task ended, so its counts show the closed socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stop_says_421() {
    let fx = fixture(&[]).await;
    let mut client = fx.greeted().await;
    let counts = fx.listener.stop(HOUR).await;
    assert_eq!(client.reply().await, (421, "4.3.2 Service shutting down".to_string()));
    assert_eq!(client.rest().await, b"", "the connection closes after the reply");
    assert_eq!(counts.closed_stop, 0, "the session ended before the grace");
    assert_eq!(counts.open, 0, "the socket of the session is closed");
    assert_eq!(counts.accepted, 1, "the session was served");
}

/// P9: port 25 has no AUTH (`502 5.5.1`). Twin: the session goes on, and `MAIL` passes after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn port_25_has_no_auth() {
    let fx = fixture(&[]).await;
    let mut client = fx.greeted().await;
    assert_eq!(codes(&ask(&mut client, "AUTH PLAIN AHVzZXIAcGFzc3dvcmQ=\r\n").await), (502, "5.5.1"));
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"), "twin: the session goes on");
}
