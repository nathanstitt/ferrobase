//! The TLS names handle of a package (mail-1a, ruling 18).
use std::sync::Arc;

use ferrobase_data::PackageName;
use ferrobase_tls::TlsError;
use ferrobase_tls::certified::Certified;
use ferrobase_tls::service::Tls;
use tokio::sync::watch;

/// The names of one package in the TLS service. The package is the owner of each name that it asks for: it cannot
/// release a name of the operator or of another package.
#[derive(Clone)]
pub struct PackageTls {
    package: PackageName,
    tls: Arc<Tls>,
}

impl PackageTls {
    /// The handle of `package` over `tls`.
    #[must_use]
    pub fn new(package: PackageName, tls: Arc<Tls>) -> PackageTls {
        PackageTls { package, tls }
    }

    /// Asks the TLS service to serve `name` for this package. The watch holds `None` until the first certificate; the call
    /// does not wait for the order.
    ///
    /// # Errors
    /// `Tls::request_name`.
    pub async fn request_name(&self, name: &str) -> Result<watch::Receiver<Option<Certified>>, TlsError> {
        self.tls.request_name(name, self.package.as_str()).await
    }

    /// Ends the name `name` that this package asked for.
    ///
    /// # Errors
    /// `Tls::release_name`.
    pub async fn release_name(&self, name: &str) -> Result<(), TlsError> {
        self.tls.release_name(name, self.package.as_str()).await
    }
}

impl std::fmt::Debug for PackageTls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageTls").field("package", &self.package).finish_non_exhaustive()
    }
}
