//! The mail front: implicit TLS and submission (plan 9-3, Task 7: M1-M7; rulings 17 to 21; checklist 8, 9, 16, 17, 30,
//! 35).
//!
//! The mail front runs in the test's process over the `World` of `tests/front.rs` (the `Lifecycle` of
//! `Privileged::Direct` and the fake shards). The listener socket of each fake shard records the preamble of each
//! connection and the bytes after it, writes `LISTEN_GREETING`, and echoes each byte. The TLS of the front is the files
//! mode of `tests/tls.rs` (a wildcard of the base domain), and in M1b the ACME mode with stored certificates (no order).
//! A client is a TLS client on loopback that accepts each certificate.
//!
//! The front runs on its own `TestClock`: its waits are the limits of the front only. A test that checks a limit reads
//! the count of waits of that clock before and after it moves the clock one millisecond before and at the limit (the
//! clock ends a wait in `advance`, so the count is exact after it).
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes.
use std::{
    collections::BTreeSet,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use ferrobase_router::{
    dns::FakeDns,
    hostnames::{HostTable, Hostnames},
    lifecycle::{MoveOutcome, RouteState, Target},
    mail::{MailFront, Route, refuse_line},
    mail_domains::{DomainTable, MailDomains},
    settings::{MailPort, RouterSettings},
    store::{NameCheck, NameState, OrgChange, OrgStatus},
    test_support::LISTEN_GREETING,
    tls::RouterTls,
    tls_store::RouterCertStore,
};
use ferrobase_shard_protocol::{is_dns_name, preamble};
use ferrobase_sync::test_support::TestClock;
use ferrobase_tls::{
    acme_http::Roots,
    store::{CertRow, CertStore as _, NameRow},
};
use futures_util::FutureExt as _;
use rustls::ClientConfig;
use rustls_pki_types::{PrivateKeyDer, ServerName, pem::PemObject as _};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
};
use tokio_rustls::{TlsConnector, client::TlsStream};
use zeroize::Zeroizing;

use crate::{
    front::{World, guarded},
    tls::{AcceptAll, Acme, Files, LEAF_KEY_PEM, NOW_MS, good_chain, self_signed},
};

/// The base domain of `World`.
const BASE: &str = "example.test";

/// `router.mail.mxHostname` of the tests.
const MX: &str = "mx.example.test";

/// The name of org `a`.
const A: &str = "a.example.test";

/// The refusal of an IMAP listener (ruling 20), written here and not taken from the router.
const IMAP_REFUSAL: &[u8] = b"* BYE [UNAVAILABLE] Service not available\r\n";

/// The refusal of each other listener (ruling 20).
const SMTP_REFUSAL: &[u8] = b"421 4.3.2 Service not available\r\n";

/// The limits of rulings 19 to 21 and checklist 30, written here so that a change of the router's value fails.
const HANDSHAKE: Duration = Duration::from_secs(30);
const PLAIN_TIME: Duration = Duration::from_secs(60);
const ORG_WAIT: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_secs(30 * 60);
const DRAIN: Duration = Duration::from_secs(30);
const MS: Duration = Duration::from_millis(1);

/// One entry of `[[router.mail.ports]]` on a port that the system picks.
fn port(kind: &str, listener: &str) -> String {
    format!("[[router.mail.ports]]\nbind = \"127.0.0.1:0\"\nkind = \"{kind}\"\nlistener = \"{listener}\"\n")
}

/// The table `[router.mail]` of the tests, with the more keys `extra`, and its three ports.
fn mail_lines(extra: &str) -> String {
    format!(
        "[router.mail]\nmxHostname = \"{MX}\"\n{extra}{}{}{}",
        port("implicit", "mail.imaps"),
        port("implicit", "mail.submissions"),
        port("submission", "mail.submission")
    )
}

/// One entry of `[[router.mail.ports]]` of the kind `kind` on a port that the system picks (`tests/mail_mx.rs` uses
/// it too).
pub(crate) fn mail_port(kind: &str, listener: &str) -> String {
    port(kind, listener)
}

/// The mail front of a test over `World`, on loopback ports, with its own clock.
struct Mail {
    world: World,
    settings: Arc<RouterSettings>,
    clock: TestClock,
    front: MailFront,
    ports: Vec<(MailPort, SocketAddr)>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    _tls: Arc<RouterTls>,
    _files: Option<Files>,
    _acme: Option<Acme>,
}

