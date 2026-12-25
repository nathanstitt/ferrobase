//! STARTTLS on port 25 (plan mail-3, Task 3; spec 12.1, 12.2; RFC 3207; rulings 5, 6, 12; security C2, C3).
//!
//! Each test starts a `MailHarness` (its `hostname` is `mx.example.test`) with the `domains` row `a.test`
//! (`inbound = true`) and a catch-all of `a.test` to a shared mailbox. It serves one `127.0.0.1:0` socket and a channel
//! source (`ChannelAccept`) with `InboundHandler`, `ListenLimits::mail()` and a throttle that admits each peer. The TLS
//! listener is `TlsMode::StartTls` with a `MailTls` for the name `mx.a.test`: a leaf signed by a test CA, both made with
//! rcgen from the fixed keys of the listen layer's tests (`crates/ferrobase-listen/tests/fixtures`). The client trusts
//! the DER form of that CA.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD` (60 s, also in `SmtpClient`), on a
//! failure path only. Each "refused" case has a twin that passes.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Row, Value, test_id};
use ferrobase_listen::{Accepted, ChannelAccept, ConnThrottle, FrontTls, ListenLimits, Listener, MailTls, TlsMode};
use ferrobase_pkg_mailproto::MailInstance;
use ferrobase_pkg_mailproto::smtp::{Envelope, InboundHandler};
use ferrobase_pkg_mailproto::test_support::{MailHarness, SmtpClient};
use ferrobase_tls::certified::{key_from_pem, parse_chain_and_key};
use ferrobase_tls::resolver::CertResolver;
use tokio::sync::{mpsc, watch};

/// The limit of a wait that must end: it fires only when the session does not end (a failure of the test).
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The name of the certificate of the TLS listener.
const NAME: &str = "mx.a.test";

/// The greeting of the harness's host name.
const GREETING: &[u8] = b"220 mx.example.test ESMTP\r\n";

/// The reply to `STARTTLS` before the handshake.
const TLS_GO: &[u8] = b"220 2.0.0 Ready to start TLS\r\n";

/// The fixed keys of the listen layer's tests (mail-1a ruling 23); they guard nothing.
const CA_KEY: &str = include_str!("../../ferrobase-listen/tests/fixtures/ca.key");
const LEAF_KEY: &str = include_str!("../../ferrobase-listen/tests/fixtures/leaf.key");

/// The EHLO list of a plain connection of a TLS listener.
const EHLO_PLAIN: [&str; 8] =
    ["mx.example.test", "PIPELINING", "SIZE 26214400", "8BITMIME", "SMTPUTF8", "ENHANCEDSTATUSCODES", "CHUNKING", "STARTTLS"];

struct AdmitAll;

impl ConnThrottle for AdmitAll {
    fn admit(&self, _peer: SocketAddr) -> bool {
        true
    }
}

/// The TLS of the server (a leaf of `mx.a.test` signed by the test CA) and the DER form of the test CA.
fn pki() -> (MailTls, Vec<u8>) {
    // The validity of rcgen's default (1975 to 4096) is fixed, and so are the serials: no random input.
    let ca_key = rcgen::KeyPair::from_pem(CA_KEY).expect("the CA key");
    let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).expect("the CA params");
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca.distinguished_name.push(rcgen::DnType::CommonName, "ferrobase-pkg-mailproto test CA");
    ca.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::DigitalSignature];
    ca.serial_number = Some(rcgen::SerialNumber::from(1_u64));
    let ca_cert = ca.self_signed(&ca_key).expect("the CA certificate");
    let issuer = rcgen::Issuer::new(ca, ca_key);

    let leaf_key = rcgen::KeyPair::from_pem(LEAF_KEY).expect("the leaf key");
    let mut leaf = rcgen::CertificateParams::new(vec![NAME.to_owned()]).expect("the leaf params");
    leaf.serial_number = Some(rcgen::SerialNumber::from(2_u64));
    let leaf_cert = leaf.signed_by(&leaf_key, &issuer).expect("the leaf certificate");

    let chain = format!("{}{}", leaf_cert.pem(), ca_cert.pem());
    let certified = parse_chain_and_key(chain.as_bytes(), key_from_pem(LEAF_KEY.as_bytes()).expect("the key")).expect("the chain");
    let resolver = CertResolver::new(vec![NAME.to_owned()]);
    assert!(resolver.set(NAME, certified), "the resolver takes the leaf");
    (MailTls::new(resolver, NAME).expect("the TLS of the listener"), ca_cert.der().to_vec())
}

