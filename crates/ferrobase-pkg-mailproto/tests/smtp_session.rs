//! The SMTP session of port 25 (plan mail-3, Task 2; spec 12.1; rulings 4-9, 25-27; security C1, C7, C19, C20, C30,
//! C39).
//!
//! Each test starts a `MailHarness` (its `hostname` is `mx.example.test`) with the `domains` row `a.test`
//! (`inbound = true`) and a catch-all of `a.test` to a shared mailbox. It serves one `127.0.0.1:0` socket with
//! `TlsMode::Plain`, no `MailTls`, a throttle that admits each peer, `ListenLimits::mail()` and `InboundHandler`. The
//! same listener also serves the connections of a channel source (`ChannelAccept`): a test that needs a stream with a
//! small buffer gives one end of an in-memory pipe to it.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD` (60 s, also in `SmtpClient`), on a
//! failure path only. Each "refused" case has a twin that passes.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Row, Value, test_id};
use ferrobase_listen::{Accepted, ChannelAccept, ConnThrottle, ListenLimits, Listener, TlsMode};
use ferrobase_pkg_mailproto::MailInstance;
use ferrobase_pkg_mailproto::smtp::InboundHandler;
use ferrobase_pkg_mailproto::smtp::session::OUT_CAP;
use ferrobase_pkg_mailproto::test_support::{MailHarness, SmtpClient};
use tokio::sync::{mpsc, watch};

const HOUR: Duration = Duration::from_secs(3600);

/// The limit of a wait that must end: it fires only when the session does not end (a failure of the test).
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The greeting of the harness's host name.
const GREETING: &[u8] = b"220 mx.example.test ESMTP\r\n";

struct AdmitAll;

impl ConnThrottle for AdmitAll {
    fn admit(&self, _peer: SocketAddr) -> bool {
        true
    }
}

/// The harness, the instance, the listener and its address.
pub(crate) struct Fx {
    pub(crate) h: MailHarness,
    pub(crate) inst: Arc<MailInstance>,
    pub(crate) listener: Listener,
    addr: SocketAddr,
    /// The sender of the channel source of the listener.
    pipes: mpsc::Sender<Accepted>,
    /// The stop watch of the owner: the test stops the listener with `Listener::stop`, so it never turns true.
    _stop: watch::Sender<bool>,
}

/// The shared mailbox `box` (no quota value: the default quota) and the catch-all `*@a.test` to it, so that each address
/// of `a.test` passes `RCPT`.
fn catch_all(h: &MailHarness) {
    let row = |fields: &[(&str, &str)]| -> Row {
        fields.iter().map(|(key, value)| ((*key).to_string(), Value::Text((*value).to_string()))).collect()
    };
    let mailbox = test_id("box");
    h.system().insert("mailproto/mailboxes", row(&[("id", &mailbox), ("kind", "shared"), ("name", "box")])).expect("the mailbox row");
    let address = row(&[("id", &test_id("a-catch")), ("local_part", "*"), ("domain", &test_id("a")), ("mailbox", &mailbox)]);
    h.system().insert("mailproto/addresses", address).expect("the catch-all row");
}

/// A fixture with `settings` as the settings of the package (also of tests/smtp_data.rs).
pub(crate) async fn fixture(settings: &[(&str, &str)]) -> Fx {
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
    catch_all(&h);
    let inst = MailInstance::of_context(h.cx()).expect("an instance");
    let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = socket.local_addr().expect("the address");
    let (stop, stopping) = watch::channel(false);
    let (pipes, channel) = ChannelAccept::channel(addr, 4);
    let accepts = vec![Listener::tcp_accept(socket).expect("the TCP source"), Box::new(channel) as Box<dyn ferrobase_listen::Accept>];
    let listener = Listener::serve_from(
        accepts,
        TlsMode::Plain,
        None,
        ListenLimits::mail(),
        Arc::new(AdmitAll),
        Arc::new(InboundHandler::new(Arc::clone(&inst))),
        stopping,
    );
    Fx { h, inst, listener, addr, pipes, _stop: stop }
}

impl Fx {
    /// A client over an in-memory pipe whose buffer holds `max` bytes in each direction. It reads nothing.
    async fn pipe(&self, max: usize) -> SmtpClient {
        let (client, server) = tokio::io::duplex(max);
        let peer: SocketAddr = "192.0.2.9:2525".parse().expect("an address");
        self.pipes.send(Accepted { stream: Box::new(server), peer, front_tls: None }).await.expect("the listener takes the pipe");
        SmtpClient::over(client)
    }

