//! The multipart answer of a bundle request (spec 7 of part 5e): the headers at once, a progress part for each tick
//! while the answer is not ready, then the last part with the bundle or the JSON error. React Native's debug binaries
//! ask with `Accept: multipart/mixed` and show the progress.
use std::{fmt::Write as _, future::Future, pin::Pin, time::Duration};

use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use futures_util::{Stream, StreamExt, stream};

use super::guard;
use super::native::{BundleAnswer, SharedText, error_json};

/// The time between two progress parts of the product.
pub const PROGRESS_INTERVAL: Duration = Duration::from_secs(10);

/// The text before the first part, as Metro writes it (a client that reads multipart skips it).
const PREAMBLE: &str = "If you are seeing this, your client does not support multipart response";

/// The state of the body: the ticks (`None` after they ended) and the answer (`None` after the last part).
type State<T, F> = (Option<Pin<Box<T>>>, Option<Pin<Box<F>>>);

/// The multipart answer: the headers at once; one progress part for each item of `ticks` until `answer` is ready;
/// then the last part. When the client goes, the stream ends and `answer` is dropped.
///
/// The caller draws the boundary ([`boundary`]) and checks that the bundle text does not hold it before the headers go
/// (a text with the boundary line would end the part early for React Native's reader; Task 15 has that check and its
/// test). Here it is a `debug_assert!`.
///
/// # Errors
///
/// [`InvalidBoundary`]: `boundary` is not 1 to 70 of the characters `A-Z`, `a-z`, `0-9`, `-`, `_` and `.` (a subset of
/// the characters of RFC 2046 that is always a header value). [`boundary`] gives only valid ones, so this is a bug.
pub fn multipart(
    boundary: &str,
    ticks: impl Stream<Item = ()> + Send + 'static,
    answer: impl Future<Output = BundleAnswer> + Send + 'static,
) -> Result<Response, InvalidBoundary> {
    let valid = (1..=70).contains(&boundary.len())
        && boundary.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if !valid {
        return Err(InvalidBoundary);
    }
    let content_type = HeaderValue::from_str(&format!("multipart/mixed; boundary=\"{boundary}\"")).map_err(|_| InvalidBoundary)?;
    let progress = Bytes::from(format!("\r\n--{boundary}\r\nContent-Type: application/json\r\n\r\n{{\"done\":0,\"total\":1}}"));
    let last_boundary = boundary.to_string();
    let state: State<_, _> = (Some(Box::pin(ticks)), Some(Box::pin(answer)));
    let parts = stream::unfold(state, move |(mut ticks, answer)| {
        let progress = progress.clone();
        let boundary = last_boundary.clone();
        async move {
            let mut answer = answer?;
            loop {
                tokio::select! {
                    biased;
                    done = &mut answer => return Some((last_part(&boundary, done), (ticks, None))),
                    tick = next_tick(&mut ticks) => match tick {
                        Some(()) => return Some((vec![progress], (ticks, Some(answer)))),
                        // No more ticks: the answer is the only thing to wait for.
                        None => ticks = None,
                    },
                }
            }
        }
    });
    let body = stream::once(async { vec![Bytes::from_static(PREAMBLE.as_bytes())] })
        .chain(parts)
        .flat_map(|chunks| stream::iter(chunks.into_iter().map(Ok::<_, std::convert::Infallible>)));
    let mut response = Response::new(Body::from_stream(body));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    guard::protect(headers);
    Ok(response)
}

/// A boundary of [`multipart`] that is not valid: a bug of the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the multipart boundary is not valid")]
pub struct InvalidBoundary;

/// The next tick, or never when the ticks ended.
async fn next_tick<T: Stream<Item = ()>>(ticks: &mut Option<Pin<Box<T>>>) -> Option<()> {
    match ticks {
        Some(ticks) => ticks.next().await,
        None => std::future::pending().await,
    }
}

/// The last part of the answer and the closing boundary, as chunks (the bundle text is not copied).
fn last_part(boundary: &str, answer: BundleAnswer) -> Vec<Bytes> {
    let (content_type, status, body) = match answer {
        BundleAnswer::Code { head, text } => {
            debug_assert!(!text.contains(boundary) && !head.contains(boundary), "the bundle holds the boundary");
            ("application/javascript", 200, vec![Bytes::from(head), Bytes::from_owner(SharedText(text))])
        }
        BundleAnswer::Error { status, body } => ("application/json", status.as_u16(), vec![Bytes::from(error_json(&body))]),
    };
    let mut chunks = vec![Bytes::from(format!("\r\n--{boundary}\r\nContent-Type: {content_type}\r\nX-Http-Status: {status}\r\n\r\n"))];
    chunks.extend(body);
    chunks.push(Bytes::from(format!("\r\n--{boundary}--\r\n")));
    chunks
}

