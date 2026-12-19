//! The TLS listeners of Rust packages (mail-1a, Task 8, a security task): the listener `secure` of `fbtest` (STARTTLS, a
//! line protocol) on the real binary `ferrobase` with `tls.mode` files or acme, the static TLS names of a package, the
//! throttle of class L, the plain bind of `dev`, and the end of the TLS service when a package does not start.
//!
//! The protocol of `secure`: `STARTTLS` gives `220 go` and the handshake (or `502 no tls`), `WHO` gives `plain` or
//! `tls <server name>` (`tls -` with no server name), `QUIT` closes.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. A test waits on a ready
//! line, an answer, a stderr line, an exit or a count of the ACME server. `HANG_GUARD` is a failure path only. Each bind
//! uses port 0, and each client connects to loopback. A data directory is private (0700) and a key, certificate or
//! configuration file has mode 0600.
#[path = "common/mod.rs"]
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;
#[path = "common/dev.rs"]
#[allow(dead_code, reason = "the harness of the dev tests; this file uses its start and its listeners")]
mod dev;
#[path = "common/tls.rs"]
#[allow(dead_code, reason = "the helpers of the TLS tests; this file uses some of them")]
mod tls;

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use ferrobase_client_tls::{Alpn, Roots};
use ferrobase_data::SystemClock;
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_tls::test_acme::AcmeServer;
use rustls_pki_types::{CertificateDer, ServerName};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use common::{example_copy, exit_output, serve_command_public};
use tls::{files, files_toml, private_dir, serve_tls_with, test_ca, write_private};

const TOKEN_ENV: (&str, &str) = ("FERROBASE_PKG_FBTEST_TOKEN", "t1");
const SECURE_BIND: &str = "listeners.bind=fbtest.secure=127.0.0.1:0";
const LOOPBACK: &str = "127.0.0.1";

async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the step ended within HANG_GUARD")
}

/// A copy of the example app with `ferrobase.packages` set to `packages`.
fn app_with(packages: &[&str]) -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => json!({}),
    };
    package["ferrobase"]["packages"] = json!(packages);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

/// The `tls.*` lines of a files deployment of `a.test` on loopback, with a leaf of `names` in `dir`.
fn files_deployment(dir: &Path, names: &[&str]) -> (String, CertificateDer<'static>) {
    let ca = test_ca();
    let (cert, key) = files(dir, &ca.leaf(names, 1));
    (files_toml(&cert, &key, LOOPBACK.parse().unwrap()), ca.root)
}

fn port_of(ready: &Value, name: &str) -> u16 {
    let port = ready["listeners"][name].as_u64().unwrap_or_else(|| panic!("no listener {name} in {ready}"));
    u16::try_from(port).unwrap()
}

/// One line that the server wrote, with no line end. Each byte is read alone, so that no byte after the line (the
/// first bytes of the server's handshake) is taken from the stream.
async fn line_of<S: AsyncRead + Unpin>(stream: &mut S) -> String {
    let mut bytes = Vec::new();
    loop {
        let byte = guard(stream.read_u8()).await.expect("a byte of a line");
        if byte == b'\n' {
            return String::from_utf8_lossy(&bytes).trim_end_matches('\r').to_owned();
        }
        bytes.push(byte);
    }
}

/// Sends the command `command` and gives the line of the answer.
async fn ask<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, command: &str) -> String {
    stream.write_all(format!("{command}\r\n").as_bytes()).await.expect("the command is sent");
    line_of(stream).await
}

/// A TLS handshake on `tcp` that trusts `root` only and checks the name `verify`; with `sni` false the client sends no
/// server name.
async fn handshake(tcp: TcpStream, verify: &str, sni: bool, root: &CertificateDer<'static>) -> std::io::Result<TlsStream<TcpStream>> {
    let mut config = ferrobase_client_tls::config(&Roots::Only(vec![root.clone()]), Alpn::Http1).expect("a client config");
    config.alpn_protocols = Vec::new();
    config.enable_sni = sni;
    let name = ServerName::try_from(verify.to_owned()).expect("a name");
    guard(TlsConnector::from(Arc::new(config)).connect(name, tcp)).await
}

