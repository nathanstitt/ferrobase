//! Test (c): the code that answers a PROPFIND of a calendar path outside `dav-server`.
//!
//! `route` in `main.rs` is the first code path: it picks `/cal/` before `dav-server` sees the request. This module is the
//! second one. It has its own property writer (a hand-built multistatus). `dav-server` keeps its property writer private
//! (`PropWriter` is `pub(crate)`), so this code cannot call it and the two layers cannot share one property module.

use dav_server::body::Body;
use http::{Request, Response, StatusCode};
use hyper::body::Incoming;

pub async fn answer(request: Request<Incoming>, user: &str) -> Response<Body> {
    if request.method().as_str() != "PROPFIND" {
        return respond(StatusCode::METHOD_NOT_ALLOWED, String::new());
    }
    let href = request.uri().path();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\">\
         <D:response><D:href>{href}</D:href><D:propstat><D:prop>\
         <D:resourcetype><D:collection/><C:calendar/></D:resourcetype><D:displayname>{user}</D:displayname>\
         </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"
    );
    respond(StatusCode::MULTI_STATUS, xml)
}

fn respond(status: StatusCode, xml: String) -> Response<Body> {
    let mut response = Response::new(Body::from(xml));
    *response.status_mut() = status;
    response.headers_mut().insert("Content-Type", http::HeaderValue::from_static("application/xml; charset=utf-8"));
    response
}
