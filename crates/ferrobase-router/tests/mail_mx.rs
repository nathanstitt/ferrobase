//! The MX front: store-and-forward by the domain of each recipient (plan 9-3, Task 8: X1-X10; rulings 22 and 23;
//! checklist 8, 18, 26, 28, 36; Review Focus 3; the ruling of the coordinator: a suspended org gets `451` at `RCPT`).
//!
//! The front runs in the test's process over the `World` of `tests/front.rs` (the `Lifecycle` of `Privileged::Direct`
//! and the fake shards). The listener socket of each fake shard runs a small SMTP server for a listener that ends with
//! `.smtp` (`SmtpScript`): it records each byte after the preamble. The table of the mail domains comes from
//! `MailDomains::start` over the rows that each test writes. The TLS of `STARTTLS` is the files mode of `tests/tls.rs`.
//!
//! The front runs on its own `TestClock`: its waits are the limits of the front only. A test that checks a limit waits
//! until one wait is on the clock (`sleeping`), reads the count of waits, and moves the clock one millisecond before
//! and at the limit: a wrong limit fails on the count, not on the hang guard.
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes. The answer lines are written here and not taken from the router, so a change of the router's text fails.
use std::{
    collections::BTreeSet,
    net::SocketAddr,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use ferrobase_router::{
    dns::FakeDns,
    hostnames::Hostnames,
    lifecycle::{MoveOutcome, RouteState, Target},
    mail::{MailFront, Spool},
    mail_domains::MailDomains,
    settings::RouterSettings,
    store::{NameCheck, NameState, OrgChange, OrgStatus},
    test_support::{ListenConn, SmtpScript},
    tls::RouterTls,
};
use ferrobase_shard_protocol::preamble;
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use ferrobase_tls::acme_http::Roots;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
};

use crate::{
    front::{World, guarded},
    mail_front::{mail_port, tls},
    tls::{Files, LEAF_KEY_PEM, NOW_MS, good_chain, leaf_of},
};

/// `router.mail.mxHostname` of the tests.
const MX: &str = "mx.example.test";

/// One MiB.
const MIB: usize = 1024 * 1024;

/// The default `router.mail.maxMessageMb` in bytes (ruling 22).
const MAX_MESSAGE: usize = 25 * MIB;

/// The limits of ruling 22, written here so that a change of the router's value fails.
const COMMAND_TIME: Duration = Duration::from_secs(60);
const RELAY_TIME: Duration = Duration::from_secs(90);
const OPEN_WAIT: Duration = Duration::from_secs(60);
const HANDSHAKE: Duration = Duration::from_secs(30);
const QUIT_TIME: Duration = Duration::from_secs(5);
const DRAIN_TIME: Duration = Duration::from_secs(120);
const MAX_COMMANDS: usize = 10 * (100 + 2) + 100;
const MS: Duration = Duration::from_millis(1);

/// The answers of the router.
const GREETING: &str = "220 mx.example.test ESMTP\r\n";
const EHLO_PLAIN: &str = "250-mx.example.test\r\n250-PIPELINING\r\n250-SIZE 26214400\r\n250-8BITMIME\r\n250-SMTPUTF8\r\n250 STARTTLS\r\n";
const EHLO_TLS: &str = "250-mx.example.test\r\n250-PIPELINING\r\n250-SIZE 26214400\r\n250-8BITMIME\r\n250 SMTPUTF8\r\n";
const OK: &str = "250 2.0.0 OK\r\n";
const MAIL_OK: &str = "250 2.1.0 OK\r\n";
const RCPT_OK: &str = "250 2.1.5 OK\r\n";
const GO_ON: &str = "354 End data with <CR><LF>.<CR><LF>\r\n";
const READY: &str = "220 2.0.0 Ready to start TLS\r\n";
const BYE: &str = "221 2.0.0 Bye\r\n";
const DENIED: &str = "550 5.7.1 Relaying denied\r\n";
const LATER: &str = "451 4.3.0 Temporary failure, try again later\r\n";
const TOO_MANY: &str = "452 4.5.3 Too many recipients\r\n";
const NO_ROOM: &str = "452 4.3.1 Insufficient system storage\r\n";
const TOO_BIG: &str = "552 5.3.4 Message size exceeds fixed limit\r\n";
const BARE: &str = "554 5.6.0 Bare CR or LF not allowed\r\n";

/// The state of a test org.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Active,
    Hidden,
    Suspended,
    Archived,
    Purging,
}

/// A test org: its slug, its state and its mail domains (the name and true when it is verified).
type OrgSpec<'a> = (&'a str, Shape, &'a [(&'a str, bool)]);

/// A stream of a client: plain or TLS.
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// The MX front of a test over `World`, on a loopback port, with its own clock.
struct Mx {
    world: World,
    clock: TestClock,
    front: MailFront,
    spool: Spool,
    address: SocketAddr,
    task: tokio::task::JoinHandle<()>,
    /// `router.mail.maxMessageMb` in bytes: the `SIZE` of `EHLO`.
    size: u64,
    /// The chain of the files mode.
    chain: String,
    _settings: Arc<RouterSettings>,
    _tls: Arc<RouterTls>,
    _files: Files,
    _names: (Hostnames, MailDomains),
}

impl Drop for Mx {
    fn drop(&mut self) {
        self.front.stop();
        self.task.abort();
    }
}

