//! Where the push clients send, and the roots of their TLS (ruling 13).
use std::fmt;

use rustls_pki_types::CertificateDer;
use url::{Host, Url};

use crate::PushError;

/// The roots of the TLS of the push clients.
#[derive(Clone)]
pub enum Roots {
    /// The roots of the system.
    System,
    /// Only these roots (the tests).
    Only(Vec<CertificateDer<'static>>),
}

impl fmt::Debug for Roots {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Roots::System => out.write_str("Roots::System"),
            Roots::Only(certificates) => write!(out, "Roots::Only({} certificates)", certificates.len()),
        }
    }
}

/// Where the clients send (ruling 13). `Debug` shows the hosts only.
#[derive(Clone)]
pub struct Endpoints {
    /// The APNs host of a production device.
    pub apns_production: Url,
    /// The APNs host of a sandbox device.
    pub apns_sandbox: Url,
    /// The token endpoint of the grant (the full URL).
    pub fcm_token: Url,
    /// The base of the send endpoint: `<base>/v1/projects/<id>/messages:send`.
    pub fcm_send: Url,
    /// The roots of the TLS.
    pub roots: Roots,
}

impl fmt::Debug for Endpoints {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host = |url: &Url| url.host_str().unwrap_or("").to_owned();
        out.debug_struct("Endpoints")
            .field("apns_production", &host(&self.apns_production))
            .field("apns_sandbox", &host(&self.apns_sandbox))
            .field("fcm_token", &host(&self.fcm_token))
            .field("fcm_send", &host(&self.fcm_send))
            .field("roots", &self.roots)
            .finish()
    }
}

impl Endpoints {
    /// `https://api.push.apple.com`, `https://api.sandbox.push.apple.com`, `https://oauth2.googleapis.com/token`,
    /// `https://fcm.googleapis.com`, the system roots.
    ///
    /// # Errors
    /// `PushError::Endpoint` when a constant does not parse; the tests show it never does.
    pub fn apple_and_google() -> Result<Endpoints, PushError> {
        Ok(Endpoints {
            apns_production: fixed("https://api.push.apple.com")?,
            apns_sandbox: fixed("https://api.sandbox.push.apple.com")?,
            fcm_token: fixed("https://oauth2.googleapis.com/token")?,
            fcm_send: fixed("https://fcm.googleapis.com")?,
            roots: Roots::System,
        })
    }

    /// Checks the scheme and the host of each endpoint, with no DNS lookup.
    ///
    /// # Errors
    /// `PushError::Endpoint` for an endpoint that is not `https`, or `http` with a host that is not `localhost`,
    /// `127.0.0.0/8` or `::1`; also for `Roots::Only` with no certificate.
    pub fn check(&self) -> Result<(), PushError> {
        if matches!(&self.roots, Roots::Only(certificates) if certificates.is_empty()) {
            return Err(PushError::Endpoint);
        }
        [&self.apns_production, &self.apns_sandbox, &self.fcm_token, &self.fcm_send].into_iter().try_for_each(check_url)
    }
}

/// `https`, or `http` for a loopback host. The host comes from the parsed URL: no DNS lookup, no text match.
fn check_url(url: &Url) -> Result<(), PushError> {
    let loopback = match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        Some(Host::Domain(name)) => name == "localhost",
        None => false,
    };
    match url.scheme() {
        "https" if url.host().is_some() => Ok(()),
        "http" if loopback => Ok(()),
        _ => Err(PushError::Endpoint),
    }
}

/// A constant of this file; it is a valid URL, and the test of `check` reads each one.
fn fixed(text: &str) -> Result<Url, PushError> {
    Url::parse(text).map_err(|_| PushError::Endpoint)
}