/// A plain connection to the listener on `port`, then `STARTTLS` and its answer `220 go`.
async fn started(port: u16) -> TcpStream {
    let mut tcp = guard(TcpStream::connect((LOOPBACK, port))).await.expect("a connection");
    assert_eq!(ask(&mut tcp, "WHO").await, "plain", "before STARTTLS the connection is plain");
    assert_eq!(ask(&mut tcp, "STARTTLS").await, "220 go");
    tcp
}

/// The DNS names of the leaf that `stream` got.
fn names_of(stream: &TlsStream<TcpStream>) -> Vec<String> {
    let leaf = stream.get_ref().1.peer_certificates().and_then(|chain| chain.first()).expect("a leaf").clone();
    let (_, certificate) = x509_parser::parse_x509_certificate(leaf.as_ref()).expect("a leaf that parses");
    let names = certificate.subject_alternative_name().expect("a SAN extension").expect("a SAN extension");
    names
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            x509_parser::extensions::GeneralName::DNSName(dns) => Some((*dns).to_owned()),
            _ => None,
        })
        .collect()
}

fn serial_of(stream: &TlsStream<TcpStream>) -> Vec<u8> {
    let leaf = stream.get_ref().1.peer_certificates().and_then(|chain| chain.first()).expect("a leaf").clone();
    let (_, certificate) = x509_parser::parse_x509_certificate(leaf.as_ref()).expect("a leaf that parses");
    certificate.raw_serial().to_vec()
}

/// E1 (B7): `fbtest.secure` in the address form, with `tls.mode` files: `WHO` is `plain`; after `STARTTLS` and a
/// handshake with the server name `a.test`, `WHO` is `tls a.test`. The listener is served inside the runtime of the start
/// (`from_std` needs it: B7).
#[tokio::test]
async fn a_starttls_listener_serves_tls() {
    let app = app_with(&["fbtest"]);
    let (dir, data) = (private_dir(), private_dir());
    let (toml, root) = files_deployment(dir.path(), &["a.test", "mail.a.test"]);
    let (_server, ready, _log) = serve_tls_with(app.path(), data.path(), &toml, &["--set", SECURE_BIND], &[TOKEN_ENV]);
    let port = port_of(&ready, "fbtest.secure");
    let mut tls = handshake(started(port).await, "a.test", true, &root).await.expect("the handshake passes");
    assert_eq!(ask(&mut tls, "WHO").await, "tls a.test");
    assert_eq!(ask(&mut tls, "STARTTLS").await, "502 no tls", "a TLS connection cannot start TLS again");
}

/// E2: a static name of a package joins the names of the TLS service (ruling 14) and is the default name of its listener
/// (ruling 12): a STARTTLS client with no server name gets the certificate of `mail.a.test`, and the HTTPS listener
/// serves `mail.a.test` too.
#[tokio::test]
async fn a_static_name_joins_the_domains() {
    let app = app_with(&["fbtest"]);
    let (dir, data) = (private_dir(), private_dir());
    let (toml, root) = files_deployment(dir.path(), &["a.test", "mail.a.test"]);
    let env = [TOKEN_ENV, ("FERROBASE_PKG_FBTEST_TLS_NAME", "mail.a.test")];
    let (_server, ready, _log) = serve_tls_with(app.path(), data.path(), &toml, &["--set", SECURE_BIND], &env);
    let port = port_of(&ready, "fbtest.secure");
    let mut tls = handshake(started(port).await, "mail.a.test", false, &root).await.expect("the default name has a certificate");
    assert!(names_of(&tls).contains(&"mail.a.test".to_owned()), "{:?}", names_of(&tls));
    assert_eq!(ask(&mut tls, "WHO").await, "tls -", "the client sent no server name");

    let https_port = u16::try_from(ready["tls"]["port"].as_u64().expect("a TLS port")).unwrap();
    let https = guard(TcpStream::connect((LOOPBACK, https_port))).await.expect("a connection");
    let served = handshake(https, "mail.a.test", true, &root).await.expect("the HTTPS listener serves mail.a.test");
    assert!(names_of(&served).contains(&"mail.a.test".to_owned()));
}

