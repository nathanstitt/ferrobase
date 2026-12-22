//! The TLS listeners of `serve` (plan 1e-8, Task 8, a security task): the real binary with `tls.mode` files and acme.
//! V1 and V2 are the first tests that reach `serve` from a peer that is not loopback (ruling 26); the in-process twins in
//! `src/tls_service.rs` prove the same paths on a host that has no such address.
//!
//! The head limit of `serve` is 30 s of real time, so the cut of a slow head is proved in process, with a limit of zero
//! (`src/tls_service.rs`). The ACME server runs in this process; the child reaches it through `tls.acme.directory` and
//! `--test-acme-root`. Its order is already at the challenge when the test routes the name, and the owned client of the
//! child gives an exchange 30 s of real time: the route comes at once after the ready line.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. A test waits on a ready
//! line, an answer, a stderr line, an exit or a count of the ACME server. `HANG_GUARD` is a failure path only. A data
//! directory is private (0700) and a key, certificate or configuration file has mode 0600.
use crate::common;
use crate::tls;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use ferrobase_data::SystemClock;
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_tls::test_acme::AcmeServer;
use reqwest::header::{LOCATION, STRICT_TRANSPORT_SECURITY};
use tls::{PUBLIC_URL, connect_tls, files, files_toml, host_address, plain_client, serve_example, served_serial, test_ca, write_private};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use common::{EXAMPLE, exit_output, serve_command_public};

const HSTS: &str = "max-age=31536000";
/// A public route of auth that needs no session: over plain HTTP to a peer that is not loopback the plain HTTP rule
/// refuses it.
const OPEN_ROUTE: &str = "/api/auth/config";

fn port_of(value: &serde_json::Value) -> u16 {
    u16::try_from(value.as_u64().expect("a port")).expect("a port of 16 bits")
}

async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the step ended within HANG_GUARD")
}

fn serial_of(leaf: &[u8]) -> Vec<u8> {
    let (_, certificate) = x509_parser::parse_x509_certificate(leaf).expect("a leaf that parses");
    certificate.raw_serial().to_vec()
}

/// B9: the host has an address that is not loopback and not unspecified. The helper panics with the need otherwise.
#[test]
fn b9_the_host_has_an_outside_address() {
    let address = host_address();
    assert!(!address.is_loopback() && !address.is_unspecified(), "{address}");
    eprintln!("b9: the address of the host that is not loopback is {address}");
}

/// V1: a peer that is not loopback reaches `serve` over TLS. The route of auth that plain HTTP refuses to such a peer
/// answers 200 over TLS (the marker), with HSTS, and the connection is HTTP/1.1 although the client offers `h2` first.
/// The loopback listener carries HSTS too when TLS is on.
#[tokio::test]
async fn a_peer_that_is_not_loopback_reaches_serve_over_tls() {
    let host = host_address();
    let ca = test_ca();
    let dir = ferrobase_testlog::private_tempdir();
    let data = ferrobase_testlog::private_tempdir();
    let (cert, key) = files(dir.path(), &ca.leaf(&["a.test"], 1));
    let (server, ready, _log) = serve_example(data.path(), &files_toml(&cert, &key, host), &[]);
    let tls_port = port_of(&ready["tls"]["port"]);
    assert!(ready["tls"]["httpPort"].is_null(), "files mode has no port 80 listener: {ready}");
    let address = SocketAddr::new(host, tls_port);

    let client = tls::https_client(&ca.root, "a.test", address, Some(host));
    let answer = guard(client.get(format!("https://a.test:{tls_port}{OPEN_ROUTE}")).send()).await.expect("an answer over TLS");
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.version(), reqwest::Version::HTTP_11);
    assert_eq!(answer.headers().get(STRICT_TRANSPORT_SECURITY).and_then(|value| value.to_str().ok()), Some(HSTS));

    let loopback = guard(plain_client(None).get(format!("{}{OPEN_ROUTE}", server.url)).send()).await.expect("an answer on loopback");
    assert_eq!(loopback.status(), 200);
    assert_eq!(
        loopback.headers().get(STRICT_TRANSPORT_SECURITY).and_then(|value| value.to_str().ok()),
        Some(HSTS),
        "with TLS on, the loopback listener carries HSTS"
    );
}

