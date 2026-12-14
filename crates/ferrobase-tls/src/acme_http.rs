//! The owned HTTP client of ACME (ruling 3): https only, no proxy, no redirect, HTTP/1.1 only, a deadline of 30 s on the
//! clock of the database and a body of at most 1 MiB. No error holds a URL, a header, a body or the text of a library error.
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::http;
use bytes::Bytes;
use ferrobase_client_tls::Alpn;
use ferrobase_data::Clock;
use http_body_util::BodyExt;
use instant_acme::{BodyWrapper, BytesResponse, Error, HttpClient};

use crate::TlsError;

/// The most bytes of an answer that are read (ruling 3).
const ANSWER_LIMIT: usize = 1 << 20;
/// The deadline of one exchange, on the clock of the database (ruling 3).
const EXCHANGE_LIMIT: Duration = Duration::from_secs(30);

/// The roots of the ACME client.
#[derive(Clone)]
pub enum Roots {
    /// The system roots.
    System,
    /// Only these roots (feature `test-support` of the binary: `--test-acme-root`).
    Only(Vec<rustls_pki_types::CertificateDer<'static>>),
}

/// The owned HTTP client of ACME (ruling 3).
pub struct OwnedClient {
    client: reqwest::Client,
    clock: Arc<dyn Clock>,
}

impl OwnedClient {
    /// A client over `roots`; each deadline is on `clock`.
    ///
    /// # Errors
    /// `TlsError::AcmeClient` when the client cannot be built.
    pub fn new(roots: &Roots, clock: Arc<dyn Clock>) -> Result<OwnedClient, TlsError> {
        let roots = match roots {
            Roots::System => ferrobase_client_tls::Roots::System,
            Roots::Only(roots) => ferrobase_client_tls::Roots::Only(roots.clone()),
        };
        // The time-outs are a backstop: the deadline of an exchange is on `clock`.
        let builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .http1_only();
        let client = ferrobase_client_tls::ring_tls(builder, &roots, Alpn::Http1)
            .map_err(|_| TlsError::AcmeClient)?
            .build()
            .map_err(|_| TlsError::AcmeClient)?;
        Ok(OwnedClient { client, clock })
    }
}

impl HttpClient for OwnedClient {
    fn request(&self, req: http::Request<BodyWrapper<Bytes>>) -> Pin<Box<dyn Future<Output = Result<BytesResponse, Error>> + Send>> {
        let client = self.client.clone();
        let clock = self.clock.clone();
        // The library hands our error back as it is, wrapped in `Other` (`issue` unwraps it).
        Box::pin(async move { exchange(&client, clock.as_ref(), req).await.map_err(|error| Error::Other(Box::new(error))) })
    }
}

/// The fixed word of a `reqwest` error. The error is never formatted.
fn transport_fault(error: &reqwest::Error) -> TlsError {
    if error.is_timeout() {
        TlsError::AcmeTimeout
    } else if error.is_connect() {
        TlsError::AcmeConnect
    } else {
        TlsError::AcmeNetwork
    }
}

/// `work` with a deadline of `limit` on `clock`.
async fn before<T>(clock: &dyn Clock, limit: Duration, work: impl Future<Output = Result<T, TlsError>>) -> Result<T, TlsError> {
    let limit = i64::try_from(limit.as_millis()).unwrap_or(i64::MAX);
    let at = clock.now_ms().saturating_add(limit);
    tokio::select! {
        result = work => result,
        () = clock.sleep_until(at) => Err(TlsError::AcmeTimeout),
    }
}

/// The body of `response` up to `ANSWER_LIMIT` bytes; more is `AcmeAnswer`.
async fn read_limited(mut response: reqwest::Response) -> Result<Bytes, TlsError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| transport_fault(&error))? {
        if body.len().saturating_add(chunk.len()) > ANSWER_LIMIT {
            return Err(TlsError::AcmeAnswer);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(body))
}

async fn exchange(client: &reqwest::Client, clock: &dyn Clock, req: http::Request<BodyWrapper<Bytes>>) -> Result<BytesResponse, TlsError> {
    if req.uri().scheme_str() != Some("https") {
        return Err(TlsError::AcmeUrl);
    }
    let (head, body) = req.into_parts();
    // The body is in memory: its error type is `Infallible`.
    let Ok(collected) = body.collect().await;
    let request = reqwest::Request::try_from(http::Request::from_parts(head, collected.to_bytes())).map_err(|_| TlsError::AcmeUrl)?;
    before(clock, EXCHANGE_LIMIT, async {
        let response = client.execute(request).await.map_err(|error| transport_fault(&error))?;
        let status = response.status();
        // ACME uses no redirect (RFC 8555), and a redirect would send a signed request to another place.
        if status.is_redirection() {
            return Err(TlsError::AcmeStatus(status.as_u16()));
        }
        let mut head = http::Response::new(());
        *head.status_mut() = status;
        *head.headers_mut() = response.headers().clone();
        let body = read_limited(response).await?;
        Ok(BytesResponse { parts: head.into_parts().0, body: Box::new(body) })
    })
    .await
}
