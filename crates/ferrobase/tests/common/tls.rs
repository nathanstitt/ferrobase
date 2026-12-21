//! The helpers of `tests/tls_serve.rs` (plan 1e-8, Task 8): the address of the host that is not loopback, a CA of the test
//! and the leaves that it signs, the files of the files mode, the clients of TLS, and a `serve` with `tls.*` keys.
//!
//! Test rules: no sleep, no poll with a deadline; a test waits on an answer, a stderr line or an exit. `HANG_GUARD` is a
//! failure path only. A private directory has mode 0700 and a key, certificate or configuration file has mode 0600 (the
//! umask of the Linux build machine is 002).
use std::{
    io::{BufRead as _, BufReader},
    net::{IpAddr, SocketAddr, UdpSocket},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

use ferrobase_client_tls::{Alpn, Roots};
use ferrobase_sync::test_support::HANG_GUARD;
use rcgen::{BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SerialNumber};
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, client::TlsStream};

use crate::common::{EXAMPLE, Server, serve_command_public};

/// The public URL of the TLS deployments of the tests.
pub const PUBLIC_URL: &str = "https://a.test";

/// The address of this host that is not loopback (fact B9, ruling 26): the local address of a UDP socket that is connected
/// to `192.0.2.1:9`. A connect of a UDP socket sends no packet. A host with no such address fails the test, and the test is
/// never skipped.
pub fn host_address() -> IpAddr {
    let socket = UdpSocket::bind("0.0.0.0:0").expect("a UDP socket");
    let connected = socket.connect("192.0.2.1:9");
    let address = socket.local_addr().map(|address| address.ip());
    match (connected, address) {
        (Ok(()), Ok(address)) if !address.is_loopback() && !address.is_unspecified() => address,
        (connected, address) => panic!(
            "this test needs an address of the host that is not loopback (ruling 26): the local address of a UDP socket connected to 192.0.2.1:9 is {address:?} (connect: {connected:?})"
        ),
    }
}

/// A private directory (mode 0700).
pub fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// Writes `bytes` to `path` with mode 0600.
pub fn write_private(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// A certificate chain and its private key.
pub struct Leaf {
    /// The leaf, PEM.
    pub chain_pem: String,
    /// The private key, PKCS #8 PEM.
    pub key_pem: String,
}

/// A CA of the test: it signs the leaves of the files mode, and its root is the trust anchor of the clients.
pub struct TestCa {
    issuer: Issuer<'static, KeyPair>,
    /// The root, DER.
    pub root: CertificateDer<'static>,
}

/// Fixed keys of the tests, made once with `openssl genpkey`; they guard nothing. Every leaf has the same key: the serial
/// tells two leaves apart.
const CA_KEY_PEM: &str = include_str!("../fixtures/tls/test-only-ca.pem");
const LEAF_KEY_PEM: &str = include_str!("../fixtures/tls/test-only-leaf.pem");

/// A new CA on a fixed key (the test checks the serial of a leaf, not the key).
pub fn test_ca() -> TestCa {
    let key = KeyPair::from_pem(CA_KEY_PEM).unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.distinguished_name.push(DnType::CommonName, "ferrobase test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let root = params.self_signed(&key).unwrap().der().clone();
    TestCa { issuer: Issuer::from_ca_cert_der(&root, key).unwrap(), root }
}

impl TestCa {
    /// A leaf for `names` with the serial `serial` (the serial tells two leaves of one name apart).
    pub fn leaf(&self, names: &[&str], serial: u64) -> Leaf {
        let key = KeyPair::from_pem(LEAF_KEY_PEM).unwrap();
        let mut params = CertificateParams::new(names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>()).unwrap();
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.serial_number = Some(SerialNumber::from(serial));
        let certificate = params.signed_by(&key, &self.issuer).unwrap();
        Leaf { chain_pem: certificate.pem(), key_pem: key.serialize_pem() }
    }
}

/// Writes the chain and the key of `leaf` into `dir` (mode 0600 each) and gives their paths.
pub fn files(dir: &Path, leaf: &Leaf) -> (PathBuf, PathBuf) {
    let (cert, key) = (dir.join("chain.pem"), dir.join("key.pem"));
    write_private(&cert, leaf.chain_pem.as_bytes());
    write_private(&key, leaf.key_pem.as_bytes());
    (cert, key)
}

/// The `tls.*` lines of a files deployment of `a.test` on the address `bind` and a free port.
pub fn files_toml(cert: &Path, key: &Path, bind: IpAddr) -> String {
    format!(
        "tls.mode = \"files\"\ntls.port = 0\ntls.bind = [\"{bind}\"]\ntls.domains = [\"a.test\"]\ntls.certFile = \"{}\"\ntls.keyFile = \"{}\"\n",
        cert.display(),
        key.display()
    )
}

/// A client of `https://<name>:<addr.port()>` that reaches `addr`, trusts `root` only, offers ALPN `[h2, http/1.1]`, and
/// follows no redirect. With `local`, its connections come from that address (the peer of the server is not loopback).
pub fn https_client(root: &CertificateDer<'static>, name: &str, addr: SocketAddr, local: Option<IpAddr>) -> reqwest::Client {
    let builder = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).resolve(name, addr);
    let builder = match local {
        Some(local) => builder.local_address(local),
        None => builder,
    };
    ferrobase_client_tls::ring_tls(builder, &Roots::Only(vec![root.clone()]), Alpn::Any).unwrap().build().unwrap()
}

/// A plain HTTP client with no proxy and no redirect; with `local`, its connections come from that address.
pub fn plain_client(local: Option<IpAddr>) -> reqwest::Client {
    let builder = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none());
    let builder = match local {
        Some(local) => builder.local_address(local),
        None => builder,
    };
    ferrobase_client_tls::ring_tls(builder, &Roots::System, Alpn::Http1).unwrap().build().unwrap()
}