/// The harness, the instance, the listener, its address and the DER form of the test CA.
struct Fx {
    _h: MailHarness,
    inst: Arc<MailInstance>,
    listener: Listener,
    addr: SocketAddr,
    ca: Vec<u8>,
    /// The sender of the channel source of the listener.
    pipes: mpsc::Sender<Accepted>,
    /// The stop watch of the owner: it never turns true.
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

/// A fixture with `settings` as the settings of the package, and a listener of `mode`, with the TLS of [`pki`] when
/// `with_tls` is true.
async fn fixture(settings: &[(&str, &str)], mode: TlsMode, with_tls: bool) -> Fx {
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
    let inst = h.offline_instance();
    let (tls, ca) = pki();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = socket.local_addr().expect("the address");
    let (stop, stopping) = watch::channel(false);
    let (pipes, channel) = ChannelAccept::channel(addr, 4);
    let accepts = vec![Listener::tcp_accept(socket).expect("the TCP source"), Box::new(channel) as Box<dyn ferrobase_listen::Accept>];
    let listener = Listener::serve_from(
        accepts,
        mode,
        with_tls.then_some(tls),
        ListenLimits::mail(),
        Arc::new(AdmitAll),
        Arc::new(InboundHandler::new(Arc::clone(&inst))),
        stopping,
    );
    Fx { _h: h, inst, listener, addr, ca, pipes, _stop: stop }
}

/// A fixture of a `StartTls` listener with the TLS of [`pki`].
async fn tls_fixture(settings: &[(&str, &str)]) -> Fx {
    fixture(settings, TlsMode::StartTls, true).await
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
        assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250, "EHLO");
        client
    }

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

    /// The envelopes of the transactions whose data ended.
    fn envelopes(&self) -> Vec<Envelope> {
        self.inst.smtp_envelopes().borrow().clone()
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

/// The lines of an EHLO reply.
fn lines(reply: &(u16, String)) -> Vec<&str> {
    reply.1.lines().collect()
}

/// One transaction to `u@a.test` whose data ends (`250 2.0.0 Ok <id>`; Task 11 stores the message).
async fn transaction(client: &mut SmtpClient) {
    assert_eq!(codes(&ask(client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&ask(client, "RCPT TO:<u@a.test>\r\n").await), (250, "2.1.5"));
    assert_eq!(ask(client, "DATA\r\n").await.0, 354);
    assert_eq!(codes(&ask(client, "Subject: x\r\n\r\nbody\r\n.\r\n").await), (250, "2.0.0"));
}

/// S1 (RFC 3207 4.2): `EHLO` lists `STARTTLS`; after the handshake the session has no name and no transaction, so `MAIL`
/// and `RCPT` before the second `EHLO` are `503 5.5.1`; the second `EHLO` does not list `STARTTLS`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starttls_upgrades_and_resets() {
    let fx = tls_fixture(&[]).await;
    let mut client = fx.client().await;
    let ehlo = ask(&mut client, "EHLO c.test\r\n").await;
    assert_eq!((ehlo.0, lines(&ehlo)), (250, EHLO_PLAIN.to_vec()), "a plain connection is offered STARTTLS");
    // A transaction that is open at STARTTLS ends with it.
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    let mut client = client.starttls(&fx.ca, NAME).await;
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (503, "5.5.1"), "no transaction after the handshake");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (503, "5.5.1"), "no name after the handshake");
    let ehlo = ask(&mut client, "EHLO c.test\r\n").await;
    assert_eq!((ehlo.0, lines(&ehlo)), (250, EHLO_PLAIN[..7].to_vec()), "a TLS connection is not offered STARTTLS");
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"), "twin: MAIL after the second EHLO");
}

/// S2 (C2; CVE-2011-0411): a command that the client pipelines after `STARTTLS` is dropped before the handshake. After it
/// the first reply is the reply to `EHLO`, never a reply to the injected `MAIL`, and the listener counts the 22 bytes of
/// `MAIL FROM:<x@b.test>\r\n`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pipelined_command_after_starttls_is_dropped() {
    let fx = tls_fixture(&[]).await;
    let mut client = fx.greeted().await;
    client.send(b"STARTTLS\r\nMAIL FROM:<x@b.test>\r\n").await;
    let mut client = client.upgrade(&fx.ca, NAME).await;
    let ehlo = ask(&mut client, "EHLO c.test\r\n").await;
    assert_eq!((ehlo.0, lines(&ehlo)), (250, EHLO_PLAIN[..7].to_vec()), "the first reply after the handshake is the EHLO reply");
    // No reply of the injected command waits: the next command gets its own.
    assert_eq!(codes(&ask(&mut client, "NOOP\r\n").await), (250, "2.0.0"));
    assert_eq!(fx.listener.counts().dropped_before_tls, 22);
}