impl Mx {
    /// The front with the more keys `extra` of `[router.mail]`, the orgs `orgs`, and the script `script` of each fake
    /// shard.
    async fn start(extra: &str, orgs: &[OrgSpec<'_>], script: SmtpScript) -> Mx {
        let world = World::start().await;
        *world.smtp.lock().unwrap() = script;
        let verified = NameCheck { state: NameState::Verified, at: NOW_MS, fails: 0 };
        for (index, (slug, shape, domains)) in orgs.iter().enumerate() {
            world.ready(slug, u8::try_from(index + 1).unwrap()).await;
            let id = world.store.org_by_slug(slug).await.unwrap().unwrap().id;
            for (domain, proved) in *domains {
                world.store.add_mail_domain(&id, domain, NOW_MS, 50).await.unwrap();
                if *proved {
                    world.store.set_mail_domain_state(domain, &id, verified).await.unwrap();
                }
            }
            match shape {
                Shape::Active => {}
                Shape::Hidden => world.store.change_org(slug, OrgChange::Hidden(true), "hidden", NOW_MS, None).await.map(|_| ()).unwrap(),
                Shape::Suspended => world.store.set_status(slug, OrgStatus::Suspended).await.unwrap(),
                Shape::Archived => world.store.set_status(slug, OrgStatus::Archived).await.unwrap(),
                Shape::Purging => world.store.set_status(slug, OrgStatus::Purging).await.unwrap(),
            }
        }
        let files = Files::new();
        let chain = good_chain(1);
        files.write(&chain, LEAF_KEY_PEM);
        let mail = format!("[router.mail]\nmxHostname = \"{MX}\"\n{extra}{}", mail_port("mx", "mail.smtp"));
        let settings = Arc::new(world.settings_with(&format!("{}{mail}", files.lines()), "").unwrap());
        let tls = RouterTls::start(&settings, &world.store, Arc::new(TestClock::at(NOW_MS)), &Roots::System).await.unwrap();
        let tls = Arc::new(tls.expect("TLS is on"));
        let names_timer: Arc<dyn Timer> = Arc::new(TestClock::at(NOW_MS));
        let hostnames = Hostnames::start(
            world.store.clone(),
            Arc::clone(&settings),
            Arc::new(FakeDns::new()),
            Arc::clone(&names_timer),
            world.lifecycle.clone(),
            None,
        )
        .await
        .unwrap();
        let domains =
            MailDomains::start(world.store.clone(), Arc::clone(&settings), names_timer, world.lifecycle.clone(), None, hostnames.clone())
                .await
                .unwrap();
        let max = settings.mail.spool_max_mb * 1024 * 1024;
        let (spool, _) = Spool::start(&world.root, max).unwrap();
        let clock = TestClock::at(NOW_MS);
        let front = MailFront::new(
            Arc::clone(&settings),
            world.lifecycle.clone(),
            Arc::new(clock.clone()),
            &tls,
            hostnames.table(),
            domains.table(),
            Some(spool.clone()),
        )
        .unwrap();
        let port = settings.mail.ports[0].clone();
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let serving = front.clone();
        let task = ferrobase_spawn::spawn(async move { serving.serve(port, tcp).await });
        Mx {
            world,
            clock,
            front,
            spool,
            address,
            task,
            size: settings.mail.max_message_mb * 1024 * 1024,
            chain,
            _settings: settings,
            _tls: tls,
            _files: files,
            _names: (hostnames, domains),
        }
    }

    /// The path of the spool directory.
    fn spool_dir(&self) -> PathBuf {
        self.world.root.join("control/spool")
    }

    /// The names in the spool directory.
    fn spool_names(&self) -> BTreeSet<String> {
        std::fs::read_dir(self.spool_dir()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }

    /// The spool is empty, and its sum is 0.
    fn assert_spool_empty(&self, at: &str) {
        assert_eq!(self.spool_names(), BTreeSet::new(), "{at}: no spool file stays");
        assert_eq!(self.spool.used(), 0, "{at}: the sum of the spool");
    }

    /// The time on the clock of the front that is `limit` after now, in ms.
    fn after(&self, limit: Duration) -> i64 {
        use ferrobase_data::Clock as _;
        self.clock.now_ms() + i64::try_from(limit.as_millis()).unwrap()
    }

    /// The count of waits on the clock of the front.
    fn waits(&self) -> usize {
        self.clock.waits()
    }

    /// Each connection of the listener sockets of each shard that started, in the order of the shards.
    async fn conns(&self) -> Vec<ListenConn> {
        let mut all = Vec::new();
        for index in 0..self.world.started() {
            let fake = &self.world.shard(index).await.fake;
            // The answer of the client does not wait for `QUIT`: each relay has ended when its connection has.
            guarded(fake.listen_ended_came(fake.listen_connections().len())).await;
            all.extend(fake.listen_connections());
        }
        all
    }

    /// A new client after its greeting.
    async fn client(&self) -> Client {
        let tcp = TcpStream::connect(self.address).await.unwrap();
        let address = tcp.local_addr().unwrap();
        let mut client = Client { io: Box::new(tcp), address };
        assert_eq!(client.answer().await, GREETING, "the greeting");
        client
    }

    /// A new client after its greeting and `EHLO`.
    async fn ready_client(&self) -> Client {
        let mut client = self.client().await;
        let expected = EHLO_PLAIN.replace(&MAX_MESSAGE.to_string(), &self.size.to_string());
        assert_eq!(client.say("EHLO client.example").await, expected);
        client
    }
}

/// A client of the MX front.
struct Client {
    io: Box<dyn Io>,
    address: SocketAddr,
}

impl Client {
    /// One answer: its lines up to the line whose fourth byte is a space (or the bytes before the end).
    async fn answer(&mut self) -> String {
        let mut answer = String::new();
        loop {
            let line = self.line().await;
            answer.push_str(&line);
            if line.len() < 4 || line.as_bytes()[3] == b' ' || !line.ends_with("\r\n") {
                return answer;
            }
        }
    }

    /// One line, to its CRLF (or the bytes before the end).
    async fn line(&mut self) -> String {
        let mut line = Vec::new();
        let mut byte = [0_u8; 1];
        while !line.ends_with(b"\r\n") {
            if guarded(self.io.read(&mut byte)).await.unwrap_or(0) == 0 {
                break;
            }
            line.push(byte[0]);
        }
        String::from_utf8(line).unwrap()
    }

    /// Writes `bytes`.
    async fn write(&mut self, bytes: &[u8]) {
        self.io.write_all(bytes).await.unwrap();
        self.io.flush().await.unwrap();
    }

    /// Writes the command `command` and its CRLF, and reads its answer.
    async fn say(&mut self, command: &str) -> String {
        self.write(format!("{command}\r\n").as_bytes()).await;
        self.answer().await
    }

    /// The bytes before the end of the connection.
    async fn rest(&mut self) -> Vec<u8> {
        let mut bytes = Vec::new();
        let _ = guarded(self.io.read_to_end(&mut bytes)).await;
        bytes
    }

    /// `MAIL`, `RCPT` for each of `recipients` (each one accepted), `DATA`, then the bytes `body` and the end of the
    /// data. The answer of the end is not read.
    async fn send(&mut self, from: &str, recipients: &[&str], body: &[u8]) {
        assert_eq!(self.say(&format!("MAIL FROM:<{from}>")).await, MAIL_OK);
        for recipient in recipients {
            assert_eq!(self.say(&format!("RCPT TO:<{recipient}>")).await, RCPT_OK, "{recipient}");
        }
        assert_eq!(self.say("DATA").await, GO_ON);
        self.write(body).await;
        self.write(b".\r\n").await;
    }

    /// [`Client::send`] and the answer of the end of the data.
    async fn deliver(&mut self, from: &str, recipients: &[&str], body: &[u8]) -> String {
        self.send(from, recipients, body).await;
        self.answer().await
    }
}

/// A body of `lines` lines of 1024 bytes each, with their CRLF.
fn body_of(lines: usize) -> Vec<u8> {
    let mut line = vec![b'x'; 1022];
    line.extend_from_slice(b"\r\n");
    line.repeat(lines)
}

/// The bytes that the shard reads for one message from `from` to `recipients` (all accepted) with `body`.
fn relayed(from: &str, recipients: &[&str], body: &[u8]) -> Vec<u8> {
    // The relay says the name of `Mx::ready_client` (ruling 22b).
    let mut bytes = format!("EHLO client.example\r\nMAIL FROM:<{from}>\r\n").into_bytes();
    for recipient in recipients {
        bytes.extend_from_slice(format!("RCPT TO:<{recipient}>\r\n").as_bytes());
    }
    bytes.extend_from_slice(b"DATA\r\n");
    bytes.extend_from_slice(body);
    bytes.extend_from_slice(b".\r\nQUIT\r\n");
    bytes
}

/// The org named by the preamble of `conn`.
fn org_of(conn: &ListenConn) -> &str {
    conn.preamble.split(' ').nth(1).unwrap_or("")
}

// ---------------------------------------------------------------------------------------------------------------------

/// X1 (rulings 22 and 23): a message to `u@a.example` (verified for `a`): the shard reads the preamble of the listener
/// `mail.smtp` with the client's address and `-`, then `EHLO` with the client's name, `MAIL FROM`, `RCPT`, `DATA`, the exact
/// bytes of the body (a stuffed dot stays stuffed) and `QUIT`; the client gets `250`. No spool file stays.
#[tokio::test]
async fn x1_one_org() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let mut client = mx.ready_client().await;
    let body = b"Subject: one\r\n\r\nline one\r\n..a stuffed dot\r\nlast line\r\n";
    assert_eq!(client.deliver("s@sender.example", &["u@a.example"], body).await, OK);
    mx.assert_spool_empty("after the answer");
    let conns = mx.conns().await;
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].preamble, preamble("a", "mail.smtp", client.address, None));
    assert_eq!(String::from_utf8_lossy(&conns[0].bytes), String::from_utf8_lossy(&relayed("s@sender.example", &["u@a.example"], body)));
    assert_eq!(client.say("NOOP").await, OK);
    assert_eq!(client.say("QUIT").await, BYE);
    assert_eq!(client.rest().await, b"");
}