impl Drop for Mail {
    fn drop(&mut self) {
        self.front.stop();
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Mail {
    /// The front in files mode, with the more keys `extra` of `[router.mail]`.
    async fn files(extra: &str) -> Mail {
        let world = World::start().await;
        let files = Files::new();
        files.write(&good_chain(1), LEAF_KEY_PEM);
        let settings = Arc::new(world.settings_with(&format!("{}{}", files.lines(), mail_lines(extra)), "").unwrap());
        let tls = RouterTls::start(&settings, &world.store, Arc::new(TestClock::at(NOW_MS)), &Roots::System).await.unwrap();
        let tls = Arc::new(tls.expect("TLS is on"));
        Mail::serve(world, settings, tls, HostTable::default(), DomainTable::default(), Some(files), None).await
    }

    /// Serves each mail port of `settings` with a new front.
    async fn serve(
        world: World,
        settings: Arc<RouterSettings>,
        tls: Arc<RouterTls>,
        hosts: HostTable,
        domains: DomainTable,
        files: Option<Files>,
        acme: Option<Acme>,
    ) -> Mail {
        let clock = TestClock::at(NOW_MS);
        let front =
            MailFront::new(Arc::clone(&settings), world.lifecycle.clone(), Arc::new(clock.clone()), &tls, hosts, domains, None).unwrap();
        let (mut ports, mut tasks) = (Vec::new(), Vec::new());
        for entry in settings.mail.ports.clone() {
            let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = tcp.local_addr().unwrap();
            let (serving, served) = (front.clone(), entry.clone());
            tasks.push(ferrobase_spawn::spawn(async move { serving.serve(served, tcp).await }));
            ports.push((entry, address));
        }
        Mail { world, settings, clock, front, ports, tasks, _tls: tls, _files: files, _acme: acme }
    }

    /// The port entry of the listener `listener`.
    fn port(&self, listener: &str) -> MailPort {
        self.ports.iter().find(|(entry, _)| entry.listener == listener).map(|(entry, _)| entry.clone()).unwrap()
    }

    /// The address of the port of the listener `listener`.
    fn address(&self, listener: &str) -> SocketAddr {
        self.ports.iter().find(|(entry, _)| entry.listener == listener).map(|(_, address)| *address).unwrap()
    }

    /// A TLS connection to the implicit port of `listener` with the server name `sni`, and the address of the client.
    /// `None` when the handshake fails.
    async fn implicit(&self, listener: &str, sni: Option<&str>) -> Option<(TlsStream<TcpStream>, SocketAddr)> {
        let tcp = TcpStream::connect(self.address(listener)).await.unwrap();
        let client = tcp.local_addr().unwrap();
        Some((tls(tcp, sni).await?, client))
    }

    /// The plain dialog of the submission port up to `STARTTLS`, then a TLS handshake with `sni`.
    async fn starttls(&self, sni: Option<&str>) -> Option<(TlsStream<TcpStream>, SocketAddr)> {
        let mut tcp = TcpStream::connect(self.address("mail.submission")).await.unwrap();
        let client = tcp.local_addr().unwrap();
        assert_eq!(read_line(&mut tcp).await, format!("220 {MX} ESMTP\r\n"));
        assert_eq!(say(&mut tcp, "STARTTLS\r\n").await, "220 2.0.0 Ready\r\n");
        Some((tls(tcp, sni).await?, client))
    }

    /// The count of waits on the clock of the front.
    fn waits(&self) -> usize {
        self.clock.waits()
    }
}

/// The client config: no ALPN, each certificate accepted.
fn client_config() -> Arc<ClientConfig> {
    let config = ClientConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAll))
        .with_no_client_auth();
    Arc::new(config)
}

/// The server name of a hello: `sni`, or none (an address).
fn server_name(sni: Option<&str>) -> ServerName<'static> {
    match sni {
        Some(name) => ServerName::try_from(name.to_owned()).expect("a name"),
        None => ServerName::IpAddress(Ipv4Addr::LOCALHOST.into()),
    }
}

/// A TLS handshake on `io` with the server name `sni`; `None` when it fails.
pub(crate) async fn tls<I: AsyncRead + AsyncWrite + Unpin>(io: I, sni: Option<&str>) -> Option<TlsStream<I>> {
    guarded(TlsConnector::from(client_config()).connect(server_name(sni), io)).await.ok()
}

/// Reads exactly `n` bytes.
async fn read_n(stream: &mut (impl AsyncRead + Unpin), n: usize) -> Vec<u8> {
    let mut bytes = vec![0_u8; n];
    guarded(stream.read_exact(&mut bytes)).await.expect("the bytes came");
    bytes
}

/// Reads to the end of the stream: the bytes that came before the close.
async fn rest(stream: &mut (impl AsyncRead + Unpin)) -> Vec<u8> {
    let mut bytes = Vec::new();
    // A connection that the server cut ends with an error: the bytes so far are the rest.
    let _ = guarded(stream.read_to_end(&mut bytes)).await;
    bytes
}

/// Reads one line, to its CRLF (or the bytes before the end).
async fn read_line(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    while !line.ends_with(b"\r\n") {
        if guarded(stream.read(&mut byte)).await.unwrap_or(0) == 0 {
            break;
        }
        line.push(byte[0]);
    }
    String::from_utf8(line).unwrap()
}

/// Writes `line` and reads one answer line.
async fn say(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), line: &str) -> String {
    stream.write_all(line.as_bytes()).await.unwrap();
    read_line(stream).await
}

/// Writes `bytes`, and reads them back from the echo of the fake listener.
async fn echo(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), bytes: &[u8]) {
    stream.write_all(bytes).await.unwrap();
    stream.flush().await.unwrap();
    assert_eq!(read_n(stream, bytes.len()).await, bytes, "the echo of the shard");
}

/// A socket address of the text `text`.
fn peer(text: &str) -> SocketAddr {
    text.parse().unwrap()
}

// ---------------------------------------------------------------------------------------------------------------------