    /// The end reason of the first session that ends.
    async fn first_end(&self) -> &'static str {
        let mut ends = self.inst.smtp_ends();
        let ended =
            tokio::time::timeout(HANG_GUARD, ends.wait_for(|ends| !ends.is_empty())).await.expect("a session ends in the hang guard");
        ended.expect("the instance is alive")[0]
    }

    /// A client that read the greeting.
    pub(crate) async fn client(&self) -> SmtpClient {
        let mut client = SmtpClient::connect(self.addr).await;
        assert_eq!(client.reply().await, (220, "mx.example.test ESMTP".to_string()), "the greeting");
        client
    }

    /// A client after `EHLO c.test`.
    pub(crate) async fn greeted(&self) -> SmtpClient {
        let mut client = self.client().await;
        client.send(b"EHLO c.test\r\n").await;
        assert_eq!(client.reply().await.0, 250, "EHLO");
        client
    }
}

/// Sends `line` and gives the reply.
pub(crate) async fn ask(client: &mut SmtpClient, line: &str) -> (u16, String) {
    client.send(line.as_bytes()).await;
    client.reply().await
}

/// The code and the enhanced status code of a reply (its text up to the first space).
pub(crate) fn codes(reply: &(u16, String)) -> (u16, &str) {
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
    assert_eq!(codes(&ask(&mut client, "Subject: x\r\n\r\nbody\r\n.\r\n").await), (250, "2.0.0"), "the end of the data");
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
    let counts = tokio::time::timeout(HANG_GUARD, fx.listener.stop(HOUR)).await.expect("the stop ends before the hang guard");
    assert_eq!(client.reply().await, (421, "4.3.2 Service shutting down".to_string()));
    assert_eq!(client.rest().await, b"", "the connection closes after the reply");
    assert_eq!(counts.closed_stop, 0, "the session ended before the grace");
    assert_eq!(counts.open, 0, "the socket of the session is closed");
    assert_eq!(counts.accepted, 1, "the session was served");
}

/// P8b (C7, ruling 26): a stop while a session is in DATA. The session ends the data and answers it, and then answers
/// `421 4.3.2` in place of the next command that the client pipelined after the data. A second session that waits
/// between commands reads its `421` first, so the test knows that the stop is set before it sends the end of the data.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_in_data_ends_the_data_then_says_421() {
    let fx = fixture(&[]).await;
    let mut sender = fx.greeted().await;
    assert_eq!(codes(&ask(&mut sender, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&ask(&mut sender, "RCPT TO:<u@a.test>\r\n").await), (250, "2.1.5"));
    assert_eq!(ask(&mut sender, "DATA\r\n").await.0, 354);
    sender.send(b"Subject: x\r\n\r\n").await;
    let mut waiting = fx.greeted().await;
    let listener = fx.listener;
    let stop = ferrobase_spawn::spawn(listener.stop(HOUR));
    assert_eq!(codes(&waiting.reply().await), (421, "4.3.2"), "the session between commands");
    sender.send(b"body\r\n.\r\nNOOP\r\n").await;
    assert_eq!(codes(&sender.reply().await), (250, "2.0.0"), "the data is answered");
    assert_eq!(codes(&sender.reply().await), (421, "4.3.2"), "the next command gets 421");
    assert_eq!(sender.rest().await, b"", "the connection closes after the reply");
    let counts = tokio::time::timeout(HANG_GUARD, stop).await.expect("the stop ends before the hang guard").expect("the stop task");
    assert_eq!(counts.closed_stop, 0, "each session ended before the grace");
}

/// I1: a client that pipelines many commands and does not read: the session writes the replies that wait when they
/// reach `OUT_CAP` bytes, so no write is larger than `OUT_CAP` and one reply. The replies of 2000 refused recipients
/// (31 bytes each) are more than 60 KiB.
///
/// The split of the bytes is fixed: the test runs on one thread over a pipe that holds 1 MiB, so the one write of the
/// client puts the whole group in the pipe before the session reads again. Each poll of the session then finds a full
/// line, and only the cap writes the replies.
#[tokio::test]
async fn the_replies_are_written_at_the_cap() {
    const RELAY: &str = "550 5.7.1 Relay access denied\r\n";
    const COUNT: usize = 2000;
    let fx = fixture(&[]).await;
    let mut client = fx.pipe(1 << 20).await;
    assert_eq!(client.reply().await.0, 220, "the greeting");
    assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250, "EHLO");
    let mut group = String::from("MAIL FROM:<x@b.test>\r\n");
    group.push_str(&"RCPT TO:<u@b.test>\r\n".repeat(COUNT));
    client.send(group.as_bytes()).await;
    assert_eq!(codes(&client.reply().await), (250, "2.1.0"));
    for _ in 0..COUNT {
        assert_eq!(codes(&client.reply().await), (550, "5.7.1"));
    }
    let peak = fx.inst.smtp_write_peak();
    assert!(peak >= OUT_CAP, "the replies reached the cap: {peak}");
    assert!(peak < OUT_CAP + RELAY.len(), "no write is larger than the cap and one reply: {peak}");
}

