//! The router of the package (spec 7.2): the well-known redirects (before the sign-in), then the Basic sign-in, the path,
//! the resource as the signed-in user, and the method. A request to an alias reaches the fallback, which parses it as a
//! path below `/dav`; each href of the answer starts with the root that the client used (spec 10.3).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;

use crate::auth::{basic_user, server_error};
use crate::error::DavError;
use crate::methods::Target;
use crate::methods::copymove::{copy, move_};
use crate::methods::delete::delete;
use crate::methods::get::get;
use crate::methods::lock::{lock, unlock};
use crate::methods::mkcol::mkcol;
use crate::methods::options::options;
use crate::methods::propfind::propfind;
use crate::methods::proppatch::proppatch;
use crate::methods::put_file::put_file;
use crate::methods::report::report;
use crate::path::{DavPath, parse};
use crate::resolve::{Resource, not_found, resolve};
use crate::state::DavState;

/// The two well-known paths of RFC 6764 (spec 10.2).
const WELL_KNOWN: [&str; 2] = ["/.well-known/caldav", "/.well-known/carddav"];

/// The routes of `/dav`, of the two well-known paths, and a fallback for the aliases.
pub fn router(state: Arc<DavState>) -> Router {
    let router = Router::new();
    // The test seam of the trim (feature `test-support`, which `ferrobase/test-support` turns on): a release build has no
    // such route, and `/dav/_test/trim` is then a DAV path as any other.
    #[cfg(feature = "test-support")]
    let router = router.route("/dav/_test/trim", axum::routing::post(test_trim));
    router
        .route(WELL_KNOWN[0], any(well_known))
        .route(WELL_KNOWN[1], any(well_known))
        .route("/dav", any(serve))
        .route("/dav/", any(serve))
        .route("/dav/{*rest}", any(serve))
        .fallback(serve)
        .with_state(state)
}

/// True when `path` is `own` or lies below it.
fn below(path: &str, own: &str) -> bool {
    path.strip_prefix(own).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Each method on a well-known path: 301 to `/dav/`, with no credential check (spec ruling 11).
async fn well_known() -> Response {
    (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, HeaderValue::from_static("/dav/"))]).into_response()
}

/// One trim now (the test seam): `{"removed": <rows of _dav_props>, "names": <rows of _dav_sync_names>}`.
#[cfg(feature = "test-support")]
async fn test_trim(State(state): State<Arc<DavState>>) -> Response {
    match crate::trim::run(&state).await {
        Ok(trimmed) => {
            let body = serde_json::json!({ "removed": trimmed.props, "names": trimmed.names }).to_string();
            ([(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))], body).into_response()
        }
        Err(error) => error.into_response(),
    }
}

async fn serve(State(state): State<Arc<DavState>>, request: Request) -> Response {
    match answer(&state, request).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

/// The answer of one DAV request, or its refusal.
async fn answer(state: &Arc<DavState>, request: Request) -> Result<Response, DavError> {
    let path = request.uri().path().to_string();
    if WELL_KNOWN.iter().any(|known| below(&path, known)) {
        return Ok(well_known().await);
    }
    // The core gives each request the peer of its connection; with none the throttle could not count it.
    let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<SocketAddr>>().copied() else {
        tracing::error!(event = "dav_no_peer", "a request reached dav with no peer address");
        return Err(server_error());
    };
    let user = basic_user(state, request.headers(), peer.ip()).await?;
    let mapping = state.mapping.current(state).await?;
    let Some((root, dav_path)) = parse(&path, &mapping.roots()) else { return Err(not_found()) };
    let resource = resolve(state, &user, &mapping, &dav_path).await?;
    // A PUT, a MKCOL and a LOCK make a resource at a missing path of a file entry, a MKCALENDAR and a MKCOL a calendar
    // at a missing calendar path, a MKCOL an address book at a missing book path, and a PUT an object at a missing
    // object path (a LOCK there gets its own 409); each other method needs a resource.
    let makes = matches!(
        (request.method().as_str(), &dav_path),
        ("PUT" | "MKCOL" | "LOCK", DavPath::Files { .. })
            | ("MKCALENDAR" | "MKCOL", DavPath::Calendar { .. })
            | ("MKCOL", DavPath::Book { .. })
            | ("PUT" | "LOCK", DavPath::CalObject { .. } | DavPath::Card { .. })
    );
    if matches!(resource, Resource::Missing { .. }) && !makes {
        return Err(not_found());
    }
    let (parts, body) = request.into_parts();
    let target = Target { state, user: &user, mapping: &mapping, root: &root, path: &dav_path, resource: &resource };
    match parts.method.as_str() {
        "REPORT" => report(&target, &parts.headers, body).await,
        "COPY" => copy(&target, &parts.headers).await,
        "LOCK" => lock(&target, &parts.headers, body).await,
        "UNLOCK" => unlock(&target, &parts.headers).await,
        "MOVE" => move_(&target, &parts.headers).await,
        "OPTIONS" => Ok(options(&resource)),
        "PROPFIND" => propfind(&target, &parts.headers, body).await,
        "PROPPATCH" => proppatch(&target, &parts.headers, body).await,
        "GET" => get(&target, &parts.headers, false).await,
        "HEAD" => get(&target, &parts.headers, true).await,
        "PUT" if matches!(dav_path, DavPath::CalObject { .. } | DavPath::Card { .. }) => {
            crate::object::put::put(&target, &parts.headers, body).await
        }
        "PUT" => put_file(&target, &parts.headers, body).await,
        "DELETE" => delete(&target, &parts.headers).await,
        "MKCOL" => mkcol(&target, &parts.headers, body).await,
        "MKCALENDAR" => crate::caldav::mkcalendar::mkcalendar(&target, &parts.headers, body).await,
        _ => Err(DavError::NotImplemented),
    }
}