/// M1 (rulings 17 and 18, checklist 9): the server name `a.<base>` on a port `implicit` routes to org `a`: the shard
/// reads exactly the preamble of the router (the org, the listener of the port, the client address and the server
/// name), then the client's bytes; the bytes of the shard reach the client.
#[tokio::test]
async fn m1_implicit_routes_by_sni() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    for (index, listener) in ["mail.imaps", "mail.submissions"].into_iter().enumerate() {
        let (mut stream, client) = mail.implicit(listener, Some(A)).await.expect("a handshake");
        assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING, "{listener}: the bytes of the shard");
        echo(&mut stream, b"a1 NOOP\r\n").await;
        let shard = mail.world.shard(0).await;
        let conns = shard.fake.listen_connections();
        assert_eq!(conns.len(), index + 1);
        assert_eq!(conns[index].preamble, preamble("a", listener, client, Some(A)), "{listener}");
        assert_eq!(conns[index].bytes, b"a1 NOOP\r\n", "{listener}");
    }
    // A client may send the server name with a trailing dot (rustls trims it, so the route shows the case). The
    // preamble carries the name that routed, which the real shard takes; the raw name it refuses.
    let route = Route::new(&mail.settings, HostTable::default(), DomainTable::default());
    for raw in ["a.example.test.", "A.Example.Test."] {
        let routed = route.org_of(Some(raw)).unwrap_or_else(|| panic!("{raw} routes"));
        assert_eq!((routed.slug.as_str(), routed.server_name.as_str()), ("a", A), "{raw}");
        assert!(is_dns_name(&routed.server_name), "{raw}: the shard takes the name of the preamble");
    }
    assert!(!is_dns_name("a.example.test."), "the shard refuses a trailing dot");
}

/// The front in ACME mode over stored certificates (no order): org `a` with the verified custom name `shop.example`,
/// the verified mail domain `corp.example` and the pending mail domain `pend.example`; the hidden org `h`; the
/// suspended org `s` with the verified mail domain `susp.example`. A certificate is stored for each of their names.
async fn acme_mail() -> (Mail, MailDomains) {
    let world = World::start().await;
    world.ready("a", 1).await;
    world.ready("h", 2).await;
    world.ready("s", 3).await;
    world.store.change_org("h", OrgChange::Hidden(true), "hidden", NOW_MS, None).await.unwrap();
    world.store.set_status("s", OrgStatus::Suspended).await.unwrap();
    let id = |slug: &'static str| {
        let store = world.store.clone();
        async move { store.org_by_slug(slug).await.unwrap().unwrap().id }
    };
    let (a, s) = (id("a").await, id("s").await);
    let verified = NameCheck { state: NameState::Verified, at: NOW_MS, fails: 0 };
    world.store.add_hostname(&a, "shop.example", NOW_MS, 5).await.unwrap();
    world.store.set_hostname_state("shop.example", &a, verified).await.unwrap();
    for (org, domain, proved) in [(&a, "corp.example", true), (&a, "pend.example", false), (&s, "susp.example", true)] {
        world.store.add_mail_domain(org, domain, NOW_MS, 50).await.unwrap();
        if proved {
            world.store.set_mail_domain_state(domain, org, verified).await.unwrap();
        }
    }
    let tls_clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&tls_clock).await;
    let settings = Arc::new(world.settings_with(&format!("{}{}", acme.lines(""), mail_lines("")), "").unwrap());
    let certs = RouterCertStore::new(world.store.clone());
    let key = PrivateKeyDer::from_pem_slice(LEAF_KEY_PEM.as_bytes()).unwrap().secret_der().to_vec();
    let names = [
        BASE,
        "www.example.test",
        MX,
        A,
        "h.example.test",
        "s.example.test",
        "shop.example",
        "mail.corp.example",
        "mail.pend.example",
        "mail.susp.example",
    ];
    for (serial, name) in (1_u64..).zip(names) {
        let row = CertRow {
            name: name.to_owned(),
            directory: acme.server.directory_url(),
            chain_pem: self_signed(&[name], serial, LEAF_KEY_PEM),
            key_der: Zeroizing::new(key.clone()),
            not_after_ms: NOW_MS + 89 * 86_400_000,
        };
        certs.save(&row).unwrap();
        if name != BASE && name != "www.example.test" {
            certs.add_name(&NameRow { name: name.to_owned(), package: "router".to_owned(), added_at_ms: NOW_MS }).unwrap();
        }
    }
    let tls = RouterTls::start(&settings, &world.store, Arc::new(tls_clock.clone()), &acme.roots).await.unwrap();
    let tls = Arc::new(tls.expect("TLS is on"));
    let timer = Arc::new(tls_clock);
    let dns = Arc::new(FakeDns::new());
    let hostnames = Hostnames::start(
        world.store.clone(),
        Arc::clone(&settings),
        dns,
        Arc::clone(&timer) as Arc<dyn ferrobase_sync::time::Timer>,
        world.lifecycle.clone(),
        Some(Arc::clone(&tls)),
    )
    .await
    .unwrap();
    let domains = MailDomains::start(
        world.store.clone(),
        Arc::clone(&settings),
        timer,
        world.lifecycle.clone(),
        Some(Arc::clone(&tls)),
        hostnames.clone(),
    )
    .await
    .unwrap();
    let (hosts, table) = (hostnames.table(), domains.table());
    (Mail::serve(world, settings, tls, hosts, table, None, Some(acme)).await, domains)
}

