//! The HTTP client of the S3 store (ruling 6 of the plan).

use std::time::Duration;

use reqwest::redirect::Policy;

use crate::error::S3Error;

/// The time to open a connection. The deadlines of each request are on the clock of the database (ruling 7); the limits
/// of the client are a backstop.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The read time-out of the client. In reqwest 0.13 it runs from the send of a request to its response headers, and an
/// upload that makes progress does not reset it; on the body of an answer it runs between two reads. So it must be
/// above the longest deadline of ruling 7 (`PUT_LIMIT`, 120 s) or it would cut the upload of a part that ruling 7 allows.
/// It is a backstop for those clock deadlines, not a limit on a whole download.
pub const READ_TIMEOUT: Duration = Duration::from_secs(150);

/// The HTTP client of the S3 store (ruling 6): no proxy and no redirect (a proxy or a redirect would send the signed URL
/// to another host), a connect time-out and a read time-out, TLS by `rustls` with the certificates checked against the
/// roots of the system.
///
/// # Errors
/// `S3Error::Client` when the client cannot be built. The text of the build error is dropped.
pub fn http_client() -> Result<reqwest::Client, S3Error> {
    let builder = reqwest::Client::builder()
        .no_proxy()
        // HTTP/1.1 only: the workspace turns on `http2` for push (1e-7 ruling 2).
        .http1_only()
        .redirect(Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT);
    ferrobase_client_tls::ring_tls(builder, &ferrobase_client_tls::Roots::System, ferrobase_client_tls::Alpn::Http1)
        .map_err(|_| S3Error::Client)?
        .build()
        .map_err(|_| S3Error::Client)
}