/// X2 (ruling 22, checklist 8, the ruling of the coordinator): an unknown domain, a pending domain, and a verified
/// domain of a hidden, an archived and a purging org get the same `550 5.7.1` at `RCPT`; a verified domain of a
/// suspended org gets the temporary `451`. The twins: the verified domain of an active org, in any case and with a
/// last dot, gets `250`. A malformed address gets `501`.
#[tokio::test]
async fn x2_unknown_and_pending_domain() {
    let orgs: &[OrgSpec<'_>] = &[
        ("a", Shape::Active, &[("a.example", true), ("pend.example", false)]),
        ("h", Shape::Hidden, &[("h.example", true)]),
        ("s", Shape::Suspended, &[("s.example", true)]),
        ("arc", Shape::Archived, &[("arc.example", true)]),
        ("pur", Shape::Purging, &[("pur.example", true)]),
    ];
    let mx = Mx::start("", orgs, SmtpScript::default()).await;
    let mut client = mx.ready_client().await;
    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    for recipient in ["x@unknown.example", "x@pend.example", "x@h.example", "x@arc.example", "x@pur.example"] {
        assert_eq!(client.say(&format!("RCPT TO:<{recipient}>")).await, DENIED, "{recipient}");
    }
    assert_eq!(client.say("RCPT TO:<x@s.example>").await, LATER, "a suspended org defers");
    for recipient in ["u@a.example", "U@A.Example.", "v@a.example"] {
        assert_eq!(client.say(&format!("RCPT TO:<{recipient}>")).await, RCPT_OK, "{recipient}");
    }
    for bad in ["RCPT TO:<no-domain>", "RCPT TO:<@a.example>", "RCPT TO:<x@>", "RCPT TO:x@a.example", "RCPT TO:<x\u{1}y@a.example>"] {
        let answer = client.say(bad).await;
        assert!(answer.starts_with("501 "), "{bad:?}: {answer:?}");
    }
    assert_eq!(client.say("RSET").await, OK);
    assert_eq!(client.say("QUIT").await, BYE);
    assert_eq!(mx.world.started(), 0, "no recipient was relayed");
}

/// X3 (ruling 22, checklist 18): at most 100 recipients and 8 orgs in one transaction: the 101st recipient and a
/// recipient of a 9th org get `452 4.5.3`. The twins: a 9th recipient of an org that is in the transaction passes, and
/// the 9th org passes in a new transaction.
#[tokio::test]
async fn x3_limits_recipients_and_orgs() {
    let domains: Vec<String> = (1..=9).map(|index| format!("d{index}.example")).collect();
    let slugs: Vec<String> = (1..=9).map(|index| format!("o{index}")).collect();
    let domain_lists: Vec<[(&str, bool); 1]> = domains.iter().map(|domain| [(domain.as_str(), true)]).collect();
    let orgs: Vec<OrgSpec<'_>> = slugs.iter().zip(&domain_lists).map(|(slug, list)| (slug.as_str(), Shape::Active, &list[..])).collect();
    let mx = Mx::start("", &orgs, SmtpScript::default()).await;
    let mut client = mx.ready_client().await;
    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    for index in 1..=100 {
        assert_eq!(client.say(&format!("RCPT TO:<u{index}@d1.example>")).await, RCPT_OK, "recipient {index}");
    }
    assert_eq!(client.say("RCPT TO:<u101@d1.example>").await, TOO_MANY, "the 101st recipient");
    assert_eq!(client.say("RSET").await, OK);
    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    for domain in &domains[..8] {
        assert_eq!(client.say(&format!("RCPT TO:<x@{domain}>")).await, RCPT_OK, "{domain}");
    }
    assert_eq!(client.say("RCPT TO:<x@d9.example>").await, TOO_MANY, "the 9th org");
    assert_eq!(client.say("RCPT TO:<y@d1.example>").await, RCPT_OK, "an org of the transaction");
    assert_eq!(client.say("RSET").await, OK);
    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    assert_eq!(client.say("RCPT TO:<x@d9.example>").await, RCPT_OK, "the 9th org in a new transaction");
    assert_eq!(client.say("QUIT").await, BYE);
}

/// X3b (ruling 22, checklist 18): a command line of 1000 bytes passes and one of 1001 bytes gets `500` and the close;
/// 10 transactions pass on one connection and the 11th `MAIL` gets `421` and the close.
#[tokio::test]
async fn x3b_line_and_transactions() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let line = |bytes: usize| format!("NOOP {}", "x".repeat(bytes - "NOOP \r\n".len()));
    let mut client = mx.ready_client().await;
    assert_eq!(client.say(&line(1000)).await, OK, "a line of 1000 bytes");
    let answer = client.say(&line(1001)).await;
    assert!(answer.starts_with("500 "), "a line of 1001 bytes: {answer:?}");
    assert_eq!(client.rest().await, b"");

    let mut client = mx.ready_client().await;
    for index in 1..=10 {
        assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK, "transaction {index}");
        assert_eq!(client.say("RSET").await, OK);
    }
    let answer = client.say("MAIL FROM:<s@sender.example>").await;
    assert!(answer.starts_with("421 "), "the 11th transaction: {answer:?}");
    assert_eq!(client.rest().await, b"");
}

