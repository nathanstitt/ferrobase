//! Tests of the mail TLS configuration (mail-1a, Task 2): the ALPN rule, the default name, the unknown name, the change
//! of a certificate and of the names, and the facts of a session. Each handshake runs in process over a `duplex` pair.
#[expect(dead_code, reason = "this test uses a part of the helpers that the tests of the listener share")]
mod common;

use std::sync::Arc;

use common::{LEAF_KEY_PEM, client_config, guard, self_signed, serial_of};
use ferrobase_tls::certified::{Certified, key_from_pem, parse_chain_and_key};
use ferrobase_tls::listener::server_config;
use ferrobase_tls::mail::{MailTls, TlsInfo};
use ferrobase_tls::resolver::{ACME_TLS_ALPN, CertResolver};
use rustls::ServerConfig;
use rustls_pki_types::ServerName;
use tokio::io::DuplexStream;
use tokio_rustls::{TlsAcceptor, TlsConnector, client, server};

const NOT_BEFORE: i64 = 1_600_000_000;
const NOT_AFTER: i64 = 4_000_000_000;

/// A certificate of the fixed key for `name`; the serial tells the certificates apart.
fn certified(name: &str, serial: u64) -> Certified {
    let pem = self_signed(&[name], NOT_BEFORE, NOT_AFTER, serial, LEAF_KEY_PEM);
    let key = key_from_pem(LEAF_KEY_PEM.as_bytes()).expect("a key");
    parse_chain_and_key(pem.as_bytes(), key).expect("a chain")
}

/// `a.test` (serial 1) and `b.test` (serial 2).
fn resolver() -> CertResolver {
    let resolver = CertResolver::new(vec!["a.test".to_owned(), "b.test".to_owned()]);
    assert!(resolver.set("a.test", certified("a.test", 1)));
    assert!(resolver.set("b.test", certified("b.test", 2)));
    resolver
}

/// Both ends of a finished handshake.
struct Session {
    client: client::TlsStream<DuplexStream>,
    server: server::TlsStream<DuplexStream>,
}

impl Session {
    /// The serial of the leaf that the client got.
    fn serial(&self) -> Vec<u8> {
        let chain = self.client.get_ref().1.peer_certificates().expect("a chain");
        serial_of(chain.first().expect("a leaf").as_ref())
    }
}

/// The serial as the test writes it.
fn serial(value: u8) -> Vec<u8> {
    vec![value]
}

/// A handshake with `config` for a client that sends `sni` (no server name for `None`) and offers `alpn`. `None` when
/// the handshake fails.
async fn handshake(config: Arc<ServerConfig>, sni: Option<&str>, alpn: &[&[u8]]) -> Option<Session> {
    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let name = match sni {
        Some(name) => ServerName::try_from(name.to_owned()).expect("a name"),
        // A client sends no server name for an address.
        None => ServerName::try_from("127.0.0.1").expect("an address"),
    };
    let connector = TlsConnector::from(client_config(alpn));
    let acceptor = TlsAcceptor::from(config);
    let (client, server) = guard(async { tokio::join!(connector.connect(name, client_end), acceptor.accept(server_end)) }).await;
    Some(Session { client: client.ok()?, server: server.ok()? })
}

/// A handshake with the mail configuration `tls`.
async fn mail(tls: &MailTls, sni: Option<&str>, alpn: &[&[u8]]) -> Option<Session> {
    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let name = match sni {
        Some(name) => ServerName::try_from(name.to_owned()).expect("a name"),
        None => ServerName::try_from("127.0.0.1").expect("an address"),
    };
    let connector = TlsConnector::from(client_config(alpn));
    let acceptor = tls.acceptor();
    let (client, server) = guard(async { tokio::join!(connector.connect(name, client_end), acceptor.accept(server_end)) }).await;
    Some(Session { client: client.ok()?, server: server.ok()? })
}

#[tokio::test]
async fn no_alpn_and_no_validation_certificate() {
    let resolver = resolver();
    resolver.put_challenge("a.test", certified("a.test", 99).key);
    let tls = MailTls::new(resolver.clone(), "a.test").expect("config");

    let session = mail(&tls, Some("a.test"), &[ACME_TLS_ALPN]).await.expect("a handshake");
    assert_eq!(session.serial(), serial(1), "the normal certificate, not the validation one");
    assert_eq!(session.client.get_ref().1.alpn_protocol(), None);
    assert_eq!(session.server.get_ref().1.alpn_protocol(), None);

    // The twin: the HTTPS configuration gives the validation certificate to the same client.
    let https = handshake(server_config(resolver).expect("config"), Some("a.test"), &[ACME_TLS_ALPN]).await.expect("a handshake");
    assert_eq!(https.serial(), serial(99));
    assert_eq!(https.client.get_ref().1.alpn_protocol(), Some(ACME_TLS_ALPN));
}