/// A handshake with `addr` as `name`, trusting `root` only, offering the ALPN list `alpn`.
pub async fn connect_tls(
    addr: SocketAddr,
    name: &str,
    root: &CertificateDer<'static>,
    alpn: &[&[u8]],
) -> std::io::Result<TlsStream<TcpStream>> {
    let mut config = ferrobase_client_tls::config(&Roots::Only(vec![root.clone()]), Alpn::Http1).expect("a client config");
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    let server_name = ServerName::try_from(name.to_owned()).expect("a name");
    let tcp = TcpStream::connect(addr).await?;
    TlsConnector::from(Arc::new(config)).connect(server_name, tcp).await
}

/// The DER of the leaf that a handshake with `addr` as `name` gets.
pub async fn served_leaf(addr: SocketAddr, name: &str, root: &CertificateDer<'static>) -> Vec<u8> {
    let stream = connect_tls(addr, name, root, &[b"http/1.1"]).await.expect("a handshake");
    let leaf = stream.get_ref().1.peer_certificates().and_then(|chain| chain.first()).expect("a leaf").clone();
    leaf.as_ref().to_vec()
}

/// The serial number of the leaf that a handshake with `addr` as `name` gets.
pub async fn served_serial(addr: SocketAddr, name: &str, root: &CertificateDer<'static>) -> Vec<u8> {
    let leaf = served_leaf(addr, name, root).await;
    let (_, certificate) = x509_parser::parse_x509_certificate(&leaf).expect("a leaf that parses");
    certificate.raw_serial().to_vec()
}

/// The stderr of a server, read to its end by a thread: a test waits for a line.
pub struct StderrLog {
    lines: Arc<std::sync::Mutex<Vec<String>>>,
    wanted: tokio::sync::mpsc::UnboundedReceiver<String>,
}

impl StderrLog {
    /// Waits for the first line that holds `needle`, among the lines that no wait has taken yet. A line that never comes
    /// fails the test after `HANG_GUARD`, with the whole stderr.
    pub async fn wait_for(&mut self, needle: &str) -> String {
        loop {
            match tokio::time::timeout(HANG_GUARD, self.wanted.recv()).await {
                Ok(Some(line)) if line.contains(needle) => return line,
                Ok(Some(_)) => {}
                _ => panic!("no line with {needle:?} on stderr:\n{}", self.text()),
            }
        }
    }

    /// Each line so far.
    pub fn text(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }
}

/// Starts `serve` of `app` on `data` for the public URL [`PUBLIC_URL`] with the keys `toml` in `<data>/ferrobase.toml` (mode
/// 0600) and `args`, `RUST_LOG=info`, and waits for its ready line. A stop (the drop of the server) is SIGTERM.
pub fn serve_tls(app: &Path, data: &Path, toml: &str, args: &[&str]) -> (Server, serde_json::Value, StderrLog) {
    serve_tls_with(app, data, toml, args, &[])
}

/// [`serve_tls`] with the env values `env` (for example the secret that makes a package active).
pub fn serve_tls_with(app: &Path, data: &Path, toml: &str, args: &[&str], env: &[(&str, &str)]) -> (Server, serde_json::Value, StderrLog) {
    write_private(&data.join("ferrobase.toml"), toml.as_bytes());
    let mut command = serve_command_public(app, data, PUBLIC_URL);
    command.arg("--test-held-limits").args(args).env("RUST_LOG", "info");
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (sent, wanted) = tokio::sync::mpsc::unbounded_channel();
    let kept = lines.clone();
    ferrobase_log::spawn_thread(move || {
        for line in stderr.lines() {
            let Ok(line) = line else { break };
            kept.lock().unwrap().push(line.clone());
            // A test that waits for no more lines has dropped the receiver: the line is still kept.
            let _ = sent.send(line);
        }
    });
    let log = StderrLog { lines, wanted };
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value =
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}\nstderr of the server:\n{}", log.text()));
    assert_eq!(ready["event"], "ready", "{ready}");
    let url = ready["url"].as_str().unwrap().to_string();
    (Server { child, url }, ready, log)
}

/// `serve_tls` of the example app.
pub fn serve_example(data: &Path, toml: &str, args: &[&str]) -> (Server, serde_json::Value, StderrLog) {
    serve_tls(Path::new(EXAMPLE), data, toml, args)
}