/// X4 (ruling 22): `SIZE` over 25 MiB at `MAIL` gets `552`, and exactly 25 MiB passes; a message of more than 25 MiB
/// gets `552` at its end and reaches no shard; the twin of exactly 25 MiB reaches the shard whole.
#[tokio::test]
async fn x4_size() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let mut client = mx.ready_client().await;
    assert_eq!(client.say(&format!("MAIL FROM:<s@sender.example> SIZE={}", MAX_MESSAGE + 1)).await, TOO_BIG);
    assert_eq!(client.say(&format!("MAIL FROM:<s@sender.example> SIZE={MAX_MESSAGE}")).await, MAIL_OK, "SIZE of exactly 25 MiB");
    assert_eq!(client.say("RCPT TO:<u@a.example>").await, RCPT_OK);
    assert_eq!(client.say("DATA").await, GO_ON);
    let mut over = body_of(MAX_MESSAGE / 1024);
    over.extend_from_slice(b"y\r\n");
    client.write(&over).await;
    client.write(b".\r\n").await;
    assert_eq!(client.answer().await, TOO_BIG, "a message over 25 MiB");
    mx.assert_spool_empty("after the 552");
    assert_eq!(mx.world.started(), 0, "the large message reached no shard");

    let exact = body_of(MAX_MESSAGE / 1024);
    assert_eq!(exact.len(), MAX_MESSAGE);
    assert_eq!(client.deliver("s@sender.example", &["u@a.example"], &exact).await, OK, "exactly 25 MiB");
    mx.assert_spool_empty("after the 250");
    let conns = mx.conns().await;
    assert_eq!(conns.len(), 1);
    assert!(conns[0].bytes == relayed("s@sender.example", &["u@a.example"], &exact), "the shard got the message whole");
}

/// X5 (Review Focus 3, ruling 22): the recipients of three orgs, one of which is parked: the unknown recipient gets
/// `550 5.7.1` at `RCPT`; the parked org is opened; one org's `451` makes the whole message `451 4.3.0`. All `250`:
/// `250`. All 5xx: the first 5xx line in the order of the orgs (a refusal at `RCPT` of the shard sends no `DATA`). A mix
/// of 5xx and `250`: `250`. No spool file stays.
#[tokio::test]
async fn x5_three_orgs_mixed() {
    let script = SmtpScript {
        finals: [("c".to_owned(), "451 4.3.0 c is busy".to_owned()), ("d".to_owned(), "550 5.7.1 d refuses".to_owned())].into(),
        rcpts: [("x@e.example".to_owned(), "554 5.7.1 e has no such user".to_owned())].into(),
        ..SmtpScript::default()
    };
    let orgs: &[OrgSpec<'_>] = &[
        ("a", Shape::Active, &[("a.example", true)]),
        ("b", Shape::Active, &[("b.example", true)]),
        ("c", Shape::Active, &[("c.example", true)]),
        ("d", Shape::Active, &[("d.example", true)]),
        ("e", Shape::Active, &[("e.example", true)]),
    ];
    let mx = Mx::start("", orgs, script).await;
    drop(guarded(mx.world.lifecycle.get("a")).await.unwrap());
    assert!(matches!(mx.world.lifecycle.route_state("b"), RouteState::Closed), "b is parked");
    let mut client = mx.ready_client().await;
    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    for recipient in ["x@a.example", "x@b.example", "x@c.example"] {
        assert_eq!(client.say(&format!("RCPT TO:<{recipient}>")).await, RCPT_OK, "{recipient}");
    }
    assert_eq!(client.say("RCPT TO:<x@unknown.example>").await, DENIED);
    assert_eq!(client.say("DATA").await, GO_ON);
    client.write(b"one\r\n.\r\n").await;
    assert_eq!(client.answer().await, LATER, "one org gave 451");
    mx.assert_spool_empty("after the 451");
    assert!(matches!(mx.world.lifecycle.route_state("b"), RouteState::Open(_)), "the relay opened the parked org");
    let orgs_seen: BTreeSet<String> = mx.conns().await.iter().map(|conn| org_of(conn).to_owned()).collect();
    assert_eq!(orgs_seen, BTreeSet::from(["a".to_owned(), "b".to_owned(), "c".to_owned()]));

    assert_eq!(client.deliver("s@sender.example", &["x@a.example", "x@b.example"], b"two\r\n").await, OK, "all 250");
    mx.assert_spool_empty("after the 250");

    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    for recipient in ["x@d.example", "x@e.example"] {
        assert_eq!(client.say(&format!("RCPT TO:<{recipient}>")).await, RCPT_OK);
    }
    assert_eq!(client.say("DATA").await, GO_ON);
    client.write(b"three\r\n.\r\n").await;
    assert_eq!(client.answer().await, "550 5.7.1 d refuses\r\n", "all 5xx: the first 5xx line");
    let conns = mx.conns().await;
    let of_e: Vec<&ListenConn> = conns.iter().filter(|conn| org_of(conn) == "e").collect();
    assert_eq!(of_e.len(), 1);
    let text = String::from_utf8_lossy(&of_e[0].bytes).into_owned();
    assert!(text.contains("RCPT TO:<x@e.example>\r\n") && !text.contains("DATA"), "no DATA after a refused RCPT: {text:?}");

    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    for recipient in ["x@e.example", "x@d.example"] {
        assert_eq!(client.say(&format!("RCPT TO:<{recipient}>")).await, RCPT_OK);
    }
    assert_eq!(client.say("DATA").await, GO_ON);
    client.write(b"four\r\n.\r\n").await;
    assert_eq!(client.answer().await, "554 5.7.1 e has no such user\r\n", "the first org in the order of RCPT");

    assert_eq!(client.deliver("s@sender.example", &["x@a.example", "x@d.example"], b"five\r\n").await, OK, "5xx and 250 mixed");
    mx.assert_spool_empty("at the end");
}

