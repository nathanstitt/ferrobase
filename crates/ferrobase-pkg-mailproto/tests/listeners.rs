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
use ferrobase_js::{PackageSecretError, PackageSecrets};
use ferrobase_listen::{ConnThrottle, TlsMode};
use ferrobase_packages::rust_package::{BoundListener, PackageContext, RustPackage};
use ferrobase_pkg_mailproto::test_support::test_convert;
use ferrobase_pkg_mailproto::{DECL, Mail};
use serde_json::json;
use tokio::io::AsyncReadExt as _;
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
