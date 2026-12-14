//! What the APNs and the FCM client share: the owned HTTP client, the fault of a transport, the bounded read.
use std::time::Duration;

use ferrobase_client_tls::Alpn;
use zeroize::Zeroizing;

use crate::PushError;
use crate::endpoints::Roots;

/// The most bytes of an answer that are read (ruling 12).
pub(crate) const MAX_ANSWER_BYTES: usize = 16 * 1024;

/// A client builder with the rules of every owned client: no proxy, no redirect, time-outs as a backstop (the deadlines
/// are on the clock), and the roots of `roots`.
pub(crate) fn client_builder(roots: &Roots, alpn: Alpn) -> Result<reqwest::ClientBuilder, PushError> {
    let builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30));
    let roots = match roots {
        Roots::System => ferrobase_client_tls::Roots::System,
        Roots::Only(roots) => ferrobase_client_tls::Roots::Only(roots.clone()),
    };
    ferrobase_client_tls::ring_tls(builder, &roots, alpn).map_err(|_| PushError::Client)
}

/// The fixed word of a `reqwest` error (fact B5). The error is never formatted.
pub(crate) fn transport_fault(error: &reqwest::Error) -> PushError {
    if error.is_timeout() {
        PushError::Timeout
    } else if error.is_connect() {
        PushError::Connect
    } else {
        PushError::Network
    }
}

/// The body of `response` up to `MAX_ANSWER_BYTES`; more is cut off. The buffer is made once, so it holds no copy of
/// a token that a growth would leave behind.
pub(crate) async fn read_limited(mut response: reqwest::Response) -> Result<Zeroizing<Vec<u8>>, PushError> {
    let mut body = Zeroizing::new(Vec::with_capacity(MAX_ANSWER_BYTES));
    while body.len() < MAX_ANSWER_BYTES {
        match response.chunk().await.map_err(|e| transport_fault(&e))? {
            Some(chunk) => {
                let room = MAX_ANSWER_BYTES - body.len();
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            None => break,
        }
    }
    Ok(body)
}