/// X6 (ruling 22, checklist 18): the command time of 60 s gives `421` and the close; the wait for the open of an org has
/// 60 s and the relay to an org 90 s, each on the clock of the front, then the message gets `451 4.3.0`.
#[tokio::test]
async fn x6_times() {
    let script = SmtpScript { mute: ["m".to_owned()].into(), ..SmtpScript::default() };
    let orgs: &[OrgSpec<'_>] = &[("a", Shape::Active, &[("a.example", true)]), ("m", Shape::Active, &[("m.example", true)])];
    let mx = Mx::start("", orgs, script).await;

    let mut client = mx.client().await;
    guarded(mx.clock.sleeping(1)).await;
    assert_eq!(mx.waits(), 1, "a command has its time limit");
    mx.clock.advance(COMMAND_TIME - MS);
    assert_eq!(mx.waits(), 1, "not before 60 s");
    mx.clock.advance(MS);
    assert_eq!(mx.waits(), 0, "at 60 s");
    let answer = client.answer().await;
    assert!(answer.starts_with("421 "), "{answer:?}");
    assert_eq!(client.rest().await, b"");

    let mut client = mx.ready_client().await;
    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    assert_eq!(client.say("DATA").await, "503 5.5.1 No valid recipients\r\n");
    assert_eq!(client.say("RCPT TO:<u@a.example>").await, RCPT_OK);
    assert_eq!(client.say("DATA").await, GO_ON);
    client.write(b"partial\r\n").await;
    guarded(mx.clock.sleeping(1)).await;
    assert_eq!(mx.waits(), 1, "a read of the data has the time limit of a command");
    mx.clock.advance(COMMAND_TIME - MS);
    assert_eq!(mx.waits(), 1, "not before 60 s");
    mx.clock.advance(MS);
    assert_eq!(mx.waits(), 0, "at 60 s");
    let answer = client.answer().await;
    assert!(answer.starts_with("421 "), "the data stopped for 60 s: {answer:?}");
    assert_eq!(client.rest().await, b"");
    mx.assert_spool_empty("after the data stopped");

    // The first open starts the first shard; `m` holds its listener socket with no byte.
    let mut client = mx.ready_client().await;
    client.send("s@sender.example", &["u@m.example"], b"never answered\r\n").await;
    let shard = mx.world.shard(0).await;
    guarded(shard.fake.listen_came(1)).await;
    assert_eq!(org_of(&shard.fake.listen_connections()[0]), "m");
    guarded(mx.clock.sleeping(1)).await;
    assert_eq!(mx.waits(), 1, "the relay has its time limit");
    mx.clock.advance(RELAY_TIME - MS);
    assert_eq!(mx.waits(), 1, "not before 90 s");
    mx.clock.advance(MS);
    assert_eq!(mx.waits(), 0, "at 90 s");
    assert_eq!(client.answer().await, LATER, "the shard did not answer in 90 s");
    mx.assert_spool_empty("after the relay time");
    guarded(shard.fake.listen_ended_came(1)).await;
    // The connection ends, so its command time is not one of the waits below.
    assert_eq!(client.say("QUIT").await, BYE);
    assert_eq!(client.rest().await, b"");

    let gate = Arc::new(Semaphore::new(0));
    shard.fake.state().open_gate = Some(Arc::clone(&gate));
    *mx.world.open_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let mut client = mx.ready_client().await;
    client.send("s@sender.example", &["u@a.example"], b"opens late\r\n").await;
    guarded(mx.world.lifecycle.waiting("a", 1)).await;
    guarded(mx.clock.sleeping(1)).await;
    assert_eq!(mx.waits(), 1, "the relay waits for the open");
    assert_eq!(mx.spool_names().len(), 1, "the message is in the spool while it waits");
    mx.clock.advance(OPEN_WAIT - MS);
    assert_eq!(mx.waits(), 1, "not before 60 s");
    mx.clock.advance(MS);
    assert_eq!(mx.waits(), 0, "at 60 s");
    assert_eq!(client.answer().await, LATER, "the open did not end in 60 s");
    mx.assert_spool_empty("after the open wait");
    gate.add_permits(1);
}

/// X6 (rulings 22 and 25; plan 9-3, Task 9a): the relay to an org that moves (the route `Moving`) waits up to 60 s on the
/// clock of the front, then the message gets `451 4.3.0`; a relay that waits while the move ends reaches the target.
#[tokio::test]
async fn x6_a_moving_org_waits() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    drop(guarded(mx.world.lifecycle.get("a")).await.unwrap());
    let source = mx.world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    *mx.world.open_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let mut moving = {
        let lifecycle = mx.world.lifecycle.clone();
        ferrobase_spawn::spawn(async move { lifecycle.move_org("a", Target::Placement).await })
    };
    let target = tokio::select! {
        biased;
        shard = mx.world.shard(1) => shard,
        done = &mut moving => panic!("the move ended before its target started: {done:?}"),
    };
    guarded(target.fake.opens_came(1)).await;
    assert!(matches!(mx.world.lifecycle.route_state("a"), RouteState::Moving));
    let mut client = mx.ready_client().await;
    client.send("s@sender.example", &["u@a.example"], b"during the move\r\n").await;
    guarded(mx.world.lifecycle.waiting("a", 1)).await;
    guarded(mx.clock.sleeping(1)).await;
    assert_eq!(mx.waits(), 1, "the relay waits for the move");
    mx.clock.advance(OPEN_WAIT - MS);
    assert_eq!(mx.waits(), 1, "not before 60 s");
    mx.clock.advance(MS);
    assert_eq!(mx.waits(), 0, "at 60 s");
    assert_eq!(client.answer().await, LATER, "the move did not end in 60 s");
    mx.assert_spool_empty("after the open wait of a move");

    let mut client = mx.ready_client().await;
    client.send("s@sender.example", &["u@a.example"], b"after the move\r\n").await;
    guarded(mx.world.lifecycle.waiting("a", 1)).await;
    gate.add_permits(1);
    assert_eq!(guarded(moving).await.unwrap(), Ok(MoveOutcome::Done));
    assert_eq!(client.answer().await, OK, "the relay reaches the target");
    let conns = target.fake.listen_connections();
    assert_eq!(conns.len(), 1);
    assert_eq!(org_of(&conns[0]), "a");
    assert_eq!(source.fake.listen_connections(), Vec::new(), "no relay reached the source");
}