/// A new boundary: `ferrobase-` and 32 hex characters from the random source.
///
/// # Errors
///
/// The random source of the operating system failed.
pub fn boundary() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    Ok(bytes.iter().fold("ferrobase-".to_string(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::http::StatusCode;
    use futures_util::StreamExt;
    use tokio::sync::{mpsc, oneshot};
    use tokio_stream_shim::ReceiverStream;

    use super::*;
    use crate::dev::native::{BundleAnswer, BundleErrorBody};

    /// A stream of the items of an `mpsc` receiver (no `tokio-stream` crate).
    mod tokio_stream_shim {
        use std::pin::Pin;
        use std::task::{Context, Poll};

        pub struct ReceiverStream(pub tokio::sync::mpsc::Receiver<()>);

        impl futures_util::Stream for ReceiverStream {
            type Item = ();
            fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<()>> {
                self.0.poll_recv(cx)
            }
        }
    }

    const B: &str = "ferrobase-0123456789abcdef0123456789abcdef";
    const PREAMBLE: &str = "If you are seeing this, your client does not support multipart response";

    fn code() -> BundleAnswer {
        BundleAnswer::Code { head: "var __FERROBASE_DEV__={};\n".into(), text: Arc::from("print(1);\n") }
    }

    /// The body as one text.
    async fn all(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn the_bytes_of_a_multipart_answer_with_no_progress_part() {
        let response = multipart(B, futures_util::stream::empty(), async { code() }).unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers.get("content-type").unwrap(), &format!("multipart/mixed; boundary=\"{B}\""));
        assert_eq!(headers.get("cache-control").unwrap(), "no-store");
        assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
        assert_eq!(headers.get("cross-origin-resource-policy").unwrap(), "same-origin");
        assert_eq!(
            all(response).await,
            format!(
                "{PREAMBLE}\r\n--{B}\r\nContent-Type: application/javascript\r\nX-Http-Status: 200\r\n\r\nvar __FERROBASE_DEV__={{}};\nprint(1);\n\r\n--{B}--\r\n"
            )
        );
    }

    #[tokio::test]
    async fn one_tick_is_one_progress_part_before_the_last_part() {
        let (tick, ticks) = mpsc::channel(1);
        let (ready, answer) = oneshot::channel::<()>();
        let response = multipart(B, ReceiverStream(ticks), async move {
            let _ = answer.await;
            code()
        })
        .unwrap();
        let mut body = response.into_body().into_data_stream();
        let mut read = String::new();
        let mut next = async |read: &mut String| {
            let chunk = body.next().await.expect("a chunk").unwrap();
            read.push_str(std::str::from_utf8(&chunk).unwrap());
        };
        next(&mut read).await;
        assert_eq!(read, PREAMBLE);
        tick.send(()).await.unwrap();
        next(&mut read).await;
        let progress = format!("\r\n--{B}\r\nContent-Type: application/json\r\n\r\n{{\"done\":0,\"total\":1}}");
        assert_eq!(read, format!("{PREAMBLE}{progress}"));
        ready.send(()).unwrap();
        while !read.ends_with(&format!("--{B}--\r\n")) {
            next(&mut read).await;
        }
        assert_eq!(
            read,
            format!(
                "{PREAMBLE}{progress}\r\n--{B}\r\nContent-Type: application/javascript\r\nX-Http-Status: 200\r\n\r\nvar __FERROBASE_DEV__={{}};\nprint(1);\n\r\n--{B}--\r\n"
            )
        );
        assert!(body.next().await.is_none(), "the body goes on after the closing boundary");
    }

    /// Review 13, item 6: the boundary is ours, so a boundary that is no header value, or that RFC 2046 does not allow,
    /// is a bug: an error, never an answer with no `Content-Type`.
    #[test]
    fn a_boundary_that_is_not_valid_is_an_error() {
        for bad in ["", "a\r\nb", "a b", "a\"b", "a;b", "é", &"a".repeat(71), "a\0b", "x\u{7f}"] {
            let result = multipart(bad, futures_util::stream::empty(), async { code() });
            assert!(matches!(result, Err(InvalidBoundary)), "{bad:?}");
        }
        for good in [B, "a", &"a".repeat(70), "A-z_0.9"] {
            let response = multipart(good, futures_util::stream::empty(), async { code() }).unwrap();
            assert_eq!(response.headers().get("content-type").unwrap(), &format!("multipart/mixed; boundary=\"{good}\""));
        }
        for _ in 0..100 {
            let drawn = boundary().unwrap();
            assert!(multipart(&drawn, futures_util::stream::empty(), async { code() }).is_ok(), "{drawn}");
        }
    }

    #[tokio::test]
    async fn an_error_is_a_last_part_with_x_http_status() {
        let error = BundleErrorBody::build_failed(&[ferrobase_build::Diagnostic::new("syntax_error", "bad")], std::path::Path::new("/app"));
        let json = serde_json::to_string(&error).unwrap();
        let response = multipart(B, futures_util::stream::empty(), async move {
            BundleAnswer::Error { status: StatusCode::INTERNAL_SERVER_ERROR, body: error }
        })
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            all(response).await,
            format!("{PREAMBLE}\r\n--{B}\r\nContent-Type: application/json\r\nX-Http-Status: 500\r\n\r\n{json}\r\n--{B}--\r\n")
        );
    }

    #[tokio::test]
    async fn a_multipart_answer_that_the_client_drops_ends_its_stream() {
        let (dropped_tx, dropped) = oneshot::channel::<()>();
        let response = multipart(B, futures_util::stream::pending(), async move {
            // The sender lives in the future until the future is dropped.
            let _keep = dropped_tx;
            std::future::pending::<BundleAnswer>().await
        })
        .unwrap();
        let mut body = response.into_body().into_data_stream();
        let first = body.next().await.expect("the first line").unwrap();
        assert_eq!(&first[..], PREAMBLE.as_bytes());
        drop(body);
        // The hang guard is a failure, not a wait: a future that is kept alive never ends this wait.
        let ended = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, dropped).await;
        assert!(matches!(ended, Ok(Err(_))), "the answer future was not dropped with the body");
    }

    #[test]
    fn a_boundary_is_new_each_time() {
        let boundaries: std::collections::BTreeSet<String> = (0..100).map(|_| boundary().unwrap()).collect();
        assert_eq!(boundaries.len(), 100);
        for boundary in &boundaries {
            let hex = boundary.strip_prefix("ferrobase-").unwrap_or_default();
            assert_eq!(hex.len(), 32, "{boundary}");
            assert!(hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{boundary}");
        }
        assert_eq!(PROGRESS_INTERVAL, Duration::from_secs(10));
    }
}