/// V1, the twin: with `tls.mode` off the same deployment binds loopback only: a connect to the host address on the port of
/// `http.port` is refused. V7: no `tls` member in the ready line, no HSTS on an answer, and no `tls_keys_unused` line; a
/// `tls.*` key beside the mode off gives that line.
#[tokio::test]
async fn tls_off_changes_nothing() {
    let host = host_address();
    let data = ferrobase_testlog::private_tempdir();
    let (server, ready, mut log) = serve_example(data.path(), "", &[]);
    assert!(ready.get("tls").is_none(), "{ready}");
    // The warning of an unused key comes in `start`, before the "listening" line: once that line is read, absence means it.
    log.wait_for("listening").await;
    let port = server.port();
    let refused = guard(tokio::net::TcpStream::connect((host, port))).await.expect_err("nothing listens on the host address");
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused, "{refused}");
    let answer = guard(plain_client(None).get(format!("{}{OPEN_ROUTE}", server.url)).send()).await.expect("an answer on loopback");
    assert_eq!(answer.status(), 200);
    assert!(answer.headers().get(STRICT_TRANSPORT_SECURITY).is_none(), "no HSTS with TLS off");
    assert!(!log.text().contains("tls_keys_unused"), "{}", log.text());
}

/// A `tls.*` key beside `tls.mode = off` gives one `tls_keys_unused` warning, and still no TLS listener.
#[tokio::test]
async fn a_tls_key_with_the_mode_off_warns() {
    let data = ferrobase_testlog::private_tempdir();
    let (_server, ready, mut log) = serve_example(data.path(), "tls.port = 8443\n", &[]);
    assert!(ready.get("tls").is_none(), "{ready}");
    let line = log.wait_for("tls_keys_unused").await;
    assert!(line.to_ascii_lowercase().contains("warn"), "{line}");
}

fn acme_toml(directory: &str, challenge: &str, bind: IpAddr, extra: &str) -> String {
    format!(
        "tls.mode = \"acme\"\ntls.port = 0\ntls.bind = [\"{bind}\"]\ntls.domains = [\"a.test\"]\ntls.acme.directory = \"{directory}\"\ntls.acme.challenge = \"{challenge}\"\n{extra}"
    )
}

/// The file of the roots of the ACME server, for `--test-acme-root`.
fn root_file(dir: &std::path::Path, acme: &AcmeServer) -> String {
    let path = dir.join("acme-root.pem");
    write_private(&path, acme.directory_root_pem().as_bytes());
    path.to_str().unwrap().to_owned()
}

