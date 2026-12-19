//! The spike of dav-2 task 1 (spec 13.1). It serves `dav-server` over an in-memory map and answers the four tests (a)-(d).
//!
//! - `/files/...` goes to `dav-server` (`GuardedFileSystem<String>`, the credentials are the user name, `FakeLs`).
//! - `/cal/...` goes to `cal::propfind`, code outside `dav-server` (test c).
//! - `/_stats` prints the counters of tests (b) and (d).

mod cal;
mod memory;

use std::{convert::Infallible, net::SocketAddr, sync::Arc};

use dav_server::{DavHandler, body::Body, fakels::FakeLs, memls::MemLs};
use headers::{Authorization, HeaderMapExt, authorization::Basic};
use http::{Request, Response, StatusCode};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use memory::{MemoryFs, Stats};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() {
    let stats = Arc::new(Stats::default());
    let fs = MemoryFs::new(stats.clone());
    let handler = DavHandler::builder()
        .filesystem(Box::new(fs) as _)
        .locksystem(if std::env::var("LOCKS").is_ok_and(|kind| kind == "mem") { MemLs::new() as _ } else { FakeLs::new() as _ })
        .strip_prefix("/files")
        .build_handler();
    let Ok(listener) = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await else {
        return;
    };
    if let Ok(addr) = listener.local_addr() {
        println!("listening on {addr}");
    }
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let handler = handler.clone();
        let stats = stats.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| route(request, handler.clone(), stats.clone()));
            let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
        });
    }
}

fn user_of(request: &Request<Incoming>) -> Option<String> {
    let basic = request.headers().typed_get::<Authorization<Basic>>()?;
    Some(basic.username().to_string())
}

fn plain(status: StatusCode, text: &str) -> Response<Body> {
    let mut response = Response::new(Body::from(text.to_string()));
    *response.status_mut() = status;
    response
}

async fn route(request: Request<Incoming>, handler: DavHandler<String>, stats: Arc<Stats>) -> Result<Response<Body>, Infallible> {
    let path = request.uri().path().to_string();
    if path == "/_stats" {
        return Ok(plain(StatusCode::OK, &stats.report()));
    }
    let Some(user) = user_of(&request) else {
        let mut response = plain(StatusCode::UNAUTHORIZED, "sign in");
        response.headers_mut().insert("WWW-Authenticate", http::HeaderValue::from_static("Basic realm=\"spike\""));
        return Ok(response);
    };
    if path.starts_with("/cal/") {
        return Ok(cal::answer(request, &user).await);
    }
    if path.starts_with("/files") {
        // The principal is the path that dav-server reports as the user's principal URL.
        let principal = format!("/principals/{user}");
        return Ok(handler.handle_guarded(request, principal, user).await);
    }
    Ok(plain(StatusCode::NOT_FOUND, "no such place"))
}