/// M1b (ruling 18, checklist 8): a verified custom host name and `mail.<verified domain>` route to their org (the
/// tables of the host names and of the mail domains); `a.<base>` too. A hidden org's name and a pending domain's mail
/// host have no certificate: the handshake fails. A suspended org resolves in `MailDomains::org_of`, and the front
/// refuses it with the one line.
#[tokio::test]
async fn m1b_custom_name_and_mail_host() {
    let (mail, domains) = acme_mail().await;
    for (index, sni) in ["shop.example", "mail.corp.example", A].into_iter().enumerate() {
        let (mut stream, client) = mail.implicit("mail.imaps", Some(sni)).await.expect("a handshake");
        assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING, "{sni}");
        let shard = mail.world.shard(0).await;
        assert_eq!(shard.fake.listen_connections()[index].preamble, preamble("a", "mail.imaps", client, Some(sni)), "{sni}");
    }
    for sni in ["h.example.test", "mail.pend.example", "evil.example"] {
        assert!(mail.implicit("mail.imaps", Some(sni)).await.is_none(), "{sni}: no certificate");
    }
    assert_eq!(domains.org_of("susp.example").as_deref(), Some("s"), "a suspended org resolves in the table");
    for sni in ["mail.susp.example", "s.example.test"] {
        let (mut stream, _) = mail.implicit("mail.imaps", Some(sni)).await.expect("a suspended org has its certificate");
        assert_eq!(read_n(&mut stream, IMAP_REFUSAL.len()).await, IMAP_REFUSAL, "{sni}");
        assert_eq!(rest(&mut stream).await, b"", "{sni}: only the one line");
    }
    assert_eq!(mail.world.shard(0).await.fake.listen_connections().len(), 3, "no refused connection reached the shard");
}

/// M2 (rulings 18 and 20, checklist 12 and 35): no server name, the apex, `www`, `mxHostname`, a reserved slug, an
/// `archived-` slug, an unknown slug, a suspended org, a hidden org, an archived org and a purging org: the handshake
/// ends (the wildcard of the files) and each gets the same bytes, the IMAP line on `imaps` and the SMTP line on
/// `submissions` and `submission`. A foreign name with no certificate fails the handshake. The twin `a.<base>` reaches
/// the shard; no other connection does.
#[tokio::test]
async fn m2_no_org_names_refuse() {
    assert_eq!(refuse_line("mail.imaps"), IMAP_REFUSAL);
    assert_eq!(refuse_line("mail.imap"), IMAP_REFUSAL);
    for listener in ["mail.submissions", "mail.submission", "mail.smtp", "other.pop3s"] {
        assert_eq!(refuse_line(listener), SMTP_REFUSAL, "{listener}");
    }
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    mail.world.ready("s", 2).await;
    mail.world.store.set_status("s", OrgStatus::Suspended).await.unwrap();
    mail.world.ready("h", 3).await;
    mail.world.store.change_org("h", OrgChange::Hidden(true), "hidden", NOW_MS, None).await.unwrap();
    mail.world.ready("arc", 4).await;
    mail.world.store.set_status("arc", OrgStatus::Archived).await.unwrap();
    mail.world.ready("pur", 5).await;
    mail.world.store.set_status("pur", OrgStatus::Purging).await.unwrap();
    let names = [
        None,
        Some(BASE),
        Some("www.example.test"),
        Some(MX),
        Some("admin.example.test"),
        Some("archived-a.example.test"),
        Some("zz.example.test"),
        Some("s.example.test"),
        Some("h.example.test"),
        Some("arc.example.test"),
        Some("pur.example.test"),
    ];
    // From here, the lines of the refused connections only (the setup above names the orgs).
    let capture = ferrobase_testlog::Capturing::start();
    for (listener, refusal) in [("mail.imaps", IMAP_REFUSAL), ("mail.submissions", SMTP_REFUSAL)] {
        for sni in names {
            let (mut stream, _) = mail.implicit(listener, sni).await.expect("a handshake");
            assert_eq!(read_n(&mut stream, refusal.len()).await, refusal, "{listener} {sni:?}");
            assert_eq!(rest(&mut stream).await, b"", "{listener} {sni:?}: only the one line");
        }
    }
    for sni in names {
        let (mut stream, _) = mail.starttls(sni).await.expect("a handshake after STARTTLS");
        assert_eq!(read_n(&mut stream, SMTP_REFUSAL.len()).await, SMTP_REFUSAL, "submission {sni:?}");
        assert_eq!(rest(&mut stream).await, b"", "submission {sni:?}: only the one line");
    }
    // A refused connection of the suspended or the hidden org writes no line that names the org (the web front's 404
    // writes none either). The mutation that logs the slug in the refusal makes this red (Task 7 report).
    let naming: BTreeSet<String> = capture
        .all()
        .into_iter()
        .filter(|event| {
            let text = format!("{} {:?}", event.message, event.fields);
            event.fields.values().any(|value| ["s", "h", "arc", "pur"].contains(&value.as_str()))
                || ["s.example.test", "h.example.test", "arc.example.test", "pur.example.test"].iter().any(|name| text.contains(name))
        })
        .map(|event| event.message)
        .collect();
    assert_eq!(naming, BTreeSet::new(), "no line names a refused org");
    assert!(mail.implicit("mail.imaps", Some("evil.example")).await.is_none(), "a foreign name has no certificate");
    let (mut stream, client) = mail.implicit("mail.imaps", Some(A)).await.expect("the twin");
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);
    let conns = mail.world.shard(0).await.fake.listen_connections();
    assert_eq!(conns.len(), 1, "no refused connection reached the shard");
    assert_eq!(conns[0].preamble, preamble("a", "mail.imaps", client, Some(A)));
}