/// S3 (C3): `STARTTLS` on a TLS connection is `503 5.5.1`; `STARTTLS` with an argument is `501 5.5.4`, on a TLS and on a
/// plain connection. Twins: the session goes on after each refusal, and a plain connection whose `STARTTLS` was refused
/// is still offered `STARTTLS`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_starttls_is_503() {
    let fx = tls_fixture(&[]).await;
    let mut plain = fx.greeted().await;
    assert_eq!(codes(&ask(&mut plain, "STARTTLS now\r\n").await), (501, "5.5.4"), "an argument on a plain connection");
    let ehlo = ask(&mut plain, "EHLO c.test\r\n").await;
    assert_eq!((ehlo.0, lines(&ehlo)), (250, EHLO_PLAIN.to_vec()), "twin: the connection is still plain");
    let mut client = plain.starttls(&fx.ca, NAME).await;
    assert_eq!(codes(&ask(&mut client, "STARTTLS\r\n").await), (503, "5.5.1"), "a second STARTTLS");
    assert_eq!(codes(&ask(&mut client, "STARTTLS now\r\n").await), (501, "5.5.4"), "an argument on a TLS connection");
    assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250, "twin: the TLS session goes on");
}

/// S4 (spec 12.2; ruling 12): port 25 does not require TLS. A client that never upgrades gets `250` at `RCPT`, and its
/// envelope has no TLS and the protocol word `ESMTP`. Twin: after an upgrade the envelope holds the TLS version and the
/// cipher suite, and the protocol word is `ESMTPS`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_text_still_delivers_on_25() {
    let fx = tls_fixture(&[]).await;
    let mut plain = fx.greeted().await;
    transaction(&mut plain).await;
    let envelopes = fx.envelopes();
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0].tls, None, "a plain transaction");
    assert_eq!(envelopes[0].protocol(), "ESMTP");

    let mut client = fx.greeted().await.starttls(&fx.ca, NAME).await;
    assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250);
    transaction(&mut client).await;
    let envelopes = fx.envelopes();
    assert_eq!(envelopes.len(), 2);
    let tls = envelopes[1].tls.as_ref().expect("twin: the TLS of the transaction");
    assert_eq!(tls.version, "TLSv1_3");
    assert!(tls.cipher_suite.starts_with("TLS13_"), "the cipher suite: {}", tls.cipher_suite);
    assert_eq!(tls.server_name.as_deref(), Some(NAME));
    assert!(!tls.terminated_in_front);
    assert_eq!(envelopes[1].protocol(), "ESMTPS");
}

/// S4b (M2 of the final review, RFC 3848): after `HELO` the protocol word is `SMTP`, on a plain and on a TLS session.
/// Twin: after `EHLO` on the same TLS session it is `ESMTPS`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helo_is_smtp() {
    let fx = tls_fixture(&[]).await;
    let mut plain = fx.client().await;
    assert_eq!(ask(&mut plain, "HELO c.test\r\n").await.0, 250);
    transaction(&mut plain).await;
    let mut client = fx.greeted().await.starttls(&fx.ca, NAME).await;
    assert_eq!(ask(&mut client, "HELO c.test\r\n").await.0, 250);
    transaction(&mut client).await;
    assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250);
    transaction(&mut client).await;
    let envelopes = fx.envelopes();
    let words: Vec<_> = envelopes.iter().map(Envelope::protocol).collect();
    assert_eq!(words, ["SMTP", "SMTP", "ESMTPS"]);
    assert!(envelopes[1].tls.is_some(), "the second HELO is on TLS");
}

/// S7 (A-I2 of the final review): `STARTTLS` after a `BDAT` chunk that is not the last ends the transaction, and its
/// spool file is removed on a blocking thread before the handshake: no spool is dropped with its file on disk. Twin: the
/// TLS session then delivers a message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starttls_removes_the_spool_of_open_chunks() {
    let fx = tls_fixture(&[]).await;
    let mut client = fx.greeted().await;
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (250, "2.1.5"));
    assert_eq!(codes(&ask(&mut client, "BDAT 5\r\nX: 1\r").await), (250, "2.0.0"), "the first chunk");
    let path = fx.inst.spool_paths().borrow().last().cloned().expect("the chunk has a spool");
    assert!(path.exists(), "the spool of the open chunks");
    let mut client = client.starttls(&fx.ca, NAME).await;
    assert!(!path.exists(), "the spool is gone after the handshake");
    assert_eq!(*fx.inst.spool_budget.sync_drops().borrow(), 0, "no spool was dropped with its file");
    assert_eq!(*fx.inst.spool_budget.used().borrow(), 0, "the spool gave its bytes back");
    assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250);
    transaction(&mut client).await;
}