/// E3: in files mode the files must cover each static name: a name that they do not cover stops the start with the
/// text of `NotNamed`, which names it. The twin is E2, where the files cover the static name.
#[tokio::test]
async fn files_mode_must_cover_a_static_name() {
    let app = app_with(&["fbtest"]);
    let (dir, data) = (private_dir(), private_dir());
    let (toml, _root) = files_deployment(dir.path(), &["a.test", "mail.a.test"]);
    write_private(&data.path().join("ferrobase.toml"), toml.as_bytes());
    let mut command = serve_command_public(app.path(), data.path(), tls::PUBLIC_URL);
    command.env(TOKEN_ENV.0, TOKEN_ENV.1).env("FERROBASE_PKG_FBTEST_TLS_NAME", "other.test");
    let output = exit_output(&mut command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the start must fail: {stderr}");
    assert!(stderr.contains("the certificate does not name other.test"), "{stderr}");
}

/// The `tls.*` lines of an ACME deployment with TLS-ALPN-01 on loopback and no `tls.domains`: the host of the public URL
/// (`a.test`) is the one name of the operator.
fn acme_toml(directory: &str) -> String {
    format!(
        "tls.mode = \"acme\"\ntls.port = 0\ntls.bind = [\"{LOOPBACK}\"]\ntls.acme.directory = \"{directory}\"\ntls.acme.challenge = \"tls-alpn-01\"\n"
    )
}

/// Waits for the line `tls_renewed` of `name`.
async fn renewed(log: &mut tls::StderrLog, name: &str) {
    loop {
        let line = log.wait_for("tls_renewed").await;
        if line.contains(&format!("\"{name}\"")) || line.contains(&format!("={name} ")) {
            return;
        }
    }
}

/// E4 (B5): `acme` mode with no `tls.domains` and a static name: the start passes, the static name gets its own
/// certificate from the ACME server, and a STARTTLS client with no server name gets that certificate (the default name of
/// the listener is the static name, not the operator's `a.test`).
#[tokio::test]
async fn acme_with_only_static_names() {
    let app = app_with(&["fbtest"]);
    let acme = AcmeServer::start(Arc::new(SystemClock)).await;
    let (dir, data) = (private_dir(), private_dir());
    let root_file = dir.path().join("acme-root.pem");
    write_private(&root_file, acme.directory_root_pem().as_bytes());
    let env = [TOKEN_ENV, ("FERROBASE_PKG_FBTEST_TLS_NAME", "mail.a.test")];
    let args = ["--set", SECURE_BIND, "--test-acme-root", root_file.to_str().unwrap()];
    let (_server, ready, mut log) = serve_tls_with(app.path(), data.path(), &acme_toml(&acme.directory_url()), &args, &env);
    let https = SocketAddr::new(LOOPBACK.parse::<IpAddr>().unwrap(), u16::try_from(ready["tls"]["port"].as_u64().unwrap()).unwrap());
    acme.route("a.test", Some(https), None);
    acme.route("mail.a.test", Some(https), None);
    renewed(&mut log, "mail.a.test").await;
    let issued: Vec<_> = acme.issued().into_iter().filter(|leaf| leaf.name == "mail.a.test").collect();
    assert_eq!(issued.len(), 1, "the static name gets one certificate");

    let port = port_of(&ready, "fbtest.secure");
    let tls = handshake(started(port).await, "mail.a.test", false, &acme.issuing_root()).await.expect("a handshake");
    assert_eq!(serial_of(&tls), issued[0].serial, "the default name of the listener is the static name");
}

/// E5: the throttle of class L reaches the listener of a package. With the test limit 2 (`--test-listen-limit`), the third
/// connection from `127.0.0.1` reads no byte; the two before it are served.
#[tokio::test]
async fn class_l_refuses_a_flood() {
    let app = app_with(&["fbtest"]);
    let (dir, data) = (private_dir(), private_dir());
    let (toml, _root) = files_deployment(dir.path(), &["a.test"]);
    let args = ["--set", SECURE_BIND, "--test-listen-limit", "2"];
    let (_server, ready, _log) = serve_tls_with(app.path(), data.path(), &toml, &args, &[TOKEN_ENV]);
    let port = port_of(&ready, "fbtest.secure");
    let mut admitted = Vec::new();
    for _ in 0..2 {
        let mut tcp = guard(TcpStream::connect((LOOPBACK, port))).await.expect("a connection");
        assert_eq!(ask(&mut tcp, "WHO").await, "plain", "a connection below the limit is served");
        admitted.push(tcp);
    }
    let mut third = guard(TcpStream::connect((LOOPBACK, port))).await.expect("the kernel takes the connection");
    // A write after the close can fail: the refusal is the empty read below.
    let _ = third.write_all(b"WHO\r\n").await;
    // One read: the end of the stream (0) or a reset is the refusal; a served connection reads its answer `plain`.
    let mut bytes = [0_u8; 64];
    let read = guard(third.read(&mut bytes)).await.unwrap_or(0);
    assert_eq!(read, 0, "the third connection reads no byte: {:?}", String::from_utf8_lossy(&bytes[..read]));
}

/// The `package.json` of the dev fixture with `fbtest`.
const FBTEST_PACKAGE_JSON: &str =
    r#"{ "name": "fixture-dev", "private": true, "version": "0.0.0", "type": "module", "ferrobase": { "packages": ["fbtest"] } }"#;

/// E6 (ruling 22): `dev` binds a listener with a TLS mode in the `/plain` form, with the mode `Plain` and no TLS: the
/// session holds `fbtest.secure`, `WHO` is `plain` and `STARTTLS` is refused (`can_start_tls` is false).
#[tokio::test]
async fn dev_binds_plain() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = private_dir();
    let env_file = dir.path().join("token.env");
    std::fs::write(&env_file, "FERROBASE_PKG_FBTEST_TOKEN=t1\n").unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let added = [("package.json", FBTEST_PACKAGE_JSON)];
    let h = dev::Harness::start(&dev::repo().join("e2e/fixture-dev"), &added, |options| {
        options.settings.auth.env_file = Some(env_file.clone());
        options.settings.auth.set.push(("listeners.bind".to_string(), "fbtest.secure=127.0.0.1:0/plain".to_string()));
    })
    .await;
    let port = h.listeners.lock().unwrap().ports().get("fbtest.secure").copied().expect("the session holds fbtest.secure");
    let mut tcp = guard(TcpStream::connect((LOOPBACK, port))).await.expect("a connection");
    assert_eq!(ask(&mut tcp, "WHO").await, "plain");
    assert_eq!(ask(&mut tcp, "STARTTLS").await, "502 no tls");
    drop(tcp);
    h.stop().await;
}