/// M3 (checklist 9): a client that sends a preamble of org `b` as its first line: the shard reads the preamble of the
/// router for org `a` first, and the client's line as data.
#[tokio::test]
async fn m3_one_preamble_before_client_bytes() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    mail.world.ready("b", 2).await;
    let (mut stream, client) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    let forged = b"FERROBASE-ORG b mail.imaps 192.0.2.1:25 b.example.test\r\n";
    stream.write_all(forged).await.unwrap();
    stream.flush().await.unwrap();
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);
    assert_eq!(read_n(&mut stream, forged.len()).await, forged);
    let conns = mail.world.shard(0).await.fake.listen_connections();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].preamble, preamble("a", "mail.imaps", client, Some(A)));
    assert_eq!(conns[0].bytes, forged);
}

/// M4 (ruling 19, checklist 9 and 17): the dialog of `submission` before `STARTTLS`: the greeting, `EHLO` with
/// `STARTTLS` only, `530` for `AUTH` and `MAIL`, `250` for `NOOP` and `RSET`; `STARTTLS` gives `220`, then the
/// handshake, then the preamble of the listener `mail.submission` with the server name. The shard gets no byte of the
/// plain dialog. `QUIT` gives `221` and the close.
#[tokio::test]
async fn m4_submission_dialog() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    let mut tcp = TcpStream::connect(mail.address("mail.submission")).await.unwrap();
    let client = tcp.local_addr().unwrap();
    assert_eq!(read_line(&mut tcp).await, format!("220 {MX} ESMTP\r\n"));
    assert_eq!(say(&mut tcp, "EHLO c.test\r\n").await, format!("250-{MX}\r\n"));
    assert_eq!(read_line(&mut tcp).await, "250 STARTTLS\r\n");
    assert_eq!(say(&mut tcp, "HELO c.test\r\n").await, format!("250 {MX}\r\n"));
    let must = "530 5.7.0 Must issue a STARTTLS command first\r\n";
    assert_eq!(say(&mut tcp, "AUTH PLAIN AGFiAGM=\r\n").await, must);
    assert_eq!(say(&mut tcp, "MAIL FROM:<a@c.test>\r\n").await, must);
    assert_eq!(say(&mut tcp, "ehlo lower.test\r\n").await, format!("250-{MX}\r\n"));
    assert_eq!(read_line(&mut tcp).await, "250 STARTTLS\r\n");
    assert_eq!(say(&mut tcp, "NOOP\r\n").await, "250 2.0.0 OK\r\n");
    assert_eq!(say(&mut tcp, "RSET\r\n").await, "250 2.0.0 OK\r\n");
    assert_eq!(say(&mut tcp, "STARTTLS\r\n").await, "220 2.0.0 Ready\r\n");
    let mut stream = tls(tcp, Some(A)).await.expect("a handshake after STARTTLS");
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);
    echo(&mut stream, b"EHLO c.test\r\n").await;
    let conns = mail.world.shard(0).await.fake.listen_connections();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].preamble, preamble("a", "mail.submission", client, Some(A)));
    assert_eq!(conns[0].bytes, b"EHLO c.test\r\n", "no byte of the plain dialog");

    let mut quit = TcpStream::connect(mail.address("mail.submission")).await.unwrap();
    assert_eq!(read_line(&mut quit).await, format!("220 {MX} ESMTP\r\n"));
    assert_eq!(say(&mut quit, "QUIT\r\n").await, "221 2.0.0 Bye\r\n");
    assert_eq!(rest(&mut quit).await, b"");
}

/// M4b (ruling 19, checklist 17): at most 10 commands of at most 512 bytes before `STARTTLS`: the 11th command and a
/// line of 513 bytes give `421` and the close; the twins (`STARTTLS` as the 10th command, a line of 512 bytes) pass. A
/// command after `STARTTLS` in the same write is no plain byte for the shard: the handshake reads it and fails.
#[tokio::test]
async fn m4b_submission_limits() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    let mut twin = TcpStream::connect(mail.address("mail.submission")).await.unwrap();
    read_line(&mut twin).await;
    for _ in 0..9 {
        assert_eq!(say(&mut twin, "NOOP\r\n").await, "250 2.0.0 OK\r\n");
    }
    assert_eq!(say(&mut twin, "STARTTLS\r\n").await, "220 2.0.0 Ready\r\n", "STARTTLS as the 10th command");
    let mut stream = tls(twin, Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);

    let mut many = TcpStream::connect(mail.address("mail.submission")).await.unwrap();
    read_line(&mut many).await;
    for _ in 0..10 {
        assert_eq!(say(&mut many, "NOOP\r\n").await, "250 2.0.0 OK\r\n");
    }
    let answer = say(&mut many, "NOOP\r\n").await;
    assert!(answer.starts_with("421 "), "the 11th command: {answer:?}");
    assert_eq!(rest(&mut many).await, b"");

    let line = |bytes: usize| format!("NOOP {}\r\n", "x".repeat(bytes - "NOOP \r\n".len()));
    let mut long = TcpStream::connect(mail.address("mail.submission")).await.unwrap();
    read_line(&mut long).await;
    assert_eq!(say(&mut long, &line(512)).await, "250 2.0.0 OK\r\n", "a line of 512 bytes");
    let answer = say(&mut long, &line(513)).await;
    assert!(answer.starts_with("421 "), "a line of 513 bytes: {answer:?}");
    assert_eq!(rest(&mut long).await, b"");

    let mut injected = TcpStream::connect(mail.address("mail.submission")).await.unwrap();
    read_line(&mut injected).await;
    assert_eq!(say(&mut injected, "STARTTLS\r\nMAIL FROM:<x@c.test>\r\n").await, "220 2.0.0 Ready\r\n");
    assert!(tls(injected, Some(A)).await.is_none(), "the plain command after STARTTLS goes to the handshake, which fails");
    assert_eq!(mail.world.shard(0).await.fake.listen_connections().len(), 1, "no plain byte reached the shard");
}