/// S5: a `StartTls` listener with no `MailTls`, and a `Plain` listener (the `/plain` bind form, and each listener of a
/// shard): `EHLO` does not list `STARTTLS`, and `STARTTLS` is `502 5.5.1`. Twin: the session goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_tls_offers_no_starttls() {
    for (mode, case) in [(TlsMode::StartTls, "a StartTls listener with no MailTls"), (TlsMode::Plain, "a Plain listener")] {
        let fx = fixture(&[], mode, false).await;
        let mut client = fx.client().await;
        let ehlo = ask(&mut client, "EHLO c.test\r\n").await;
        assert_eq!((ehlo.0, lines(&ehlo)), (250, EHLO_PLAIN[..7].to_vec()), "{case}: no STARTTLS in EHLO");
        assert_eq!(codes(&ask(&mut client, "STARTTLS\r\n").await), (502, "5.5.1"), "{case}");
        assert_eq!(codes(&ask(&mut client, "NOOP\r\n").await), (250, "2.0.0"), "{case}: twin");
    }
}

/// S6 (carry of the Task 2 review): the go reply and the handshake have the idle limit of the session. With
/// `smtpIdle = "0s"` and a pipe that holds 40 bytes, a client that sent `STARTTLS` and does not read gets the greeting and
/// the 13 bytes of the go reply that fit, then the end of the stream; the session ends with `starttls_idle`. Twin
/// `"1h"`: a client that reads gets the reply, and the handshake passes over the same pipe.
///
/// One thread: the client writes `STARTTLS` before the session runs, so the session finds the line at its first read
/// and never starts the idle close of a read.
#[tokio::test(flavor = "current_thread")]
async fn a_client_that_does_not_read_the_go_reply_is_closed() {
    let fx = tls_fixture(&[("smtpIdle", "0s")]).await;
    let mut client = fx.pipe(40).await;
    client.send(b"STARTTLS\r\n").await;
    assert_eq!(fx.first_end().await, "starttls_idle");
    let rest = client.rest().await;
    assert_eq!(rest, [GREETING, &TLS_GO[..13]].concat(), "{:?}", String::from_utf8_lossy(&rest));

    let twin = tls_fixture(&[("smtpIdle", "1h")]).await;
    let mut client = twin.pipe(40).await;
    client.send(b"STARTTLS\r\n").await;
    assert_eq!(client.reply().await, (220, "mx.example.test ESMTP".to_string()), "the greeting");
    let mut client = client.upgrade(&twin.ca, NAME).await;
    assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250, "twin");
}

/// S7 (carry of the Task 3 review): a handshake that fails ends the session with `tls_failed`, and the server writes no
/// clear-text reply after the go reply: the bytes after it are empty or one TLS record (content type 21, an alert). The
/// client sends SMTP commands in place of a ClientHello. Twin: S1, where the handshake passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_handshake_ends_with_no_plain_reply() {
    const ALERT: u8 = 21;
    let fx = tls_fixture(&[]).await;
    let mut client = fx.greeted().await;
    assert_eq!(ask(&mut client, "STARTTLS\r\n").await, (220, "2.0.0 Ready to start TLS".to_string()));
    client.send(b"EHLO c.test\r\nNOOP\r\n").await;
    assert_eq!(fx.first_end().await, "tls_failed");
    let rest = client.rest().await;
    assert!(rest.first().is_none_or(|byte| *byte == ALERT), "no clear-text reply after the go reply: {:?}", String::from_utf8_lossy(&rest));
    assert!(fx.envelopes().is_empty(), "no transaction");
}

/// A connection of the pipe source whose TLS a front ended; `started` is true when the front ran STARTTLS.
async fn behind_a_front(fx: &Fx, started: bool) -> SmtpClient {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let peer: SocketAddr = "192.0.2.9:2525".parse().expect("an address");
    let front_tls = Some(FrontTls { server_name: Some(NAME.to_owned()), started });
    fx.pipes.send(Accepted { stream: Box::new(server), peer, front_tls }).await.expect("the listener takes the pipe");
    SmtpClient::over(client)
}

/// S8 (plan 9-3, ruling 33): behind a front that ran STARTTLS, the front sent the greeting, so the session sends none:
/// the first reply is the reply to `EHLO`. `STARTTLS` is not offered and gets `503`, and the transaction has TLS. Twin:
/// behind a front that ended implicit TLS, the session greets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_second_greeting_after_a_front_ran_starttls() {
    let fx = tls_fixture(&[]).await;
    let mut client = behind_a_front(&fx, true).await;
    let ehlo = ask(&mut client, "EHLO c.test\r\n").await;
    assert_eq!((ehlo.0, lines(&ehlo)), (250, EHLO_PLAIN[..7].to_vec()), "the first reply is the EHLO reply");
    assert_eq!(codes(&ask(&mut client, "STARTTLS\r\n").await), (503, "5.5.1"));
    transaction(&mut client).await;
    let envelopes = fx.envelopes();
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0].protocol(), "ESMTPS");

    let mut implicit = behind_a_front(&fx, false).await;
    assert_eq!(implicit.reply().await, (220, "mx.example.test ESMTP".to_string()), "twin: implicit TLS gets the greeting");
}