/// X7 (ruling 22, checklist 28): a spool file is a regular file of mode 0600 with a name of 16 lower hex digits, in
/// `control/spool/` of mode 0700; the create takes no name that exists (also a link). The sum cap: a full spool gives
/// `452 4.3.1` at `DATA`, and a message that does not fit gives `452 4.3.1` at its end; the twins pass when the room
/// came back.
#[tokio::test]
async fn x7_spool_files() {
    let hold = Arc::new(Semaphore::new(0));
    let script = SmtpScript { hold: Some(Arc::clone(&hold)), ..SmtpScript::default() };
    let mx = Mx::start("maxMessageMb = 1\nspoolMaxMb = 1\n", &[("a", Shape::Active, &[("a.example", true)])], script).await;
    let dir = std::fs::symlink_metadata(mx.spool_dir()).unwrap();
    assert!(dir.is_dir());
    assert_eq!(dir.mode() & 0o7777, 0o700, "the spool directory");

    let mut first = mx.ready_client().await;
    first.send("s@sender.example", &["u@a.example"], &body_of(1024)).await;
    guarded(mx.world.shard(0).await.fake.listen_data_came(1)).await;
    let names = mx.spool_names();
    assert_eq!(names.len(), 1, "one spool file while the relay runs");
    let name = names.first().unwrap();
    assert!(name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()), "{name}");
    let file = std::fs::symlink_metadata(mx.spool_dir().join(name)).unwrap();
    assert!(file.is_file());
    assert_eq!(file.mode() & 0o7777, 0o600, "a spool file");
    assert_eq!(file.uid(), dir.uid());
    assert_eq!(file.len(), u64::try_from(MIB).unwrap());
    assert_eq!(mx.spool.used(), u64::try_from(MIB).unwrap());

    let mut second = mx.ready_client().await;
    assert_eq!(second.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    assert_eq!(second.say("RCPT TO:<u@a.example>").await, RCPT_OK);
    assert_eq!(second.say("DATA").await, NO_ROOM, "the spool is full at DATA");
    hold.add_permits(1);
    assert_eq!(first.answer().await, OK);
    mx.assert_spool_empty("after the first answer");

    first.send("s@sender.example", &["u@a.example"], &body_of(600)).await;
    guarded(mx.world.shard(0).await.fake.listen_data_came(2)).await;
    assert_eq!(second.say("RSET").await, OK);
    second.send("s@sender.example", &["u@a.example"], &body_of(600)).await;
    // A message that went past the cap would come to the shard and wait on the hold; the test sees that, not a hang.
    let shard = mx.world.shard(0).await;
    let answer = guarded(async {
        tokio::select! {
            answer = second.answer() => answer,
            () = shard.fake.listen_data_came(3) => "the message came to the shard".to_owned(),
        }
    })
    .await;
    assert_eq!(answer, NO_ROOM, "the message does not fit");
    assert_eq!(mx.spool_names().len(), 1, "only the file of the first message");
    hold.add_permits(2);
    assert_eq!(first.answer().await, OK);
    assert_eq!(second.deliver("s@sender.example", &["u@a.example"], &body_of(600)).await, OK, "the room came back");
    mx.assert_spool_empty("at the end of the messages");

    let outside = mx.world.root.join("outside.txt");
    std::fs::write(&outside, b"keep").unwrap();
    let taken = "0000000000000000";
    std::fs::write(mx.spool_dir().join(taken), b"old").unwrap();
    let linked = "1111111111111111";
    std::os::unix::fs::symlink(&outside, mx.spool_dir().join(linked)).unwrap();
    for name in [taken, linked] {
        let kind = mx.spool.create_named(name).map(|_| ()).map_err(|error| error.kind());
        assert_eq!(kind, Err(std::io::ErrorKind::AlreadyExists), "{name}");
    }
    assert_eq!(std::fs::read(mx.spool_dir().join(taken)).unwrap(), b"old");
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep", "the target of the link did not change");
    let fresh = "2222222222222222";
    let created = mx.spool.create_named(fresh);
    assert!(created.is_ok(), "the twin: a new name: {created:?}");
    let meta = std::fs::symlink_metadata(mx.spool_dir().join(fresh)).unwrap();
    assert_eq!(meta.mode() & 0o7777, 0o600);
    drop(created);
    assert!(!mx.spool_dir().join(fresh).exists(), "the drop removes the file");
    std::fs::remove_file(mx.spool_dir().join(taken)).unwrap();
    std::fs::remove_file(mx.spool_dir().join(linked)).unwrap();
}

/// X8 (checklist 26): no spool file stays after an answer (each test checks it), after a client that ends in the data,
/// and after a restart: the start removes each entry that a crash left (a file, a directory, a link, with no follow).
#[tokio::test]
async fn x8_no_spool_file_stays() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let mut client = mx.ready_client().await;
    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    assert_eq!(client.say("RCPT TO:<u@a.example>").await, RCPT_OK);
    assert_eq!(client.say("DATA").await, GO_ON);
    assert_eq!(mx.spool_names().len(), 1, "the file of the message");
    client.write(b"cut here\r\n").await;
    drop(client);
    mx.front.stop();
    let drained = guarded(mx.front.drain(Duration::from_secs(30))).await;
    assert_eq!(drained.cut, 0, "the connection ended by itself");
    mx.assert_spool_empty("after a client that ended in the data");

    let spool = mx.spool_dir();
    let outside = mx.world.root.join("outside.txt");
    std::fs::write(&outside, b"keep").unwrap();
    std::fs::write(spool.join("0123456789abcdef"), b"left").unwrap();
    std::fs::create_dir(spool.join("d")).unwrap();
    std::fs::write(spool.join("d/inner"), b"left").unwrap();
    std::os::unix::fs::symlink(&outside, spool.join("l")).unwrap();
    let (restarted, removed) = Spool::start(&mx.world.root, 1024 * 1024).unwrap();
    assert_eq!(removed, 3, "each entry that a crash left");
    assert_eq!(mx.spool_names(), BTreeSet::new(), "the start emptied the spool");
    assert_eq!(restarted.used(), 0);
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep", "the link was not followed");
    std::fs::set_permissions(&spool, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Spool::start(&mx.world.root, 1024 * 1024).is_err(), "a spool directory that others can read");
    std::fs::set_permissions(&spool, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir(&spool).unwrap();
    std::os::unix::fs::symlink(mx.world.root.join("orgs"), &spool).unwrap();
    assert!(Spool::start(&mx.world.root, 1024 * 1024).is_err(), "a spool directory that is a link");
}