/// M4c (ruling 19, checklist 17): 60 s before `STARTTLS` on the clock of the front give `421` and the close.
#[tokio::test]
async fn m4c_submission_time() {
    let mail = Mail::files("").await;
    let mut tcp = TcpStream::connect(mail.address("mail.submission")).await.unwrap();
    assert_eq!(read_line(&mut tcp).await, format!("220 {MX} ESMTP\r\n"));
    assert_eq!(mail.waits(), 1, "the dialog before STARTTLS has its time limit");
    mail.clock.advance(PLAIN_TIME - MS);
    assert_eq!(mail.waits(), 1, "not before 60 s");
    mail.clock.advance(MS);
    assert_eq!(mail.waits(), 0, "at 60 s");
    let answer = read_line(&mut tcp).await;
    assert!(answer.starts_with("421 "), "{answer:?}");
    assert_eq!(rest(&mut tcp).await, b"");
}

/// M5 (ruling 21, checklist 16): a handshake has 30 s on the clock of the front.
#[tokio::test]
async fn m5_handshake_time() {
    let mail = Mail::files("").await;
    let mut tcp = TcpStream::connect(mail.address("mail.imaps")).await.unwrap();
    let mut client = rustls::ClientConnection::new(client_config(), server_name(Some(A))).unwrap();
    let mut hello = Vec::new();
    client.write_tls(&mut hello).unwrap();
    tcp.write_all(&hello).await.unwrap();
    let mut first = [0_u8; 1];
    assert_eq!(guarded(tcp.read(&mut first)).await.unwrap(), 1, "the server answered the hello and waits for the client");
    assert_eq!(mail.waits(), 1, "the handshake has its time limit");
    mail.clock.advance(HANDSHAKE - MS);
    assert_eq!(mail.waits(), 1, "not before 30 s");
    mail.clock.advance(MS);
    assert_eq!(mail.waits(), 0, "at 30 s");
    rest(&mut tcp).await;
}

/// M5b (ruling 21, checklist 16): before an org is known, one address has 20 connections; the 21st is closed with no
/// byte. An IPv6 /64 counts as one address; another /64 and another IPv4 address pass.
#[tokio::test]
async fn m5b_caps_per_address() {
    let mail = Mail::files("").await;
    let imaps = mail.port("mail.imaps");
    let mut kept = Vec::new();
    for (group, other) in [("2001:db8:0:1:", "[2001:db8:0:2::1]:1000"), ("v4", "192.0.2.8:1000")] {
        for i in 1..=20 {
            let address = if group == "v4" { format!("192.0.2.7:{i}") } else { format!("[{group}:{i:x}]:1000") };
            let (client, server) = tokio::io::duplex(4096);
            let admitted = mail.front.admit(server, peer(&address), &imaps).unwrap_or_else(|| panic!("{address} has a place"));
            kept.push((client, admitted));
        }
        let last = if group == "v4" { "192.0.2.7:21".to_owned() } else { format!("[{group}ffff::21]:1000") };
        let (mut refused, server) = tokio::io::duplex(4096);
        assert!(mail.front.admit(server, peer(&last), &imaps).is_none(), "{last}: the 21st of its address");
        assert_eq!(guarded(refused.read(&mut [0_u8; 1])).await.unwrap(), 0, "{last}: closed with no byte");
        let (client, server) = tokio::io::duplex(4096);
        let twin = mail.front.admit(server, peer(other), &imaps).unwrap_or_else(|| panic!("{other}: another address passes"));
        kept.push((client, twin));
    }
}

/// M5c (ruling 21): a connection whose org is known frees its place of the address (`maxPerAddress`), and keeps its
/// place of `maxConnections`.
#[tokio::test]
async fn m5c_caps_before_and_after_the_route() {
    let mail = Mail::files("maxConnections = 3\nmaxPerAddress = 1\n").await;
    mail.world.ready("a", 1).await;
    let imaps = mail.port("mail.imaps");
    let (client, server) = tokio::io::duplex(64 * 1024);
    let routed = mail.front.admit(server, peer("127.0.0.1:1"), &imaps).expect("a place");
    let task = ferrobase_spawn::spawn(routed);
    let mut stream = tls(client, Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);
    let (_second_client, server) = tokio::io::duplex(4096);
    let second = mail.front.admit(server, peer("127.0.0.1:2"), &imaps).expect("the routed connection freed its place of the address");
    let (_third, server) = tokio::io::duplex(4096);
    assert!(mail.front.admit(server, peer("127.0.0.1:3"), &imaps).is_none(), "one connection of the address before its org is known");
    let (_fourth_client, server) = tokio::io::duplex(4096);
    let _fourth = mail.front.admit(server, peer("[::1]:4"), &imaps).expect("another address, the third place");
    let (_fifth, server) = tokio::io::duplex(4096);
    assert!(mail.front.admit(server, peer("192.0.2.1:5"), &imaps).is_none(), "maxConnections: three are open");
    drop(second);
    let (_sixth, server) = tokio::io::duplex(4096);
    assert!(mail.front.admit(server, peer("192.0.2.1:6"), &imaps).is_some(), "the place came back");
    task.abort();
}

