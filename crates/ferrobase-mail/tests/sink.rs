//! The SMTP sink of `test-support`, with `lettre` as its client (fact F5).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_mail::message::{OutgoingMail, Recipient, Sender, build, parse_address};
use ferrobase_mail::sink::{RcptRefusal, SinkEvent, SinkOptions, SmtpSink};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, CertificateStore, Tls, TlsParameters};
use lettre::transport::smtp::response::Response;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use rustls::ServerConfig;
use rustls_pki_types::PrivateKeyDer;

/// The longest wait for one event. It is a failure path only: no passing test waits this long.
const HANG_GUARD: Duration = Duration::from_secs(60);
const ID: [u8; 16] = [0xab; 16];

type Transport = AsyncSmtpTransport<Tokio1Executor>;

async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what} did not end"))
}

fn message() -> lettre::Message {
    let sender = Sender::new("noreply@a.example", None).expect("sender");
    let mail = OutgoingMail::single(
        parse_address("ann@b.example").expect("to"),
        None,
        "Hi".to_owned(),
        "Hello\r\n.dotted line\r\n".to_owned(),
        None,
    );
    build(&sender, &mail, ID).expect("builds")
}

fn plain_client(port: u16) -> Transport {
    Transport::builder_dangerous("127.0.0.1").port(port).tls(Tls::None).build()
}

#[expect(
    deprecated,
    reason = "rustls 0.23.48 marks the ring provider deprecated because it has no post-quantum key exchange; the plan pins ring and no aws-lc-rs, and a test on loopback does not need it"
)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A server config for `localhost`, and the DER of the CA that signed it.
fn localhost_tls() -> (Arc<ServerConfig>, Vec<u8>) {
    let ca_key = KeyPair::generate().expect("ca key");
    let mut ca = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca_der = ca.self_signed(&ca_key).expect("ca").der().clone();
    let issuer = Issuer::from_ca_cert_der(&ca_der, ca_key).expect("issuer");

    let leaf_key = KeyPair::generate().expect("leaf key");
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).expect("leaf params");
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_der = leaf.signed_by(&leaf_key, &issuer).expect("leaf").der().clone();

    let key = PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into());
    let config = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![leaf_der], key)
        .expect("cert");
    (Arc::new(config), ca_der.to_vec())
}

async fn send(client: &Transport) -> Result<Response, lettre::transport::smtp::Error> {
    guarded("a send", client.send(message())).await
}

#[tokio::test]
async fn k1_a_plain_session() {
    let sink = SmtpSink::start(SinkOptions::default()).await.expect("sink");
    let response = send(&plain_client(sink.port())).await.expect("sent");
    assert_eq!(response.code().to_string(), "250");

    let messages = sink.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].from, "noreply@a.example");
    assert_eq!(messages[0].to, vec!["ann@b.example".to_owned()]);
    assert!(!messages[0].tls);
    assert_eq!(messages[0].auth, None);
    assert!(messages[0].data.contains("Subject: Hi"), "{}", messages[0].data);
    assert!(messages[0].data.contains("\r\n.dotted line"), "dot-stuffing is removed: {}", messages[0].data);

    let events = sink.events();
    assert_eq!(events[..2], [SinkEvent::Connected, SinkEvent::Ehlo], "{events:?}");
    let position =
        |wanted: SinkEvent| events.iter().position(|event| *event == wanted).unwrap_or_else(|| panic!("{wanted:?} in {events:?}"));
    assert!(position(SinkEvent::MailFrom) < position(SinkEvent::RcptTo));
    assert!(position(SinkEvent::RcptTo) < position(SinkEvent::Data));
}

#[tokio::test]
async fn k2_a_refusal_at_rcpt() {
    let sink = SmtpSink::start(SinkOptions { refuse_rcpt: Some(550), ..SinkOptions::default() }).await.expect("sink");
    let error = send(&plain_client(sink.port())).await.expect_err("refused");
    assert!(error.is_permanent(), "{error:?}");
    assert_eq!(error.status().map(|code| code.to_string()), Some("550".to_owned()));
    assert!(sink.messages().is_empty());
}

/// A message from `noreply@a.example` to each address of `to`, in order.
fn message_to(to: &[&str]) -> lettre::Message {
    let sender = Sender::new("noreply@a.example", None).expect("sender");
    let mut mail = OutgoingMail::single(parse_address(to[0]).expect("to"), None, "Hi".to_owned(), "Hello".to_owned(), None);
    mail.to = to.iter().map(|address| Recipient { address: parse_address(address).expect("to"), name: None }).collect();
    build(&sender, &mail, ID).expect("builds")
}

fn partial_client(port: u16) -> Transport {
    Transport::builder_dangerous("127.0.0.1").port(port).tls(Tls::None).allow_partial_recipients(true).build()
}

fn refusal(address: &str, code: u16, text: &str) -> RcptRefusal {
    RcptRefusal { address: address.to_owned(), code, text: text.to_owned() }
}