#[tokio::test]
async fn no_sni_gives_the_default_name() {
    let resolver = resolver();
    let tls = MailTls::new(resolver.clone(), "b.test").expect("config");
    let session = mail(&tls, None, &[]).await.expect("a handshake");
    assert_eq!(session.serial(), serial(2));
    assert_eq!(session.server.get_ref().1.server_name(), None);

    // The twin: the core resolver gives the first name.
    let https = handshake(server_config(resolver).expect("config"), None, &[]).await.expect("a handshake");
    assert_eq!(https.serial(), serial(1));
}

#[tokio::test]
async fn an_unknown_name_aborts() {
    let tls = MailTls::new(resolver(), "a.test").expect("config");
    assert!(mail(&tls, Some("c.test"), &[]).await.is_none(), "no certificate for an unknown name");
    // The twins: a managed name passes, also in another case and with the root dot.
    assert_eq!(mail(&tls, Some("b.test"), &[]).await.expect("a handshake").serial(), serial(2));
    assert_eq!(mail(&tls, Some("B.TEST."), &[]).await.expect("a handshake").serial(), serial(2));
}

#[tokio::test]
async fn a_renewal_reaches_the_next_handshake() {
    let resolver = resolver();
    let tls = MailTls::new(resolver.clone(), "a.test").expect("config");
    let first = mail(&tls, Some("a.test"), &[]).await.expect("a handshake");
    assert_eq!(first.serial(), serial(1));

    assert!(resolver.set("a.test", certified("a.test", 3)));
    let second = mail(&tls, Some("a.test"), &[]).await.expect("a handshake");
    assert_eq!(second.serial(), serial(3));
    assert_eq!(first.serial(), serial(1), "an open session keeps its certificate");
}

#[tokio::test]
async fn added_and_removed_names() {
    let resolver = resolver();
    let tls = MailTls::new(resolver.clone(), "a.test").expect("config");

    assert!(resolver.add("d.test"));
    assert!(!resolver.add("D.TEST."), "a name that is managed is not added again");
    assert!(resolver.manages("d.test"));
    assert!(mail(&tls, Some("d.test"), &[]).await.is_none(), "a new name has no certificate yet");
    assert!(resolver.set("d.test", certified("d.test", 4)));
    assert_eq!(mail(&tls, Some("d.test"), &[]).await.expect("a handshake").serial(), serial(4));
    assert_eq!(resolver.names(), ["a.test", "b.test", "d.test"]);

    resolver.put_challenge("d.test", certified("d.test", 98).key);
    assert!(resolver.remove("d.test"));
    assert!(!resolver.remove("d.test"), "a name that is not managed is not removed");
    let https = server_config(resolver.clone()).expect("config");
    assert!(handshake(https, Some("d.test"), &[ACME_TLS_ALPN]).await.is_none(), "a removed name keeps no validation certificate");
    assert!(!resolver.manages("d.test"));
    assert!(!resolver.set("d.test", certified("d.test", 5)));
    assert!(mail(&tls, Some("d.test"), &[]).await.is_none());
    assert_eq!(mail(&tls, Some("a.test"), &[]).await.expect("a handshake").serial(), serial(1));
    assert_eq!(mail(&tls, Some("b.test"), &[]).await.expect("a handshake").serial(), serial(2));
    assert_eq!(resolver.names(), ["a.test", "b.test"]);
}

#[tokio::test]
async fn tls_info_names_the_session() {
    let tls = MailTls::new(resolver(), "a.test").expect("config");
    let session = mail(&tls, Some("b.test"), &[]).await.expect("a handshake");
    let info = TlsInfo::of(session.server.get_ref().1);
    let suite = session.client.get_ref().1.negotiated_cipher_suite().expect("a suite").suite().as_str().expect("a name");
    assert_eq!(info.server_name.as_deref(), Some("b.test"));
    assert_eq!(info.version, "TLSv1_3");
    assert_eq!(info.cipher_suite, suite);
    assert!(!info.cipher_suite.is_empty());

    let bare = mail(&tls, None, &[]).await.expect("a handshake");
    assert_eq!(TlsInfo::of(bare.server.get_ref().1).server_name, None);
}
