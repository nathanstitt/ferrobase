//! Tests of the parse of a chain and a key, the renewal time and the names a leaf covers (part 1e-8, Task 1).
use ferrobase_tls::TlsError;
use ferrobase_tls::certified::{covers, key_from_pem, parse_chain_and_key, renew_at};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use time::OffsetDateTime;

const DAY_MS: i64 = 86_400_000;

/// A fixed SEC1 key of a test (made once with `openssl ecparam`); it signs nothing.
const SEC1_PEM: &str = "-----BEGIN EC PRIVATE KEY-----
MHcCAQEEINuZDxXD3o164b0dHJRo5ZbMsBWwMZUL3CslRVr3yYpgoAoGCCqGSM49
AwEHoUQDQgAEj17icbFDSib65/YkIMJDnVZ/xyTf04Bbk+4b/lYQnM/IAW7MdUkc
Col90xLBFSCiVVHGVQU1DYQt5i6eKhvIJg==
-----END EC PRIVATE KEY-----
";

/// Fixed keys of the tests, made once with `openssl genpkey`; they guard nothing.
const CA_KEY_PEM: &str = include_str!("fixtures/test-only-ca.pem");
const LEAF_KEY_PEM: &str = include_str!("fixtures/test-only-leaf.pem");
const OTHER_KEY_PEM: &str = include_str!("fixtures/test-only-other.pem");

struct Issued {
    chain_pem: String,
    leaf_der: CertificateDer<'static>,
    key_pem: String,
    key_der: Vec<u8>,
}

fn at(seconds: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(seconds).expect("a time in range")
}

/// A leaf of a CA of the test; the chain text is the leaf then the CA.
fn issue(names: &[&str], leaf_pem: &str, not_before: i64, not_after: i64) -> Issued {
    let ca_key = KeyPair::from_pem(CA_KEY_PEM).expect("ca key");
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(DnType::CommonName, "test ca");
    let ca = ca_params.self_signed(&ca_key).expect("ca cert");
    let issuer = Issuer::new(ca_params, ca_key);

    let leaf_key = KeyPair::from_pem(leaf_pem).expect("leaf key");
    let mut params = CertificateParams::new(names.iter().map(ToString::to_string).collect::<Vec<_>>()).expect("params");
    params.not_before = at(not_before);
    params.not_after = at(not_after);
    let leaf = params.signed_by(&leaf_key, &issuer).expect("leaf cert");
    Issued {
        chain_pem: format!("{}{}", leaf.pem(), ca.pem()),
        leaf_der: leaf.der().clone(),
        key_pem: leaf_key.serialize_pem(),
        key_der: leaf_key.serialize_der(),
    }
}

fn pkcs8(der: &[u8]) -> PrivateKeyDer<'static> {
    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der.to_vec()))
}

#[test]
fn a_chain_and_its_key_parse() {
    let issued = issue(&["a.example.com"], LEAF_KEY_PEM, 1_000_000, 1_000_000 + 90 * 86_400);
    let certified = parse_chain_and_key(issued.chain_pem.as_bytes(), pkcs8(&issued.key_der)).expect("parses");
    assert_eq!(certified.key.cert.len(), 2, "the leaf and the CA");
    assert_eq!(certified.key.cert[0], issued.leaf_der);
    assert_eq!(certified.not_before_ms, 1_000_000 * 1000);
    assert_eq!(certified.not_after_ms, (1_000_000 + 90 * 86_400) * 1000);
    assert!(certified.key.keys_match().is_ok());
}

#[test]
fn faults_are_refused() {
    let issued = issue(&["a.example.com"], LEAF_KEY_PEM, 1_000_000, 2_000_000);
    let other = issue(&["b.example.com"], OTHER_KEY_PEM, 1_000_000, 2_000_000);
    let good = parse_chain_and_key(issued.chain_pem.as_bytes(), pkcs8(&issued.key_der)).expect("parses");
    let cut = &issued.chain_pem[..issued.chain_pem.len() / 3];
    // A key that is fixed bytes: the tests use no random input of their own.
    let junk = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(vec![0x5a; 64]));

    let mut errors = vec![
        (parse_chain_and_key(b"", pkcs8(&issued.key_der)), TlsError::Chain),
        (parse_chain_and_key(b"no block here\n", pkcs8(&issued.key_der)), TlsError::Chain),
        (parse_chain_and_key(cut.as_bytes(), pkcs8(&issued.key_der)), TlsError::Chain),
        (parse_chain_and_key(issued.chain_pem.as_bytes(), pkcs8(&other.key_der)), TlsError::KeyMismatch),
        (parse_chain_and_key(issued.chain_pem.as_bytes(), junk), TlsError::Key),
    ];
    for (result, want) in errors.drain(..) {
        let error = result.expect_err("a fault is refused");
        assert_eq!(error, want);
        let text = format!("{error} {error:?}");
        for secret in [&issued.key_pem, &other.key_pem] {
            let body: String = secret.lines().filter(|l| !l.starts_with("-----")).collect();
            assert!(!text.contains(&body), "an error holds key bytes");
        }
    }

    // The twin: the same chain and its own key pass.
    let debug = format!("{good:?}");
    let body: String = issued.key_pem.lines().filter(|l| !l.starts_with("-----")).collect();
    assert!(!debug.contains(&body));
    assert!(!debug.contains(&format!("{:?}", issued.key_der)));
}