/// M6 (rulings 20 and 25): an org that opens is waited for up to 30 s on the clock of the front, then the connection
/// gets the refusal; an open that ends in time proceeds to the shard.
#[tokio::test]
async fn m6_moving_waits() {
    let mail = Mail::files("").await;
    let gate = Arc::new(Semaphore::new(0));
    *mail.world.open_gate.lock().unwrap() = Some(Arc::clone(&gate));
    mail.world.ready("a", 1).await;
    let (mut first, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    // The shard starts while the connection waits: a refusal before it is a connection that did not wait.
    let mut early = [0_u8; 1];
    let shard = tokio::select! {
        shard = mail.world.shard(0) => shard,
        read = guarded(first.read(&mut early)) => panic!("the connection did not wait for the open: {read:?} {early:?}"),
    };
    guarded(shard.fake.opens_came(1)).await;
    assert_eq!(mail.waits(), 1, "the connection waits for the open");
    mail.clock.advance(ORG_WAIT - MS);
    assert_eq!(mail.waits(), 1, "not before 30 s");
    mail.clock.advance(MS);
    assert_eq!(mail.waits(), 0, "at 30 s");
    assert_eq!(read_n(&mut first, IMAP_REFUSAL.len()).await, IMAP_REFUSAL);
    assert_eq!(rest(&mut first).await, b"");

    let (mut second, client) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    guarded(mail.world.lifecycle.waiting("a", 1)).await;
    assert_eq!(mail.waits(), 1, "the second connection waits");
    gate.add_permits(1);
    assert_eq!(read_n(&mut second, LISTEN_GREETING.len()).await, LISTEN_GREETING, "the open ended in time");
    let conns = shard.fake.listen_connections();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].preamble, preamble("a", "mail.imaps", client, Some(A)));
}

/// M6 (rulings 20 and 25; plan 9-3, Task 9a): a connection to an org that moves (the route `Moving`) waits up to 30 s on
/// the clock of the front, then gets the refusal; a connection that waits while the move ends reaches the target shard.
#[tokio::test]
async fn m6_a_moving_org_waits() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    drop(guarded(mail.world.lifecycle.get("a")).await.unwrap());
    let source = mail.world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    *mail.world.open_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let mut moving = {
        let lifecycle = mail.world.lifecycle.clone();
        ferrobase_spawn::spawn(async move { lifecycle.move_org("a", Target::Placement).await })
    };
    let target = tokio::select! {
        biased;
        shard = mail.world.shard(1) => shard,
        done = &mut moving => panic!("the move ended before its target started: {done:?}"),
    };
    guarded(target.fake.opens_came(1)).await;
    assert!(matches!(mail.world.lifecycle.route_state("a"), RouteState::Moving));
    let (mut first, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    guarded(mail.world.lifecycle.waiting("a", 1)).await;
    assert_eq!(mail.waits(), 1, "the connection waits for the move");
    mail.clock.advance(ORG_WAIT - MS);
    assert_eq!(mail.waits(), 1, "not before 30 s");
    mail.clock.advance(MS);
    assert_eq!(mail.waits(), 0, "at 30 s");
    assert_eq!(read_n(&mut first, IMAP_REFUSAL.len()).await, IMAP_REFUSAL);
    assert_eq!(rest(&mut first).await, b"");

    let (mut second, client) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    guarded(mail.world.lifecycle.waiting("a", 1)).await;
    gate.add_permits(1);
    assert_eq!(guarded(moving).await.unwrap(), Ok(MoveOutcome::Done));
    assert_eq!(read_n(&mut second, LISTEN_GREETING.len()).await, LISTEN_GREETING, "the connection reaches the target");
    let conns = target.fake.listen_connections();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].preamble, preamble("a", "mail.imaps", client, Some(A)));
    assert_eq!(source.fake.listen_connections(), Vec::new(), "no connection reached the source");
}

/// M7 (checklist 30): the end of the client ends the shard side, and the end of the shard side ends the client.
#[tokio::test]
async fn m7_splice_ends_both() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    let (mut stream, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);
    drop(stream);
    let shard = mail.world.shard(0).await;
    guarded(shard.fake.listen_ended_came(1)).await;

    let (mut stream, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);
    echo(&mut stream, b"a2 bye\r\n").await;
    assert_eq!(rest(&mut stream).await, b"", "the shard ended its side");
    guarded(shard.fake.listen_ended_came(2)).await;
}

