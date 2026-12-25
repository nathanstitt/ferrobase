//! The placeholder listeners of `mailproto` (plan ruling 4, security T2): `start` takes each of the four bound listeners;
//! a connection reads the close text of its protocol and then the end of the stream; the stop of the package ends each
//! listener, so a new connection is refused.
//!
//! Test rules: no sleep, no poll, no random input. Each socket binds port 0. The one time bound is `HANG_GUARD`, on the
//! failure path of a read only.
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{Database, Options, PackageAccess, PackageName, Peers, Schema};
use ferrobase_data::{Row, Value, test_id};
use ferrobase_js::{PackageSecretError, PackageSecrets};
use ferrobase_listen::{ConnThrottle, TlsMode};
use ferrobase_packages::rust_package::{BoundListener, PackageContext, RustPackage};
use ferrobase_pkg_mailproto::test_support::{MailHarness, SmtpClient, test_convert};
use ferrobase_pkg_mailproto::{DECL, Mail};
use serde_json::json;
use tokio::io::AsyncReadExt as _;
use tokio::sync::watch;
use zeroize::Zeroizing;

/// The limit of a read that must end: it only fires when the placeholder does not close.
const HANG_GUARD: Duration = Duration::from_secs(60);

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

struct AdmitAll;

impl ConnThrottle for AdmitAll {
    fn admit(&self, _peer: SocketAddr) -> bool {
        true
    }
}

/// A context of an active `mailproto` on a real database, with `bound` and a convert service (the start needs one).
fn context(bound: BTreeMap<String, BoundListener>) -> (Arc<PackageContext>, tempfile::TempDir) {
    let dir = ferrobase_testlog::private_tempdir();
    let database = Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open");
    let package = PackageName::parse("mailproto").expect("name");
    let access = Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())])));
    let scope = PackageScope {
        package: package.clone(),
        private_tables: DECL.private_tables.iter().map(|table| (*table).to_string()).collect(),
        access,
    };
    let settings =
        BTreeMap::from([("hostname".to_string(), Some(json!("mx.example.test"))), ("outbound".to_string(), Some(json!("direct")))]);
    let cx = PackageContext::new(
        package,
        PackageDb::new(Arc::new(database), scope),
        Arc::new(|| None),
        settings,
        Arc::new(NoSecrets),
        BTreeMap::new(),
    )
    .with_bound(bound)
    .with_convert(test_convert());
    (Arc::new(cx), dir)
}

/// The text that a connection to `port` reads up to the end of the stream.
async fn read_all(port: u16) -> String {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let mut bytes = Vec::new();
    tokio::time::timeout(HANG_GUARD, stream.read_to_end(&mut bytes)).await.expect("the placeholder closes the connection").expect("read");
    String::from_utf8(bytes).expect("UTF-8")
}

/// The first line that a connection to `port` reads (with its CRLF); the client then closes.
async fn first_line(port: u16) -> String {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n") {
        let byte = tokio::time::timeout(HANG_GUARD, stream.read_u8()).await.expect("the server writes a line").expect("read");
        bytes.push(byte);
    }
    String::from_utf8(bytes).expect("UTF-8")
}

/// L1 (security T2; mail-3 Task 13): `smtp` serves the SMTP session of inbound mail (its greeting `220`); each other
/// listener writes its close text (`421` for submission, `* BYE` for IMAP), reads no command and closes. After the stop of
/// the package, each port refuses a new connection. The twin of the refusal is the read before the stop on the same
/// port.
#[test]
fn each_placeholder_closes_and_the_stop_ends_it() {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    runtime.block_on(async {
        let expected = BTreeMap::from([
            ("smtp", "220 mx.example.test ESMTP\r\n"),
            ("submission", "421 4.3.2 not yet served\r\n"),
            ("submissions", "421 4.3.2 not yet served\r\n"),
            ("imaps", "* BYE not yet served\r\n"),
        ]);
        let mut bound = BTreeMap::new();
        let mut ports = BTreeMap::new();
        for name in expected.keys() {
            let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            ports.insert(*name, socket.local_addr().expect("address").port());
            let listener =
                BoundListener { sockets: vec![socket], accepts: Vec::new(), mode: TlsMode::Plain, tls: None, throttle: Arc::new(AdmitAll) };
            bound.insert((*name).to_string(), listener);
        }
        let (cx, _dir) = context(bound);
        let mail = Mail::default();
        let _router = mail.router(&cx);
        let handle = mail.start(Arc::clone(&cx)).await.expect("the package starts");
        for name in expected.keys() {
            assert!(cx.take_bound(name).is_none(), "start took {name}");
        }
        assert!(!ports.is_empty());
        for (name, port) in &ports {
            let read = if *name == "smtp" { first_line(*port).await } else { read_all(*port).await };
            assert_eq!(read, expected[name], "{name}");
        }
        handle.stop().await;
        for (name, port) in &ports {
            let error = tokio::net::TcpStream::connect(("127.0.0.1", *port)).await.expect_err(&format!("{name} is stopped"));
            assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused, "{name}");
        }
    });
}

