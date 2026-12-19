//! What a Rust package can reach of auth (plan dav-1a, rulings 19 and 20): the Basic verify handle, and nothing else.

use std::net::IpAddr;
use std::sync::Arc;

use ferrobase_auth::app_passwords::BasicProtocol;
use ferrobase_auth::basic::{BasicRefusal, VerifiedUser};
use ferrobase_auth::service::Auth;

/// What a Rust package can reach of auth (ruling 19): the Basic verify handle only. It does not give the `Auth` back, so a
/// package cannot sign in, make a token or read a table of auth.
///
/// ```compile_fail
/// fn leak(auth: ferrobase_packages::package_auth::PackageAuth) -> std::sync::Arc<ferrobase_auth::service::Auth> {
///     auth.0
/// }
/// ```
///
/// The twin: the call that the handle gives compiles.
///
/// ```
/// async fn check(auth: &ferrobase_packages::package_auth::PackageAuth) {
///     let peer = std::net::IpAddr::from([127, 0, 0, 1]);
///     let _ = auth.verify_basic("name", "password", ferrobase_auth::app_passwords::BasicProtocol::Dav, peer).await;
/// }
/// ```
#[derive(Clone)]
pub struct PackageAuth(Arc<Auth>);

impl PackageAuth {
    /// The handle of `auth`.
    #[must_use]
    pub fn new(auth: Arc<Auth>) -> PackageAuth {
        PackageAuth(auth)
    }

    /// Checks the name and the password of an HTTP Basic header for `protocol`, as [`Auth::verify_basic`] does: `peer` is
    /// the address of the socket, which the throttle counts.
    ///
    /// # Errors
    /// [`BasicRefusal`]: `Invalid` for 401, `Throttled` for 429 and `Busy` for 503 (both with the seconds to wait), and
    /// `Storage` for 500.
    pub async fn verify_basic(
        &self,
        name: &str,
        password: &str,
        protocol: BasicProtocol,
        peer: IpAddr,
    ) -> Result<VerifiedUser, BasicRefusal> {
        self.0.verify_basic(name, password, protocol, peer).await
    }
}