/// E7: a package that does not start stops the start with `package_start_failed`, and the TLS service, which started
/// before the packages (ruling 14), ends in order: the line `tls_ended` comes, the process exits with a failure, and no
/// `WARN` line comes after the end.
#[tokio::test]
async fn a_package_start_failure_ends_tls() {
    let app = app_with(&["fbfailprobe"]);
    let (dir, data) = (private_dir(), private_dir());
    let (toml, _root) = files_deployment(dir.path(), &["a.test"]);
    write_private(&data.path().join("ferrobase.toml"), toml.as_bytes());
    let mut command = serve_command_public(app.path(), data.path(), tls::PUBLIC_URL);
    command.env("RUST_LOG", "info");
    let output = exit_output(&mut command);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the start must fail: {stderr}");
    assert!(output.status.code().is_some(), "the process exits, with no signal: {:?}", output.status);
    assert!(stderr.contains("package_start_failed") && stderr.contains("fbfailprobe"), "{stderr}");
    let lines: Vec<&str> = stderr.lines().collect();
    let ended = lines.iter().position(|line| line.contains("tls_ended")).unwrap_or_else(|| panic!("no tls_ended line: {stderr}"));
    let after: Vec<&&str> = lines[ended..].iter().filter(|line| line.contains("WARN")).collect();
    assert!(after.is_empty(), "no warning after the end of TLS: {after:?}");
}