/// V2: with HTTP-01, port 80 (`tls.httpPort`) answers a peer that is not loopback: the certificate is issued and served,
/// a session route from that peer is 403 `insecure_transport` with no `Location`, any other path is 308 to HTTPS, and the
/// challenge path of a token that is not live is 404. Each answer carries HSTS.
#[tokio::test]
async fn port_80_from_an_outside_peer() {
    let host = host_address();
    let acme = AcmeServer::start(Arc::new(SystemClock)).await;
    let dir = ferrobase_testlog::private_tempdir();
    let data = ferrobase_testlog::private_tempdir();
    let toml = acme_toml(&acme.directory_url(), "http-01", host, "tls.httpPort = 0\n");
    let (_server, ready, mut log) = serve_example(data.path(), &toml, &["--test-acme-root", &root_file(dir.path(), &acme)]);
    let (tls_port, http_port) = (port_of(&ready["tls"]["port"]), port_of(&ready["tls"]["httpPort"]));
    acme.route("a.test", None, Some(SocketAddr::new(host, http_port)));
    let mut issued = acme.issued_count();
    guard(issued.wait_for(|count| *count >= 1)).await.expect("the ACME server issues a certificate");
    log.wait_for("tls_renewed").await;
    let issued = acme.issued();
    assert_eq!(issued.len(), 1);

    let served = served_serial(SocketAddr::new(host, tls_port), "a.test", &acme.issuing_root()).await;
    assert_eq!(served, issued[0].serial, "the TLS listener serves the issued leaf");
    let client = tls::https_client(&acme.issuing_root(), "a.test", SocketAddr::new(host, tls_port), Some(host));
    let page = guard(client.get(format!("https://a.test:{tls_port}/")).send()).await.expect("an answer over TLS");
    assert_eq!(page.headers().get(STRICT_TRANSPORT_SECURITY).and_then(|value| value.to_str().ok()), Some(HSTS));

    let plain = plain_client(Some(host));
    let base = format!("http://{host}:{http_port}");
    let refused = guard(plain.get(format!("{base}{OPEN_ROUTE}")).header("host", "a.test").send()).await.expect("an answer on port 80");
    assert_eq!(refused.status(), 403);
    assert!(refused.headers().get(LOCATION).is_none(), "a refusal is never a redirect");
    assert_eq!(refused.headers().get(STRICT_TRANSPORT_SECURITY).and_then(|value| value.to_str().ok()), Some(HSTS));
    let body: serde_json::Value = refused.json().await.unwrap();
    assert_eq!(body["error"]["code"], "insecure_transport", "{body}");

    let redirect = guard(plain.get(format!("{base}/")).header("host", "a.test").send()).await.expect("an answer on port 80");
    assert_eq!(redirect.status(), 308);
    let target = format!("https://a.test:{tls_port}/");
    assert_eq!(redirect.headers().get(LOCATION).and_then(|value| value.to_str().ok()), Some(target.as_str()));

    let unknown = guard(plain.get(format!("{base}/.well-known/acme-challenge/not-a-live-token")).send()).await.expect("an answer");
    assert_eq!(unknown.status(), 404);
}

/// The key column of the `_tls_certs` row of `a.test`, read with a read-only connection.
fn stored_key(data: &std::path::Path) -> Vec<u8> {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row("SELECT key FROM _tls_certs WHERE name = 'a.test'", [], |row| row.get(0)).expect("the row of a.test exists")
}

fn public_key_of(leaf: &[u8]) -> Vec<u8> {
    let (_, certificate) = x509_parser::parse_x509_certificate(leaf).expect("a leaf that parses");
    certificate.public_key().subject_public_key.data.to_vec()
}

/// V3: TLS-ALPN-01 through `serve`: the certificate is issued and served; the key is stored sealed (the column is not the
/// PKCS #8 of the served key); a restart of the same data directory serves the stored certificate with no new order.
#[tokio::test]
async fn tls_alpn_01_through_serve() {
    let loopback: IpAddr = "127.0.0.1".parse().unwrap();
    let acme = AcmeServer::start(Arc::new(SystemClock)).await;
    let dir = ferrobase_testlog::private_tempdir();
    let data = ferrobase_testlog::private_tempdir();
    let toml = acme_toml(&acme.directory_url(), "tls-alpn-01", loopback, "");
    let args = ["--test-acme-root", &root_file(dir.path(), &acme)];
    let (server, ready, mut log) = serve_example(data.path(), &toml, &args);
    assert!(ready["tls"]["httpPort"].is_null(), "TLS-ALPN-01 has no port 80 listener: {ready}");
    let tls_port = port_of(&ready["tls"]["port"]);
    acme.route("a.test", Some(SocketAddr::new(loopback, tls_port)), None);
    log.wait_for("tls_renewed").await;
    let issued = acme.issued();
    assert_eq!(issued.len(), 1);
    let address = SocketAddr::new(loopback, tls_port);
    let leaf = tls::served_leaf(address, "a.test", &acme.issuing_root()).await;
    assert_eq!(serial_of(&leaf), issued[0].serial);
    drop(server);

    let column = stored_key(data.path());
    assert!(!column.is_empty());
    assert!(rcgen::KeyPair::try_from(column.as_slice()).is_err(), "the key column is not a PKCS #8 key");
    let public = public_key_of(&leaf);
    assert!(!column.windows(public.len()).any(|window| window == public.as_slice()), "the key column holds no part of the served key");

    let (_server, ready, _log) = serve_example(data.path(), &toml, &args);
    let address = SocketAddr::new(loopback, port_of(&ready["tls"]["port"]));
    let again = served_serial(address, "a.test", &acme.issuing_root()).await;
    assert_eq!(again, issued[0].serial, "the restart serves the stored certificate");
    assert_eq!(acme.issued().len(), 1, "the restart orders nothing");
}

