//! A certificate chain with its key: the parse, the validity, the renewal time and the names it covers.
use crate::TlsError;
use rustls::sign::CertifiedKey;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use std::sync::Arc;

/// A certificate that the resolver can serve, with its validity in milliseconds.
#[derive(Clone)]
pub struct Certified {
    /// The chain and the signing key.
    pub key: Arc<CertifiedKey>,
    /// Start of the validity of the leaf.
    pub not_before_ms: i64,
    /// End of the validity of the leaf.
    pub not_after_ms: i64,
}

impl std::fmt::Debug for Certified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Certified")
            .field("not_before_ms", &self.not_before_ms)
            .field("not_after_ms", &self.not_after_ms)
            .finish_non_exhaustive()
    }
}

/// Parses a PEM chain (leaf first) and a private key (DER of PKCS #8, SEC1 or PKCS #1), checks that the key matches the
/// leaf, and reads the validity of the leaf.
///
/// # Errors
/// `Chain` (no certificate, a bad PEM, a leaf that does not parse), `Key`, `KeyMismatch`.
pub fn parse_chain_and_key(chain_pem: &[u8], key_der: PrivateKeyDer<'static>) -> Result<Certified, TlsError> {
    let chain = CertificateDer::pem_slice_iter(chain_pem).collect::<Result<Vec<_>, _>>().map_err(|_| TlsError::Chain)?;
    let leaf = chain.first().ok_or(TlsError::Chain)?;
    let (not_before_ms, not_after_ms) = validity(leaf)?;
    // Each certificate is served, so each must parse: a garbage intermediate is a bad chain, not a fault of a client.
    for certificate in chain.iter().skip(1) {
        x509_parser::parse_x509_certificate(certificate).map_err(|_| TlsError::Chain)?;
    }
    // `from_der` checks the pair too; only the kind of the error is kept, never its text.
    let key = CertifiedKey::from_der(chain, key_der, &crate::provider()).map_err(|error| match error {
        rustls::Error::InconsistentKeys(_) => TlsError::KeyMismatch,
        _ => TlsError::Key,
    })?;
    key.keys_match().map_err(|_| TlsError::KeyMismatch)?;
    Ok(Certified { key: Arc::new(key), not_before_ms, not_after_ms })
}

/// The first private key of a PEM text (PKCS #8, SEC1 or PKCS #1).
///
/// # Errors
/// `Key`.
pub fn key_from_pem(pem: &[u8]) -> Result<PrivateKeyDer<'static>, TlsError> {
    PrivateKeyDer::from_pem_slice(pem).map_err(|_| TlsError::Key)
}

/// The validity of the leaf in milliseconds (`not_before`, `not_after`).
///
/// # Errors
/// `Chain` when the leaf does not parse or a time overflows.
pub fn validity(leaf: &CertificateDer<'_>) -> Result<(i64, i64), TlsError> {
    let (_, cert) = x509_parser::parse_x509_certificate(leaf).map_err(|_| TlsError::Chain)?;
    let validity = cert.validity();
    let ms = |seconds: i64| seconds.checked_mul(1000).ok_or(TlsError::Chain);
    Ok((ms(validity.not_before.timestamp())?, ms(validity.not_after.timestamp())?))
}

/// The renewal time: one third of the life left (ruling 16). Saturates; never panics.
#[must_use]
pub fn renew_at(not_before_ms: i64, not_after_ms: i64) -> i64 {
    not_after_ms.saturating_sub(not_after_ms.saturating_sub(not_before_ms).max(0) / 3)
}

/// True when a SAN of the leaf is `name`, or `*.<parent>` where `name` is exactly one label more than `<parent>`
/// (ruling 19). Compared in ASCII lower case.
///
/// # Errors
/// `Chain` when the leaf does not parse.
pub fn covers(leaf: &CertificateDer<'_>, name: &str) -> Result<bool, TlsError> {
    use x509_parser::extensions::GeneralName;
    // A wildcard is a form of a name in a certificate, never of a name that is asked for: `*.x` would match the SAN `*.x`.
    if name.contains('*') {
        return Ok(false);
    }
    let (_, cert) = x509_parser::parse_x509_certificate(leaf).map_err(|_| TlsError::Chain)?;
    let Ok(Some(san)) = cert.subject_alternative_name() else {
        return Ok(false);
    };
    let name = name.to_ascii_lowercase();
    // An IP name has the IP rule only: its text is never compared with a DNS SAN.
    if let Ok(address) = name.parse::<std::net::IpAddr>() {
        let octets = match address {
            std::net::IpAddr::V4(address) => address.octets().to_vec(),
            std::net::IpAddr::V6(address) => address.octets().to_vec(),
        };
        return Ok(san
            .value
            .general_names
            .iter()
            .any(|general| matches!(general, GeneralName::IPAddress(bytes) if *bytes == octets.as_slice())));
    }
    Ok(san.value.general_names.iter().any(|general| match general {
        GeneralName::DNSName(san) => san_matches(&san.to_ascii_lowercase(), &name),
        _ => false,
    }))
}

fn san_matches(san: &str, name: &str) -> bool {
    match san.strip_prefix("*.") {
        Some(parent) if !parent.is_empty() => name.split_once('.').is_some_and(|(label, rest)| !label.is_empty() && rest == parent),
        _ => san == name,
    }
}