/// X9 (checklist 36): no log line of the router holds a byte of the body, the sender or a recipient: for a delivered
/// message, a refused recipient, a refusal of the shard and a relay that ends on its time limit.
#[tokio::test]
async fn x9_no_mail_content_in_logs() {
    let script = SmtpScript {
        rcpts: [("secret-bad@a.example".to_owned(), "550 5.1.1 secret-bad unknown".to_owned())].into(),
        mute: ["m".to_owned()].into(),
        ..SmtpScript::default()
    };
    let orgs: &[OrgSpec<'_>] = &[("a", Shape::Active, &[("a.example", true)]), ("m", Shape::Active, &[("m.example", true)])];
    let mx = Mx::start("", orgs, script).await;
    let capture = ferrobase_testlog::Capturing::start();
    let mut client = mx.ready_client().await;
    let body = b"Subject: MARKER-7f3a\r\n\r\nMARKER-7f3a in the body\r\n";
    assert_eq!(client.deliver("secret-sender@outside.example", &["secret-rcpt@a.example"], body).await, OK);
    assert_eq!(client.say("MAIL FROM:<secret-sender@outside.example>").await, MAIL_OK);
    assert_eq!(client.say("RCPT TO:<secret-nobody@zz.example>").await, DENIED);
    assert_eq!(client.say("RCPT TO:<secret-bad@a.example>").await, RCPT_OK);
    assert_eq!(client.say("DATA").await, GO_ON);
    client.write(body).await;
    client.write(b".\r\n").await;
    assert_eq!(client.answer().await, "550 5.1.1 secret-bad unknown\r\n");
    client.send("secret-sender@outside.example", &["secret-m@m.example"], body).await;
    // The third connection of the listener socket is the relay to `m`, which waits on its time limit.
    guarded(mx.world.shard(0).await.fake.listen_came(3)).await;
    guarded(mx.clock.sleeping(1)).await;
    mx.clock.advance(RELAY_TIME);
    assert_eq!(client.answer().await, LATER);
    mx.assert_spool_empty("at the end");
    let secrets =
        ["MARKER-7f3a", "secret-sender", "secret-rcpt", "secret-nobody", "secret-bad", "secret-m", "outside.example", "zz.example"];
    let holding: Vec<String> = capture
        .all()
        .into_iter()
        .map(|event| format!("{} {:?} {:?}", event.message, event.fields, event.spans))
        .filter(|text| secrets.iter().any(|secret| text.contains(secret)))
        .collect();
    assert_eq!(holding, Vec::<String>::new(), "no log line holds mail content or an address");
    assert!(!capture.all().is_empty(), "the twin: the capture sees the lines of the router");
}

/// X10 (rulings 22 and 23, checklist 9): `STARTTLS` with the server name `mxHostname` uses the router's certificate;
/// after it `EHLO` offers no `STARTTLS` and the client must say `EHLO` again; the relay is still plain with `-`. A
/// command after `STARTTLS` in the same write goes to the handshake, which fails.
#[tokio::test]
async fn x10_starttls() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let mut plain = mx.ready_client().await;
    assert_eq!(plain.say("STARTTLS").await, READY);
    let Client { io, address } = plain;
    let stream = tls(io, Some(MX)).await.expect("a handshake after STARTTLS");
    let leaf = stream.get_ref().1.peer_certificates().expect("a certificate")[0].as_ref().to_vec();
    assert_eq!(leaf, leaf_of(&mx.chain), "the router's certificate");
    let mut client = Client { io: Box::new(stream), address };
    let answer = client.say("MAIL FROM:<s@sender.example>").await;
    assert!(answer.starts_with("503 "), "EHLO again after STARTTLS: {answer:?}");
    assert_eq!(client.say("EHLO client.example").await, EHLO_TLS);
    assert_eq!(client.say("STARTTLS").await, "503 5.5.1 TLS already active\r\n");
    assert_eq!(client.deliver("s@sender.example", &["u@a.example"], b"over TLS\r\n").await, OK);
    let conns = mx.conns().await;
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].preamble, preamble("a", "mail.smtp", address, None), "the relay is plain with -");
    assert_eq!(conns[0].bytes, relayed("s@sender.example", &["u@a.example"], b"over TLS\r\n"));
    mx.assert_spool_empty("after the answer");

    let mut injected = mx.ready_client().await;
    injected.write(b"STARTTLS\r\nMAIL FROM:<x@y.example>\r\n").await;
    assert_eq!(injected.answer().await, READY);
    let Client { io, .. } = injected;
    assert!(tls(io, Some(MX)).await.is_none(), "the plain command after STARTTLS goes to the handshake, which fails");
    assert_eq!(mx.conns().await.len(), 1);

    // The handshake after `STARTTLS` has 30 s on the clock of the front (ruling 21). The TLS client ends first, so its
    // command time is not one of the waits.
    assert_eq!(client.say("QUIT").await, BYE);
    assert_eq!(client.rest().await, b"");
    let mut slow = mx.ready_client().await;
    assert_eq!(slow.say("STARTTLS").await, READY);
    guarded(mx.clock.sleeping(1)).await;
    assert_eq!(mx.waits(), 1, "the handshake has its time limit");
    mx.clock.advance(HANDSHAKE - MS);
    assert_eq!(mx.waits(), 1, "not before 30 s");
    mx.clock.advance(MS);
    assert_eq!(mx.waits(), 0, "at 30 s");
    assert_eq!(slow.rest().await, b"", "the router closed the connection");
}

/// True when `bytes` hold an LF with no CR before it, or a CR with no LF after it.
fn has_bare(bytes: &[u8]) -> bool {
    bytes.iter().enumerate().any(|(index, &byte)| match byte {
        b'\n' => index == 0 || bytes[index - 1] != b'\r',
        b'\r' => bytes.get(index + 1) != Some(&b'\n'),
        _ => false,
    })
}

/// X11 (fix round 1, I1; the ruling of the controller): a message with a bare LF or a bare CR is read to its end (only
/// CRLF . CRLF ends it), is not relayed, gets `554 5.6.0`, and leaves no spool file; the session goes on. The twin: a
/// clean message is relayed, and the shard sees no bare LF or CR.
#[tokio::test]
async fn x11_bare_cr_or_lf() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let mut client = mx.ready_client().await;
    let bodies: [&[u8]; 5] = [b"a\n.\nMAIL FROM:<x@y.example>\r\n", b"a\r\n.\nb\r\n", b"a\rb\r\n", b"a\r\n.\rb\r\n", b"a\r\r\n"];
    for body in bodies {
        let shown = String::from_utf8_lossy(body).into_owned();
        assert_eq!(client.deliver("s@sender.example", &["u@a.example"], body).await, BARE, "{shown:?}");
        mx.assert_spool_empty("after a bare CR or LF");
        assert_eq!(client.say("NOOP").await, OK, "{shown:?}: the session goes on");
    }
    assert_eq!(mx.world.started(), 0, "no message came to a shard");
    assert_eq!(client.deliver("s@sender.example", &["u@a.example"], b"a\r\nb\r\n").await, OK, "the twin");
    let conns = mx.conns().await;
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].bytes, relayed("s@sender.example", &["u@a.example"], b"a\r\nb\r\n"));
    assert!(conns.iter().all(|conn| !has_bare(&conn.bytes)), "the shard sees no bare CR or LF");
    mx.assert_spool_empty("after the twin");
}

/// X12 (fix round 1, I2): more than 64 KiB of commands that the client pipelined after the end of the data, in the same
/// write, are each answered in order.
#[tokio::test]
async fn x12_pipelined_commands_after_the_data() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let mut client = mx.ready_client().await;
    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    assert_eq!(client.say("RCPT TO:<u@a.example>").await, RCPT_OK);
    assert_eq!(client.say("DATA").await, GO_ON);
    let noop = format!("NOOP {}\r\n", "x".repeat(1000 - "NOOP \r\n".len()));
    let count = 66;
    let mut bytes = b"one line\r\n.\r\n".to_vec();
    bytes.extend_from_slice(noop.repeat(count).as_bytes());
    assert!(bytes.len() > 64 * 1024);
    client.write(&bytes).await;
    assert_eq!(client.answer().await, OK, "the message");
    for index in 0..count {
        assert_eq!(client.answer().await, OK, "the pipelined command {index}");
    }
    assert_eq!(client.say("QUIT").await, BYE);
    assert_eq!(client.rest().await, b"");
    assert_eq!(mx.conns().await[0].bytes, relayed("s@sender.example", &["u@a.example"], b"one line\r\n"));
}