/// The text of the answer of an `HTTP/1.1` request on a stream, read to its end (an error ends it too).
async fn read_all<S: tokio::io::AsyncRead + Unpin>(mut stream: S) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        match guard(stream.read(&mut buffer)).await {
            Ok(0) | Err(_) => return bytes,
            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
        }
    }
}

/// V4: the listener speaks HTTP/1.1 only. A client that offers `h2` alone fails the handshake. A client that offers
/// `http/1.1` or no ALPN and writes the preface of HTTP/2 after the handshake gets the end of the stream and no byte of an
/// answer; the twin writes a `GET` and gets 200. The cut of a slow head is proved in process (`src/tls_service.rs`).
#[tokio::test]
async fn the_tls_listener_cuts_http2() {
    let loopback: IpAddr = "127.0.0.1".parse().unwrap();
    let ca = test_ca();
    let dir = ferrobase_testlog::private_tempdir();
    let data = ferrobase_testlog::private_tempdir();
    let (cert, key) = files(dir.path(), &ca.leaf(&["a.test"], 1));
    let (_server, ready, _log) = serve_example(data.path(), &files_toml(&cert, &key, loopback), &[]);
    let address = SocketAddr::new(loopback, port_of(&ready["tls"]["port"]));

    assert!(connect_tls(address, "a.test", &ca.root, &[b"h2"]).await.is_err(), "a client with ALPN h2 alone has no handshake");

    for alpn in [&[b"http/1.1".as_slice()][..], &[][..]] {
        let mut stream = connect_tls(address, "a.test", &ca.root, alpn).await.expect("a handshake");
        stream.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").await.unwrap();
        let answer = read_all(stream).await;
        assert!(answer.is_empty(), "the preface of HTTP/2 gets no answer for ALPN {alpn:?}: {answer:?}");

        let mut stream = connect_tls(address, "a.test", &ca.root, alpn).await.expect("a handshake");
        stream.write_all(format!("GET {OPEN_ROUTE} HTTP/1.1\r\nHost: a.test\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let answer = String::from_utf8_lossy(&read_all(stream).await).into_owned();
        assert!(answer.starts_with("HTTP/1.1 200"), "the twin gets 200 for ALPN {alpn:?}: {answer}");
    }
}

/// V5: the files mode refuses a key file that the group can read (the path and the rule on stderr, no ready line), and a
/// certificate of another name; the twin with the right file and mode starts.
#[tokio::test]
async fn files_mode_refuses_bad_files_at_start() {
    let loopback: IpAddr = "127.0.0.1".parse().unwrap();
    let ca = test_ca();
    let dir = ferrobase_testlog::private_tempdir();
    let data = ferrobase_testlog::private_tempdir();
    let (cert, key) = files(dir.path(), &ca.leaf(&["a.test"], 1));
    write_private(&data.path().join("ferrobase.toml"), files_toml(&cert, &key, loopback).as_bytes());
    let run = |data: &std::path::Path| {
        exit_output(serve_command_public(std::path::Path::new(EXAMPLE), data, PUBLIC_URL).arg("--test-held-limits"))
    };

    std::fs::set_permissions(&key, std::os::unix::fs::PermissionsExt::from_mode(0o640)).unwrap();
    let output = run(data.path());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {:?}", output.stdout);
    assert!(stderr.contains(key.to_str().unwrap()), "the path of the key file: {stderr}");
    assert!(stderr.contains("the group and others must have no access"), "{stderr}");

    std::fs::set_permissions(&key, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let other = ferrobase_testlog::private_tempdir();
    let (other_cert, other_key) = files(other.path(), &ca.leaf(&["b.test"], 2));
    write_private(&data.path().join("ferrobase.toml"), files_toml(&other_cert, &other_key, loopback).as_bytes());
    let output = run(data.path());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && output.stdout.is_empty(), "{stderr}");
    assert!(stderr.contains("does not name a.test"), "{stderr}");

    let (_server, ready, _log) = serve_example(data.path(), &files_toml(&cert, &key, loopback), &[]);
    assert!(ready["tls"]["port"].is_u64(), "the twin starts: {ready}");
}

/// A port that is in use stops the start, and the message names the address and the key that chose the port (`tls.port`,
/// or `tls.httpPort` for the listener of port 80). No ready line comes. The twin with a free port starts.
#[tokio::test]
async fn a_bind_failure_names_the_address_and_the_key() {
    let loopback: IpAddr = "127.0.0.1".parse().unwrap();
    let ca = test_ca();
    let dir = ferrobase_testlog::private_tempdir();
    let (cert, key) = files(dir.path(), &ca.leaf(&["a.test"], 1));
    let taken = std::net::TcpListener::bind((loopback, 0)).expect("a port");
    let port = taken.local_addr().unwrap().port();
    let free = std::net::TcpListener::bind((loopback, 0)).expect("a port").local_addr().unwrap().port();

    let cases = [
        (files_toml(&cert, &key, loopback).replace("tls.port = 0", &format!("tls.port = {port}")), "tls.port"),
        (acme_toml("https://acme.invalid/directory", "http-01", loopback, &format!("tls.httpPort = {port}\n")), "tls.httpPort"),
    ];
    for (toml, want) in cases {
        let data = ferrobase_testlog::private_tempdir();
        write_private(&data.path().join("ferrobase.toml"), toml.as_bytes());
        let output = exit_output(serve_command_public(std::path::Path::new(EXAMPLE), data.path(), PUBLIC_URL).arg("--test-held-limits"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && output.stdout.is_empty(), "{stderr}");
        assert!(stderr.contains(&format!("{loopback}:{port}")), "the address: {stderr}");
        assert!(stderr.contains(want), "the key {want}: {stderr}");
    }

    let data = ferrobase_testlog::private_tempdir();
    let toml = files_toml(&cert, &key, loopback).replace("tls.port = 0", &format!("tls.port = {free}"));
    let (_server, ready, _log) = serve_example(data.path(), &toml, &[]);
    assert_eq!(port_of(&ready["tls"]["port"]), free, "the twin starts: {ready}");
}

/// V6: SIGHUP reads the two files again: after a new pair is written and the signal is sent, a new handshake gets the new
/// serial.
#[tokio::test]
async fn files_mode_reloads_at_sighup() {
    let loopback: IpAddr = "127.0.0.1".parse().unwrap();
    let ca = test_ca();
    let dir = ferrobase_testlog::private_tempdir();
    let data = ferrobase_testlog::private_tempdir();
    let (cert, key) = files(dir.path(), &ca.leaf(&["a.test"], 1));
    let (server, ready, mut log) = serve_example(data.path(), &files_toml(&cert, &key, loopback), &[]);
    let address = SocketAddr::new(loopback, port_of(&ready["tls"]["port"]));
    assert_eq!(served_serial(address, "a.test", &ca.root).await, vec![1]);

    let renewed = ca.leaf(&["a.test"], 2);
    write_private(&cert, renewed.chain_pem.as_bytes());
    write_private(&key, renewed.key_pem.as_bytes());
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(i32::try_from(server.child.id()).unwrap()), nix::sys::signal::Signal::SIGHUP)
        .unwrap();
    log.wait_for("tls_files_reloaded").await;
    assert_eq!(served_serial(address, "a.test", &ca.root).await, vec![2]);
}
