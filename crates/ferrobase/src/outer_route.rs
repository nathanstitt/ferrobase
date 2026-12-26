//! The hand-off of a request from an outer route to an inner router.
//!
//! An outer route with a path parameter (`/api/{*rest}`, `/api/auth/{*rest}` of `dev`) leaves its parameters and its
//! matched path in the extensions of the request. The inner router adds the parameters of its own route to the
//! parameters that are there, so a `Path` extractor of the inner route also gets `rest`: a `Path<String>` refuses the
//! request (the auth routes with an id answered 400 `invalid_request` in `dev`, G74), and an optional one sees no value
//! (`/api/auth/open/{page}` answered 404). axum has no public way to remove its parameters, so the request gets new
//! extensions. Each place that sends a request from a route with a parameter to another router calls
//! [`without_outer_route`].

use std::{io, net::SocketAddr};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, Request},
    http::{Method, header::CONTENT_LENGTH},
    response::Response,
};
use http_body_util::StreamBody;
use hyper::body::Frame;
use tower::ServiceExt as _;

/// An empty body with no exact size, so that axum adds no `Content-Length: 0` to a HEAD answer.
pub(crate) fn unknown_length() -> Body {
    Body::new(StreamBody::new(futures_util::stream::empty::<Result<Frame<Bytes>, io::Error>>()))
}

/// The answer of `router` to `request`, for a handler of an outer router. The inner router replaces the body of a HEAD
/// answer with an empty one. Without this function the outer router then states `Content-Length: 0` for an answer whose
/// length the handler did not tell. Each place that sends a request from one router to another calls it.
pub(crate) async fn forward(router: Router, request: Request) -> Response {
    let head = request.method() == Method::HEAD;
    let mut response = match router.oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    if head && !response.headers().contains_key(CONTENT_LENGTH) {
        *response.body_mut() = unknown_length();
    }
    response
}

/// `request` with only the extensions that an inner router reads: the peer address, the client address of the server
/// (a Rust package route reads it), the original URI, the TLS mark and the upgrade of the connection. The parameters and
/// the matched path of the outer route are gone.
pub(crate) fn without_outer_route(request: Request) -> Request {
    let (mut parts, body) = request.into_parts();
    let mut kept = axum::http::Extensions::new();
    keep::<ConnectInfo<SocketAddr>>(&mut parts.extensions, &mut kept);
    keep::<ferrobase_js::ClientAddress>(&mut parts.extensions, &mut kept);
    keep::<axum::extract::OriginalUri>(&mut parts.extensions, &mut kept);
    keep::<ferrobase_auth::http::TlsTransport>(&mut parts.extensions, &mut kept);
    keep::<hyper::upgrade::OnUpgrade>(&mut parts.extensions, &mut kept);
    parts.extensions = kept;
    Request::from_parts(parts, body)
}

/// Moves the extension of type `T` from `from` to `to`, when `from` has one.
fn keep<T: Clone + Send + Sync + 'static>(from: &mut axum::http::Extensions, to: &mut axum::http::Extensions) {
    if let Some(value) = from.remove::<T>() {
        to.insert(value);
    }
}