/// X13 (fix round 1, M1): the outcome is kept once the shard answered the end of the data. A shard that gives no answer
/// to `QUIT` delays nothing: the client gets one `250` at once, and `QUIT` then has its own limit of 5 s. The twin: x1,
/// where the shard answers `QUIT`.
#[tokio::test]
async fn x13_quit_does_not_delay_the_answer() {
    let script = SmtpScript { stall_quit: ["a".to_owned()].into(), ..SmtpScript::default() };
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], script).await;
    let mut client = mx.ready_client().await;
    client.send("s@sender.example", &["u@a.example"], b"one\r\n").await;
    // The clock does not move: an answer that waits for `QUIT` does not come.
    let mut answer = [0_u8; OK.len()];
    let read = tokio::time::timeout(HANG_GUARD, client.io.read_exact(&mut answer)).await;
    assert!(matches!(read, Ok(Ok(_))), "the answer does not wait for QUIT: {read:?}");
    assert_eq!(answer, OK.as_bytes(), "the shard took the message");
    let shard = mx.world.shard(0).await;
    guarded(shard.fake.listen_quit_came(1)).await;
    // The limit of `QUIT` and the limit of the next command of the client.
    guarded(mx.clock.sleeping(2)).await;
    assert_eq!(mx.waits(), 2, "QUIT waits on its own limit");
    mx.clock.advance(QUIT_TIME - MS);
    assert_eq!(mx.waits(), 2, "not before 5 s");
    mx.clock.advance(MS);
    assert_eq!(mx.waits(), 1, "at 5 s");
    guarded(shard.fake.listen_ended_came(1)).await;
    assert_eq!(client.say("NOOP").await, OK, "one answer only");
    mx.assert_spool_empty("after the answer");
}

/// X16 (ruling 22b): the relay says the client's own `EHLO` or `HELO` name when it is a DNS name or an address literal;
/// else the literal of the client's address, never the name of the router. A null sender too.
#[tokio::test]
async fn x16_the_helo_name_of_the_client() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let long = format!("{}.example", "a".repeat(64));
    const OWN: &str = "[127.0.0.1]";
    let cases: [(&str, &str, &str); 9] = [
        ("EHLO", "client.b.example", "client.b.example"),
        ("HELO", "[192.0.2.7]", "[192.0.2.7]"),
        ("EHLO", "[IPv6:2001:db8::1]", "[IPv6:2001:db8::1]"),
        ("EHLO", "a\rb.example", OWN),
        ("EHLO", "two words", OWN),
        ("EHLO", &long, OWN),
        ("EHLO", "bücher.example", OWN),
        ("EHLO", "[192.0.2.300]", OWN),
        ("HELO", "a_b.example", OWN),
    ];
    for (verb, given, _) in cases {
        let mut client = mx.client().await;
        let answer = client.say(&format!("{verb} {given}")).await;
        assert!(answer.starts_with("250"), "{given:?}: {answer:?}");
        assert_eq!(client.deliver("", &["u@a.example"], b"one\r\n").await, OK, "{given:?}");
        assert_eq!(client.say("QUIT").await, BYE);
    }
    let said: Vec<String> = mx
        .conns()
        .await
        .iter()
        .map(|conn| String::from_utf8_lossy(&conn.bytes).split("\r\n").next().unwrap_or_default().to_owned())
        .collect();
    let want: Vec<String> = cases.iter().map(|(_, _, want)| format!("EHLO {want}")).collect();
    assert_eq!(said, want);
}

/// X14 (fix round 1, M2): one connection takes at most `MAX_COMMANDS` command lines (100 more than ten transactions of
/// 100 recipients); the next one gets `421` and the close. The twin: the last allowed line gets its answer.
#[tokio::test]
async fn x14_commands_of_one_connection() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let mut client = mx.ready_client().await;
    client.write("NOOP\r\n".repeat(MAX_COMMANDS - 1).as_bytes()).await;
    for index in 2..=MAX_COMMANDS {
        assert_eq!(client.answer().await, OK, "command {index}");
    }
    let answer = client.say("NOOP").await;
    assert!(answer.starts_with("421 "), "command {}: {answer:?}", MAX_COMMANDS + 1);
    assert_eq!(client.rest().await, b"");
}

/// X15 (fix round 1, M2): the rest of a refused message is read and dropped for at most 120 s in all, also when each
/// read comes within its command time; then `421` and the close, and no spool file stays. The refusal here is a bare LF
/// in the first byte, so it comes at a known time (the limit is the same for each refusal of the data: size, room,
/// bare CR or LF, a failed write). The twins: x4 and x11, where a refused message ends in time and gets its answer.
#[tokio::test]
async fn x15_drain_of_a_refused_message() {
    let mx = Mx::start("", &[("a", Shape::Active, &[("a.example", true)])], SmtpScript::default()).await;
    let mut client = mx.ready_client().await;
    assert_eq!(client.say("MAIL FROM:<s@sender.example>").await, MAIL_OK);
    assert_eq!(client.say("RCPT TO:<u@a.example>").await, RCPT_OK);
    assert_eq!(client.say("DATA").await, GO_ON);
    // The one read after the clock moved is the read of the refused byte.
    mx.clock.advance(Duration::from_secs(1));
    client.write(b"\n").await;
    guarded(mx.clock.sleeping_until(mx.after(COMMAND_TIME))).await;
    assert_eq!(mx.waits(), 2, "the read of the data and the limit of the drain");
    let step = COMMAND_TIME - Duration::from_secs(1);
    for _ in 0..2 {
        mx.clock.advance(step);
        client.write(b"y").await;
        guarded(mx.clock.sleeping_until(mx.after(COMMAND_TIME))).await;
    }
    mx.clock.advance(DRAIN_TIME - step * 2 - MS);
    assert_eq!(mx.waits(), 2, "not before 120 s");
    mx.clock.advance(MS);
    // The wait of the drain ended at 120 s; the wait of the read goes when the session runs again (so 0 or 1 here).
    assert!(mx.waits() <= 1, "at 120 s: {} waits", mx.waits());
    let answer = client.answer().await;
    let ended = "421 4.4.2 The refused message did not end in time, closing the connection\r\n";
    assert_eq!(answer, ended, "the drain stopped at 120 s");
    assert_eq!(client.rest().await, b"");
    mx.assert_spool_empty("after the drain");
}
