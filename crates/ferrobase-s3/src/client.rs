//! The HTTP client of the S3 store (ruling 6 of the plan).

use std::time::Duration;

use reqwest::redirect::Policy;

use crate::error::S3Error;

/// The time to open a connection. The deadlines of each request are on the clock of the database (ruling 7); the limits
/// of the client are a backstop.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The time that a read of the connection can wait for bytes. A backstop for the deadlines of ruling 7: it is not a
/// limit on the whole request, because a download of a large blob is longer than any one limit.
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// The HTTP client of the S3 store (ruling 6): no proxy and no redirect (a proxy or a redirect would send the signed URL
/// to another host), a connect time-out and a read time-out, TLS by `rustls` with the certificates checked against the
/// roots of the system.
///
/// # Errors
/// `S3Error::Client` when the client cannot be built. The text of the build error is dropped.
pub fn http_client() -> Result<reqwest::Client, S3Error> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()
        .map_err(|_| S3Error::Client)
}