/// I2 (ruling 25): each write of the session has the idle limit. With `smtpIdle = "0s"` and a pipe that holds 16 bytes,
/// a client that does not read gets the first 16 bytes of the greeting, and the session ends with `write_idle`. Twin with
/// `"1h"`: a client that reads gets the greeting and a reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_does_not_read_is_closed() {
    let fx = fixture(&[("smtpIdle", "0s")]).await;
    let mut client = fx.pipe(16).await;
    assert_eq!(fx.first_end().await, "write_idle");
    assert_eq!(client.rest().await, &GREETING[..16], "the bytes that the pipe held, then the end of the stream");

    let twin = fixture(&[("smtpIdle", "1h")]).await;
    let mut client = twin.pipe(16).await;
    assert_eq!(client.reply().await, (220, "mx.example.test ESMTP".to_string()));
    assert_eq!(codes(&ask(&mut client, "NOOP\r\n").await), (250, "2.0.0"));
}

/// M1: a client that closes its write side after a pipelined group gets the replies of the group, then the end of the
/// stream. The test runs on one thread, so the session reads the two lines and the end of the stream in one turn.
#[tokio::test]
async fn a_closed_client_gets_the_replies_of_its_group() {
    let fx = fixture(&[]).await;
    let mut client = fx.pipe(4096).await;
    assert_eq!(client.reply().await, (220, "mx.example.test ESMTP".to_string()));
    client.send(b"NOOP\r\nNOOP\r\n").await;
    client.finish().await;
    assert_eq!(client.rest().await, b"250 2.0.0 Ok\r\n250 2.0.0 Ok\r\n");
    assert_eq!(fx.first_end().await, "client_closed");
}

/// P12 (ruling 5): a bare LF ends a command line; the end mark of DATA is CRLF-strict, so neither a line `.\n` nor a
/// line `.\r\n` after a bare LF ends the data, and the session answers one reply for each data.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bare_lf_ends_a_command_but_not_the_data() {
    let fx = fixture(&[]).await;
    let mut client = fx.greeted().await;
    assert_eq!(codes(&ask(&mut client, "NOOP\n").await), (250, "2.0.0"), "a command with a bare LF");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (250, "2.1.5"));
    assert_eq!(ask(&mut client, "DATA\r\n").await.0, 354);
    assert_eq!(codes(&ask(&mut client, "x\r\n.\nmore\r\n.\r\n").await), (250, "2.0.0"), "one reply, at the CRLF end mark");
    assert_eq!(codes(&ask(&mut client, "NOOP\r\n").await), (250, "2.0.0"), "no reply of a line after .\\n");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (250, "2.1.5"));
    assert_eq!(ask(&mut client, "DATA\r\n").await.0, 354);
    assert_eq!(codes(&ask(&mut client, "x\n.\r\nmore\r\n.\r\n").await), (250, "2.0.0"), "a .CRLF after a bare LF is data");
    let messages = fx.inst.smtp_messages().borrow().clone();
    // The `.\n` after a CRLF is a line that starts with a dot, so its dot goes (RFC 5321 4.5.2); after a bare LF the line
    // is data as it is.
    assert_eq!(messages, [b"x\r\n\nmore\r\n".to_vec(), b"x\n.\r\nmore\r\n".to_vec()], "each end mark is CRLF-strict");
    assert_eq!(codes(&ask(&mut client, "NOOP\r\n").await), (250, "2.0.0"), "no reply of a line after \\n.\\r\\n");
}

/// P9: port 25 has no AUTH (`502 5.5.1`). Twin: the session goes on, and `MAIL` passes after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn port_25_has_no_auth() {
    let fx = fixture(&[]).await;
    let mut client = fx.greeted().await;
    assert_eq!(codes(&ask(&mut client, "AUTH PLAIN AHVzZXIAcGFzc3dvcmQ=\r\n").await), (502, "5.5.1"));
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"), "twin: the session goes on");
}