#[tokio::test]
async fn k_chosen_addresses_are_refused_with_their_code_and_text() {
    let options = SinkOptions {
        refuse_rcpt_to: vec![
            refusal("r550@b.example", 550, "5.1.1 <r550@b.example> marker-reply-550"),
            refusal("R450@b.example", 450, "4.2.0 r450@b.example: marker-reply-450"),
        ],
        ..SinkOptions::default()
    };
    let sink = SmtpSink::start(options).await.expect("sink");
    let client = partial_client(sink.port());
    let sent = guarded("a send", client.send(message_to(&["r550@b.example", "ok@b.example", "r450@b.example"]))).await;
    sent.expect("sent to the accepted one");
    let replies = sink.rcpt_replies();
    let expected = [("r550@b.example", 550), ("ok@b.example", 250), ("r450@b.example", 450)].map(|(a, c)| (a.to_owned(), c));
    assert_eq!(replies, expected);
    let messages = sink.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].to, vec!["ok@b.example".to_owned()]);
}

#[tokio::test]
async fn k_the_knobs_of_r12() {
    let sink = SmtpSink::start(SinkOptions { refuse_mail: Some(451), ..SinkOptions::default() }).await.expect("sink");
    let error = send(&partial_client(sink.port())).await.expect_err("MAIL is deferred");
    assert!(error.is_transient(), "{error:?}");
    assert_eq!(error.status().map(|code| code.to_string()), Some("451".to_owned()));
    assert!(!sink.events().contains(&SinkEvent::RcptTo), "{:?}", sink.events());

    let sink = SmtpSink::start(SinkOptions { close_after_dot: true, ..SinkOptions::default() }).await.expect("sink");
    let error = send(&partial_client(sink.port())).await.expect_err("no reply to the dot");
    assert!(!error.is_permanent() && !error.is_transient(), "{error:?}");
    assert!(sink.events().contains(&SinkEvent::Data), "{:?}", sink.events());
    assert!(sink.messages().is_empty());

    let sink = SmtpSink::start(SinkOptions { silent: true, ..SinkOptions::default() }).await.expect("sink");
    let mut raw = tokio::net::TcpStream::connect(("127.0.0.1", sink.port())).await.expect("connect");
    guarded("the silent session", sink.sessions_reach(1)).await;
    let mut byte = [0_u8; 1];
    // The client closes its side first: the sink, which sent nothing, then ends the session and closes, so the read gets
    // the end of the stream and no byte.
    tokio::io::AsyncWriteExt::shutdown(&mut raw).await.expect("shutdown");
    let read = guarded("the end of the session", tokio::io::AsyncReadExt::read(&mut raw, &mut byte)).await.expect("read");
    assert_eq!(read, 0, "the silent sink sent a byte");
    assert!(sink.events() == [SinkEvent::Connected, SinkEvent::Closed], "{:?}", sink.events());
}

#[tokio::test]
async fn k3_starttls_and_auth() {
    let (tls, ca) = localhost_tls();
    let options =
        SinkOptions { tls: Some(tls), offer_starttls: true, auth: Some(("u".to_owned(), "p".to_owned())), ..SinkOptions::default() };
    let sink = SmtpSink::start(options).await.expect("sink");

    let parameters = TlsParameters::builder("localhost".to_owned())
        .certificate_store(CertificateStore::None)
        .add_root_certificate(Certificate::from_der(ca).expect("ca der"))
        .build()
        .expect("parameters");
    let client = Transport::builder_dangerous("localhost")
        .port(sink.port())
        .tls(Tls::Required(parameters))
        .credentials(Credentials::new("u".to_owned(), "p".to_owned()))
        .build();
    send(&client).await.expect("sent");

    let messages = sink.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].tls);
    assert_eq!(messages[0].auth, Some(("u".to_owned(), "p".to_owned())));
    let events = sink.events();
    let position =
        |wanted: SinkEvent| events.iter().position(|event| *event == wanted).unwrap_or_else(|| panic!("{wanted:?} in {events:?}"));
    assert!(position(SinkEvent::StartTls) < position(SinkEvent::Auth));
}

#[tokio::test]
async fn k4_hold_and_count() {
    let sink = SmtpSink::start(SinkOptions::default()).await.expect("sink");
    sink.hold();
    let client = plain_client(sink.port());
    let first = ferrobase_spawn::spawn({
        let client = client.clone();
        async move { send(&client).await }
    });
    let second = ferrobase_spawn::spawn(async move { send(&client).await });

    guarded("two open sessions", sink.sessions_reach(2)).await;
    assert_eq!(sink.max_sessions(), 2);
    assert!(sink.messages().is_empty());

    sink.open();
    first.await.expect("task").expect("first sent");
    second.await.expect("task").expect("second sent");
    guarded("two messages", sink.messages_reach(2)).await;
    assert_eq!(sink.messages().len(), 2);
}

/// A raw client, to see the replies of the sink word for word.
struct Raw {
    reader: tokio::io::BufReader<tokio::net::TcpStream>,
}

impl Raw {
    async fn connect(port: u16) -> Raw {
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
        Raw { reader: tokio::io::BufReader::new(stream) }
    }

    async fn line(&mut self) -> String {
        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        guarded("a reply", self.reader.read_line(&mut line)).await.expect("read");
        line.trim_end().to_owned()
    }

