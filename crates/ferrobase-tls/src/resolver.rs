//! The resolver of the TLS listener (ruling 12): the certificate of a handshake from the server name and the ALPN list.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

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

/// The managed names in order and a watch of the certificate of each. A name that is added or removed changes it.
struct Names {
    list: Vec<String>,
    certificates: HashMap<String, watch::Sender<Option<Certified>>>,
}

impl Names {
    /// Adds the normalised `name` with no certificate; `false` when it is there already.
    fn add(&mut self, name: String) -> bool {
        if self.certificates.contains_key(&name) {
            return false;
        }
        self.certificates.insert(name.clone(), watch::channel(None).0);
        self.list.push(name);
        true
    }

    /// Removes the normalised `name`; its watchers see the end of the channel.
    fn remove(&mut self, name: &str) -> bool {
        self.list.retain(|managed| managed != name);
        self.certificates.remove(name).is_some()
    }
}

/// The managed names, and the validation certificates that are live.
struct Inner {
    names: RwLock<Names>,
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
        let mut managed = Names { list: Vec::new(), certificates: HashMap::new() };
        for name in &names {
            managed.add(normalise(name));
        }
        CertResolver { inner: Arc::new(Inner { names: RwLock::new(managed), challenges: Mutex::default() }) }
    }

    /// A resolver that serves one certificate for each name of `names` (the files mode).
    #[must_use]
    pub fn single(names: Vec<String>, certified: Certified) -> CertResolver {
        let resolver = CertResolver::new(names);
        resolver.set_all(certified);
        resolver
    }

    /// The managed names. The lock is never held across an `await`.
    fn names_read(&self) -> RwLockReadGuard<'_, Names> {
        self.inner.names.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The managed names, to change them. The lock is never held across an `await`.
    fn names_write(&self) -> RwLockWriteGuard<'_, Names> {
        self.inner.names.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Serves `certified` for `name` from the next handshake on. `false` for a name that is not managed.
    pub fn set(&self, name: &str, certified: Certified) -> bool {
        match self.names_read().certificates.get(&normalise(name)) {
            Some(slot) => {
                slot.send_replace(Some(certified));
                true
            }
            None => false,
        }
    }

    /// Replaces the one certificate of a resolver of `single` (the files reload).
    pub fn set_all(&self, certified: Certified) {
        for slot in self.names_read().certificates.values() {
            slot.send_replace(Some(certified.clone()));
        }
    }

    /// The certificate of `name` that is served now.
    #[must_use]
    pub fn current(&self, name: &str) -> Option<Certified> {
        self.names_read().certificates.get(&normalise(name))?.borrow().clone()
    }

    /// A watch of the certificate of `name`; `None` for a name that is not managed.
    #[must_use]
    pub fn watch(&self, name: &str) -> Option<watch::Receiver<Option<Certified>>> {
        Some(self.names_read().certificates.get(&normalise(name))?.subscribe())
    }

    /// Puts the validation certificate of a TLS-ALPN-01 challenge of `name` (until `withdraw`). `false`, and nothing is
    /// put, for a name that is not managed.
    pub fn put_challenge(&self, name: &str, key: Arc<CertifiedKey>) -> bool {
        let name = normalise(name);
        // The read lock of the names is held while the challenge is put: `remove` takes the write lock before it clears the
        // challenge, so it cannot run between the check and the put.
        let names = self.names_read();
        if !names.certificates.contains_key(&name) {
            return false;
        }
        self.challenges().insert(name, key);
        drop(names);
        true
    }

    /// Removes the validation certificate of `name`.
    pub fn withdraw(&self, name: &str) {
        self.challenges().remove(&normalise(name));
    }

    /// The managed names, in order.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.names_read().list.clone()
    }

    /// Adds `name` with no certificate; `false` when it is already managed.
    pub fn add(&self, name: &str) -> bool {
        self.names_write().add(normalise(name))
    }

    /// Removes `name` and its certificate; `false` when it is not managed.
    pub fn remove(&self, name: &str) -> bool {
        let name = normalise(name);
        let removed = self.names_write().remove(&name);
        // A validation certificate of a name that is gone must not outlive it.
        self.challenges().remove(&name);
        removed
    }

    /// True when `name` is managed.
    #[must_use]
    pub fn manages(&self, name: &str) -> bool {
        self.names_read().certificates.contains_key(&normalise(name))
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
        let name = name.or_else(|| self.names_read().list.first().cloned())?;
        self.current(&name).map(|certified| certified.key)
    }
}

impl std::fmt::Debug for CertResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertResolver").field("names", &self.names()).finish_non_exhaustive()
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