#[test]
fn the_renewal_time() {
    assert_eq!(renew_at(0, 90 * DAY_MS), 60 * DAY_MS);
    assert_eq!(renew_at(10, 10), 10);
    assert_eq!(renew_at(20, 10), 10, "a bad order never goes past not_after");
    // The life saturates at `i64::MAX`; a third of it is left before `not_after`.
    assert_eq!(renew_at(i64::MIN, i64::MAX), i64::MAX - i64::MAX / 3);
}

#[test]
fn covers_names_and_one_label_wildcards() {
    let issued = issue(&["a.example.com", "*.b.example.com"], LEAF_KEY_PEM, 1_000_000, 2_000_000);
    let leaf = &issued.leaf_der;
    for name in ["a.example.com", "A.Example.com", "x.b.example.com"] {
        assert!(covers(leaf, name).expect("parses"), "{name} is covered");
    }
    for name in ["b.example.com", "y.x.b.example.com", "example.com", "c.example.com"] {
        assert!(!covers(leaf, name).expect("parses"), "{name} is not covered");
    }
    // A name with a `*` is never a name of a client: the wildcard SAN does not cover its own text.
    for name in ["*.b.example.com", "x*.b.example.com", "*"] {
        assert!(!covers(leaf, name).expect("parses"), "{name} has a wildcard and is not covered");
    }
}

/// An IP name is matched against the IP SANs of the leaf; a DNS name never matches an IP SAN, and an IP never matches a
/// DNS SAN of the same text.
#[test]
fn covers_an_ip_name_by_its_ip_san() {
    let ca_key = KeyPair::from_pem(CA_KEY_PEM).expect("ca key");
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = Issuer::new(ca_params, ca_key);
    let leaf_key = KeyPair::from_pem(LEAF_KEY_PEM).expect("leaf key");
    let mut params = CertificateParams::new(vec!["a.example.com".to_owned()]).expect("params");
    params.subject_alt_names.push(rcgen::SanType::IpAddress("192.0.2.7".parse().unwrap()));
    params.subject_alt_names.push(rcgen::SanType::IpAddress("2001:db8::7".parse().unwrap()));
    let leaf = params.signed_by(&leaf_key, &issuer).expect("leaf").der().clone();
    for name in ["192.0.2.7", "2001:db8::7", "2001:0db8:0:0:0:0:0:7"] {
        assert!(covers(&leaf, name).expect("parses"), "{name} is covered");
    }
    for name in ["192.0.2.8", "2001:db8::8", "192.0.2"] {
        assert!(!covers(&leaf, name).expect("parses"), "{name} is not covered");
    }
    let dns_only = issue(&["192.0.2.7.example.com"], LEAF_KEY_PEM, 1_000_000, 2_000_000);
    assert!(!covers(&dns_only.leaf_der, "192.0.2.7").expect("parses"), "no IP SAN, no match");
}

#[test]
fn a_bad_certificate_after_the_leaf_is_refused() {
    let issued = issue(&["a.example.com"], LEAF_KEY_PEM, 1_000_000, 2_000_000);
    let garbage = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    let leaf_only = issued.chain_pem.split_inclusive("-----END CERTIFICATE-----\n").next().expect("the leaf").to_string();
    let chain = format!("{leaf_only}{garbage}");
    assert_eq!(parse_chain_and_key(chain.as_bytes(), pkcs8(&issued.key_der)).expect_err("a garbage certificate"), TlsError::Chain);
    // The twin: the leaf alone, and the leaf with its real CA, parse.
    assert!(parse_chain_and_key(leaf_only.as_bytes(), pkcs8(&issued.key_der)).is_ok());
    assert!(parse_chain_and_key(issued.chain_pem.as_bytes(), pkcs8(&issued.key_der)).is_ok());
}

#[test]
fn key_from_pem_reads_each_form() {
    let issued = issue(&["a.example.com"], LEAF_KEY_PEM, 1_000_000, 2_000_000);
    assert!(matches!(key_from_pem(issued.key_pem.as_bytes()), Ok(PrivateKeyDer::Pkcs8(_))));
    assert!(matches!(key_from_pem(SEC1_PEM.as_bytes()), Ok(PrivateKeyDer::Sec1(_))));
    let mixed = format!("{}{}", issued.chain_pem, issued.key_pem);
    assert!(matches!(key_from_pem(mixed.as_bytes()), Ok(PrivateKeyDer::Pkcs8(_))));
    assert_eq!(key_from_pem(issued.chain_pem.as_bytes()).expect_err("no key"), TlsError::Key);
}