    async fn say(&mut self, text: &str) {
        use tokio::io::AsyncWriteExt;
        self.reader.write_all(text.as_bytes()).await.expect("write");
    }

    /// The lines of a reply, to the line that has a space after the code.
    async fn reply(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = self.line().await;
            let last = line.as_bytes().get(3) != Some(&b'-');
            lines.push(line);
            if last {
                return lines;
            }
        }
    }

    async fn greeted(port: u16) -> (Raw, Vec<String>) {
        let mut raw = Raw::connect(port).await;
        assert_eq!(raw.line().await, "220 sink");
        raw.say("EHLO x\r\n").await;
        let ehlo = raw.reply().await;
        (raw, ehlo)
    }
}

#[tokio::test]
async fn k5_auth_login_in_two_steps() {
    let options = SinkOptions { auth: Some(("u".to_owned(), "p".to_owned())), ..SinkOptions::default() };
    let sink = SmtpSink::start(options).await.expect("sink");
    let (mut raw, ehlo) = Raw::greeted(sink.port()).await;
    assert!(ehlo.iter().any(|line| line.contains("AUTH PLAIN LOGIN")), "{ehlo:?}");
    raw.say("AUTH LOGIN\r\n").await;
    assert_eq!(raw.line().await, "334 VXNlcm5hbWU6");
    raw.say("dQ==\r\n").await;
    assert_eq!(raw.line().await, "334 UGFzc3dvcmQ6");
    raw.say("cA==\r\n").await;
    assert_eq!(raw.line().await, "235 ok");
    // A wrong password gets 535 on a second session.
    let (mut other, _) = Raw::greeted(sink.port()).await;
    other.say("AUTH LOGIN dQ==\r\n").await;
    assert_eq!(other.line().await, "334 UGFzc3dvcmQ6");
    other.say("eA==\r\n").await;
    assert_eq!(other.line().await, "535 bad credentials");
}

#[tokio::test]
async fn k6_set_auth_turns_the_advert_on() {
    let sink = SmtpSink::start(SinkOptions::default()).await.expect("sink");
    let (_, before) = Raw::greeted(sink.port()).await;
    assert!(!before.iter().any(|line| line.contains("AUTH")), "{before:?}");
    sink.set_auth("u", "p");
    let (_, after) = Raw::greeted(sink.port()).await;
    assert!(after.iter().any(|line| line.contains("AUTH PLAIN LOGIN")), "{after:?}");
}

/// The knobs of fix round 1: `data_reply` answers the `DATA` command itself, `stall_quit` never answers `QUIT`.
#[tokio::test]
async fn k_data_reply_and_stall_quit() {
    let options = SinkOptions { data_reply: Some(451), stall_quit: true, ..SinkOptions::default() };
    let sink = SmtpSink::start(options).await.expect("sink");
    let (mut raw, _) = Raw::greeted(sink.port()).await;
    raw.say("MAIL FROM:<a@b.example>\r\n").await;
    assert_eq!(raw.line().await, "250 ok");
    raw.say("RCPT TO:<c@d.example>\r\n").await;
    assert_eq!(raw.line().await, "250 ok");
    raw.say("DATA\r\n").await;
    assert_eq!(raw.line().await, "451 the data reply");
    raw.say("QUIT\r\n").await;
    guarded("the QUIT", sink.quits_reach(1)).await;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    raw.reader.get_mut().shutdown().await.expect("shutdown");
    let mut rest = Vec::new();
    guarded("the end of the session", raw.reader.read_to_end(&mut rest)).await.expect("read");
    assert!(rest.is_empty(), "QUIT got a reply: {rest:?}");
    assert!(sink.messages().is_empty());
}

#[tokio::test]
async fn k7_a_line_over_the_limit_ends_the_session() {
    let sink = SmtpSink::start(SinkOptions::default()).await.expect("sink");
    let (mut raw, _) = Raw::greeted(sink.port()).await;
    raw.say(&format!("NOOP {}\r\n", "a".repeat(5000))).await;
    assert_eq!(raw.line().await, "500 line too long");
    guarded("the session ends", sink.sessions_end(1)).await;
}

#[tokio::test]
async fn k8_a_message_over_the_limit_ends_the_session() {
    let sink = SmtpSink::start(SinkOptions::default()).await.expect("sink");
    let (mut raw, _) = Raw::greeted(sink.port()).await;
    raw.say("MAIL FROM:<a@b.example>\r\n").await;
    assert_eq!(raw.line().await, "250 ok");
    raw.say("RCPT TO:<c@d.example>\r\n").await;
    assert_eq!(raw.line().await, "250 ok");
    raw.say("DATA\r\n").await;
    assert!(raw.line().await.starts_with("354"));
    // Each line is 1000 bytes and CR LF: 4186 lines are the first to pass 4 MiB, and no byte follows them.
    let line = format!("{}\r\n", "a".repeat(1000));
    raw.say(&line.repeat(4186)).await;
    assert_eq!(raw.line().await, "500 message too long");
    guarded("the session ends", sink.sessions_end(1)).await;
    assert!(sink.messages().is_empty());
}
