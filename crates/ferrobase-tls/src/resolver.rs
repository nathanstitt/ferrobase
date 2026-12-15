//! The resolver of the TLS listener (ruling 12): the certificate of a handshake from the server name and the ALPN list.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::sync::watch;

use crate::certified::Certified;

/// The ALPN protocol of TLS-ALPN-01 (RFC 8737).
pub const ACME_TLS_ALPN: &[u8] = b"acme-tls/1";

/// The name as it is compared: ASCII lower case, one trailing `.` (the root label of a DNS name) removed.
pub(crate) fn normalise(name: &str) -> String {
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}

/// The managed names in order, a watch of the certificate of each, and the validation certificates that are live.
struct Inner {
    names: Vec<String>,
    certificates: Vec<watch::Sender<Option<Certified>>>,
    challenges: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

/// The resolver of the listener (ruling 12). Cheap to clone (an `Arc` inside).
#[derive(Clone)]
pub struct CertResolver {
    inner: Arc<Inner>,
}

impl CertResolver {
    /// A resolver for `names` (the entries of `tls.domains`, in lower case, the first is the default), with no
    /// certificate yet.
    #[must_use]
    pub fn new(names: Vec<String>) -> CertResolver {
        let names: Vec<String> = names.iter().map(|name| normalise(name)).collect();
        let certificates = names.iter().map(|_| watch::channel(None).0).collect();
        CertResolver { inner: Arc::new(Inner { names, certificates, challenges: Mutex::default() }) }
    }

    /// A resolver that serves one certificate for each name of `names` (the files mode).
    #[must_use]
    pub fn single(names: Vec<String>, certified: Certified) -> CertResolver {
        let resolver = CertResolver::new(names);
        resolver.set_all(certified);
        resolver
    }

    /// The place of `name` in the list of managed names.
    fn slot(&self, name: &str) -> Option<&watch::Sender<Option<Certified>>> {
        let name = normalise(name);
        let index = self.inner.names.iter().position(|managed| *managed == name)?;
        self.inner.certificates.get(index)
    }

    /// Serves `certified` for `name` from the next handshake on. `false` for a name that is not managed.
    pub fn set(&self, name: &str, certified: Certified) -> bool {
        match self.slot(name) {
            Some(slot) => {
                slot.send_replace(Some(certified));
                true
            }
            None => false,
        }
    }

    /// Replaces the one certificate of a resolver of `single` (the files reload).
    pub fn set_all(&self, certified: Certified) {
        for slot in &self.inner.certificates {
            slot.send_replace(Some(certified.clone()));
        }
    }

    /// The certificate of `name` that is served now.
    #[must_use]
    pub fn current(&self, name: &str) -> Option<Certified> {
        self.slot(name)?.borrow().clone()
    }

    /// A watch of the certificate of `name`; `None` for a name that is not managed.
    #[must_use]
    pub fn watch(&self, name: &str) -> Option<watch::Receiver<Option<Certified>>> {
        Some(self.slot(name)?.subscribe())
    }

    /// Puts the validation certificate of a TLS-ALPN-01 challenge of `name` (until `withdraw`).
    pub fn put_challenge(&self, name: &str, key: Arc<CertifiedKey>) {
        self.challenges().insert(normalise(name), key);
    }

    /// Removes the validation certificate of `name`.
    pub fn withdraw(&self, name: &str) {
        self.challenges().remove(&normalise(name));
    }

    /// The managed names, in order.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.inner.names.clone()
    }

    /// The live validation certificates. The lock is never held across an `await`.
    fn challenges(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<CertifiedKey>>> {
        self.inner.challenges.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ResolvesServerCert for CertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let alpn: Vec<&[u8]> = client_hello.alpn().map(Iterator::collect).unwrap_or_default();
        let name = client_hello.server_name().map(normalise);
        // A validation certificate goes to a client that offers `acme-tls/1` and nothing else, and to no other client.
        if alpn == [ACME_TLS_ALPN] {
            return self.challenges().get(&name?).cloned();
        }
        let name = name.or_else(|| self.inner.names.first().cloned())?;
        self.current(&name).map(|certified| certified.key)
    }
}

impl std::fmt::Debug for CertResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertResolver").field("names", &self.inner.names).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::normalise;

    #[test]
    fn a_name_is_compared_in_lower_case_with_one_trailing_dot_taken_away() {
        assert_eq!(normalise("a.example"), "a.example");
        assert_eq!(normalise("A.Example"), "a.example");
        assert_eq!(normalise("a.example."), "a.example");
        assert_eq!(normalise("B.EXAMPLE."), "b.example");
        // Only one dot goes: a name with two dots is not the name without them.
        assert_eq!(normalise("a.example.."), "a.example.");
        assert_eq!(normalise("."), "");
    }
}