/// L2 (C-M7 of the final review): the stop of the package stops the listener first, then the tasks. A session holds its
/// end of data at the gate; at the stop, an idle session gets `421 4.3.2` (the listener stops), and the tasks of the
/// instance still run. When the gate opens, the held session gets its reply (`554 5.4.6`: a loop, refused before the
/// auth checks, so there is no DNS lookup), and only then do the tasks stop.
#[test]
fn the_listener_stops_before_the_tasks() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
    runtime.block_on(async {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = socket.local_addr().expect("address");
        let listener =
            BoundListener { sockets: vec![socket], accepts: Vec::new(), mode: TlsMode::Plain, tls: None, throttle: Arc::new(AdmitAll) };
        let h = MailHarness::with_bound(&[("maxReceivedHeaders", "1")], BTreeMap::from([("smtp".to_string(), listener)])).await;
        let system = h.system();
        let ann = h.make_user("ann", "admin");
        let text = |value: &str| Value::Text(value.to_string());
        let row = |fields: &[(&str, Value)]| -> Row { fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect() };
        let ann_box = test_id("box-ann");
        let mailbox = row(&[("id", text(&ann_box)), ("kind", text("personal")), ("name", text("ann")), ("owner", text(&ann))]);
        system.insert("mailproto/mailboxes", mailbox).expect("the mailbox");
        let member = row(&[("id", text(&test_id("own-ann"))), ("mailbox", text(&ann_box)), ("user", text(&ann)), ("role", text("owner"))]);
        system.insert("mailproto/members", member).expect("the member row");

        let mail = Mail::default();
        let _router = mail.router(h.cx());
        let inst = mail.state_for(h.cx()).expect("the instance");
        let (open, gate) = watch::channel(false);
        inst.set_data_gate(gate);
        // A grace of one hour: a slow runner cannot end the grace before the gate opens (Minor 5 of the re-review).
        inst.set_stop_grace(Some(Duration::from_secs(3600)));
        let handle = mail.start(Arc::clone(h.cx())).await.expect("the package starts");

        let mut held = SmtpClient::connect(addr).await;
        assert_eq!(held.reply().await.0, 220);
        for (command, code) in
            [("EHLO mx.b.test\r\n", 250), ("MAIL FROM:<x@b.test>\r\n", 250), ("RCPT TO:<Postmaster>\r\n", 250), ("DATA\r\n", 354)]
        {
            held.send(command.as_bytes()).await;
            assert_eq!(held.reply().await.0, code, "{command}");
        }
        held.send(b"Received: from a\r\nReceived: from b\r\nSubject: x\r\n\r\nbody\r\n.\r\n").await;
        let mut gated = inst.data_places_held();
        tokio::time::timeout(HANG_GUARD, gated.wait_for(|held| *held == 1))
            .await
            .expect("the end of data waits at the gate")
            .expect("alive");
        let mut idle = SmtpClient::connect(addr).await;
        assert_eq!(idle.reply().await.0, 220);

        let stop = ferrobase_spawn::spawn(handle.stop());
        assert_eq!(idle.reply().await.0, 421, "the listener stops first: an idle session gets 421");
        assert!(!inst.tasks_stopped(), "the tasks still run while a session is in DATA");
        open.send_replace(true);
        let (code, text) = held.reply().await;
        assert_eq!((code, text.get(..5)), (554, Some("5.4.6")), "the held session ends: {text}");
        stop.await.expect("the stop ends");
        assert!(inst.tasks_stopped(), "the tasks stop after the listener");
    });
}