/// M7b (ruling 21): a spliced connection that moves no byte for 30 minutes on the clock of the front ends both sides;
/// each byte starts the 30 minutes again.
#[tokio::test]
async fn m7b_idle_limit() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    let (mut stream, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);
    echo(&mut stream, b"x\r\n").await;
    assert_eq!(mail.waits(), 1, "a spliced connection has its idle limit");
    mail.clock.advance(Duration::from_secs(20 * 60));
    assert_eq!(mail.waits(), 1);
    echo(&mut stream, b"y\r\n").await;
    mail.clock.advance(Duration::from_secs(20 * 60));
    assert_eq!(mail.waits(), 1, "a byte started the 30 minutes again");
    mail.clock.advance(IDLE - Duration::from_secs(20 * 60) - MS);
    assert_eq!(mail.waits(), 1, "not before 30 minutes with no byte");
    mail.clock.advance(MS);
    assert_eq!(mail.waits(), 0, "at 30 minutes with no byte");
    assert_eq!(rest(&mut stream).await, b"");
    guarded(mail.world.shard(0).await.fake.listen_ended_came(1)).await;
}

/// M7c (checklist 30): the stop of the router drains the spliced connections for 30 s on the clock of the front, then
/// closes both sides; a connection that ends in the drain ends it early. A drain with no connection ends at once.
#[tokio::test]
async fn m7c_stop_drains_then_closes() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    let (mut stream, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);
    echo(&mut stream, b"x\r\n").await;
    mail.front.stop();
    let mut drain = Box::pin(mail.front.drain(DRAIN));
    assert!((&mut drain).now_or_never().is_none(), "the drain waits for the spliced connection");
    assert_eq!(mail.waits(), 2, "the idle limit and the grace of the drain");
    mail.clock.advance(DRAIN - MS);
    assert_eq!(mail.waits(), 2, "not before 30 s");
    echo(&mut stream, b"y\r\n").await;
    mail.clock.advance(MS);
    let drained = guarded(drain).await;
    assert_eq!((drained.waited, drained.cut), (1, 1));
    assert_eq!(rest(&mut stream).await, b"", "the stop closed the client side");
    guarded(mail.world.shard(0).await.fake.listen_ended_came(1)).await;

    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    let (mut stream, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut stream, LISTEN_GREETING.len()).await, LISTEN_GREETING);
    mail.front.stop();
    let mut drain = Box::pin(mail.front.drain(DRAIN));
    assert!((&mut drain).now_or_never().is_none());
    drop(stream);
    let drained = guarded(drain).await;
    assert_eq!((drained.waited, drained.cut), (1, 0), "the connection ended in the drain");
    let drained = guarded(mail.front.drain(DRAIN)).await;
    assert_eq!((drained.waited, drained.cut), (0, 0), "no connection: the drain ends at once");
}

/// M8 (ruling 20, checklist 35): the listener socket of the shard cannot be reached: the client gets the one refusal
/// line, and the front writes one warn line that names no org. The twin, before the socket goes, reaches the shard.
#[tokio::test]
async fn m8_an_unreachable_listener_socket_refuses() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    let (mut twin, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut twin, LISTEN_GREETING.len()).await, LISTEN_GREETING, "the twin reaches the shard");
    let shard = mail.world.shard(0).await;
    std::fs::remove_file(&shard.handle.listen).unwrap();
    let capture = ferrobase_testlog::Capturing::start();
    let (mut stream, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut stream, IMAP_REFUSAL.len()).await, IMAP_REFUSAL);
    assert_eq!(rest(&mut stream).await, b"", "only the one line");
    let warned: Vec<_> = capture.all().into_iter().filter(|event| event.level == tracing::Level::WARN).collect();
    let messages: BTreeSet<&str> = warned.iter().map(|event| event.message.as_str()).collect();
    assert_eq!(messages, BTreeSet::from(["the mail front cannot reach the listener socket of a shard"]));
    for event in &warned {
        let text = format!("{} {:?} {:?}", event.message, event.fields, event.spans);
        assert!(!text.contains(A) && !event.fields.values().any(|value| value == "a"), "the line names no org: {text}");
    }
    assert_eq!(shard.fake.listen_connections().len(), 1, "only the twin reached the shard");
}

/// M9 (ruling 20, the Task 7 carry): the org serves no such listener, so its shard closes with no byte: the client gets
/// the one refusal line of the protocol, on an implicit port and after STARTTLS, also when it spoke first.
#[tokio::test]
async fn m9_a_shard_with_no_listener_refuses() {
    let mail = Mail::files("").await;
    mail.world.ready("a", 1).await;
    let (mut twin, _) = mail.implicit("mail.imaps", Some(A)).await.expect("a handshake");
    assert_eq!(read_n(&mut twin, LISTEN_GREETING.len()).await, LISTEN_GREETING, "the twin is served");
    let shard = mail.world.shard(0).await;
    shard.fake.state().no_listeners = ["mail.imaps", "mail.submissions", "mail.submission"].map(str::to_owned).into();
    for (listener, refusal) in [("mail.imaps", IMAP_REFUSAL), ("mail.submissions", SMTP_REFUSAL)] {
        let (mut stream, _) = mail.implicit(listener, Some(A)).await.expect("a handshake");
        assert_eq!(rest(&mut stream).await, refusal, "{listener}");
    }
    let (mut stream, _) = mail.starttls(Some(A)).await.expect("a handshake after STARTTLS");
    stream.write_all(b"EHLO c.test\r\n").await.unwrap();
    stream.flush().await.unwrap();
    assert_eq!(rest(&mut stream).await, SMTP_REFUSAL, "mail.submission");
    assert_eq!(shard.fake.listen_connections().len(), 4, "each connection reached the shard");
}
