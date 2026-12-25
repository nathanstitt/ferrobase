//! `PROPFIND` (spec 13.2): `Depth: 0` and `1`; `infinity`, and no `Depth` header, are 403 `propfind-finite-depth` (plan
//! ruling 21). The members of a `Depth: 1` answer are the members that the user may read (spec 12).

use axum::body::Body;
use axum::http::HeaderMap;
use axum::response::Response;

use crate::error::{DavError, Precondition};
use crate::methods::lock::Walker;
use crate::methods::{Target, xml_body};
use crate::path::{DavPath, Href, Root};
use crate::props::prop_values;
use crate::resolve::{Resource, members};
use crate::sync::{listed_names, note_listed};
use crate::xml::read::{PropRequest, RequestBody};
use crate::xml::write::{MsResponse, Multistatus};

/// The depth of a PROPFIND.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Depth {
    Zero,
    One,
}

/// The depth of `headers`: no header and `infinity` are 403 `propfind-finite-depth` (RFC 4918 section 9.1: no header is
/// infinity); another value is 400.
fn depth_of(headers: &HeaderMap) -> Result<Depth, DavError> {
    let finite =
        || DavError::Status { status: 403, precondition: Some(Precondition::dav("propfind-finite-depth")), code: "propfind_finite_depth" };
    let Some(value) = headers.get("depth") else { return Err(finite()) };
    match value.to_str().map(str::trim) {
        Ok("0") => Ok(Depth::Zero),
        Ok("1") => Ok(Depth::One),
        Ok(text) if text.eq_ignore_ascii_case("infinity") => Err(finite()),
        _ => Err(DavError::Status { status: 400, precondition: None, code: "dav_depth_invalid" }),
    }
}

/// The href of `resource` at `path`: a collection ends with `/`.
fn href_of(root: &Root, path: &DavPath, resource: &Resource) -> String {
    if resource.is_collection() { Href::collection(root, path) } else { Href::of(root, path) }
}

/// The answer of a `PROPFIND` of `resource` at `path`. An empty body is `allprop`.
///
/// # Errors
/// 403 `propfind-finite-depth`; 400 for a bad depth or a bad body; the refusals of the reads.
pub async fn propfind(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    let Target { state, user, mapping, root, path, resource } = *target;
    let depth = depth_of(headers)?;
    let request = match xml_body(state, body).await? {
        None => PropRequest::AllProp { include: Vec::new() },
        Some(RequestBody::Propfind(request)) => request,
        Some(_) => return Err(DavError::Status { status: 400, precondition: None, code: "dav_xml_invalid" }),
    };
    let mut targets = vec![(path.clone(), resource.clone())];
    if depth == Depth::One {
        targets.extend(members(state, user, mapping, path, resource).await?);
    }
    let mut responses = Vec::with_capacity(targets.len());
    // One memo of folder rows for the request: the members of a listing share the chain of their folder.
    let mut walker = Walker::default();
    for (path, resource) in &targets {
        let propstats = prop_values(target, path, resource, &request, &mut walker).await?;
        responses.push(MsResponse::Props { href: href_of(root, path, resource), propstats });
    }
    walker.report("PROPFIND", &crate::locks::lock_path(path));
    if let Some((scope, names)) = targets.get(1..).and_then(|listed| listed_names(resource, listed)) {
        note_listed(state, user, &scope, names).await;
    }
    Ok(Multistatus { responses, sync_token: None }.to_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_depth(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("Depth", value.parse().unwrap());
        headers
    }

    #[test]
    fn the_depth_is_finite() {
        assert_eq!(depth_of(&with_depth("0")), Ok(Depth::Zero));
        assert_eq!(depth_of(&with_depth(" 1 ")), Ok(Depth::One));
        for refused in [depth_of(&with_depth("infinity")), depth_of(&with_depth("INFINITY")), depth_of(&HeaderMap::new())] {
            assert!(matches!(refused, Err(DavError::Status { status: 403, code: "propfind_finite_depth", .. })), "{refused:?}");
        }
        assert!(matches!(depth_of(&with_depth("2")), Err(DavError::Status { status: 400, .. })));
    }
}
