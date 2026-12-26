//! The methods of the DAV layer (spec 13.2). Each handler gets the request after the sign-in, the parse of the path and
//! the resolve as the signed-in user.

pub mod copymove;
pub mod delete;
pub mod get;
pub mod lock;
pub(crate) mod make_parent;
pub mod mkcol;
pub mod options;
pub mod propfind;
pub mod proppatch;
pub mod put_file;
pub mod report;

use std::sync::Arc;

use axum::body::Body;
use ferrobase_auth::basic::VerifiedUser;

use crate::error::DavError;
use crate::mapping::Mapping;
use crate::path::{DavPath, Root};
use crate::resolve::Resource;
use crate::state::DavState;
use crate::xml::read::{RequestBody, read_body};

/// The parts of one request that each method gets: the state, the signed-in user, the mapping that the request parsed its
/// path with, the root that the client used, the path and its resource. The state and the mapping are shared: a tree
/// COPY runs in a task of its own ([`crate::copy`]) that keeps them.
#[derive(Clone, Copy)]
pub struct Target<'a> {
    /// The state of the package instance.
    pub state: &'a Arc<DavState>,
    /// The signed-in user.
    pub user: &'a VerifiedUser,
    /// The mapping of the request (one request sees one generation).
    pub mapping: &'a Arc<Mapping>,
    /// The root that the client used.
    pub root: &'a Root,
    /// The parsed path.
    pub path: &'a DavPath,
    /// The resource of the path, read as the user.
    pub resource: &'a Resource,
}

/// The XML body of a request, read with the limits of the settings; `None` for an empty body. The read stops one byte
/// after `maxXmlBytes`, so a longer body is not held in memory.
///
/// # Errors
/// 400 `dav_xml_too_large`, `dav_xml_too_deep` or `dav_xml_invalid`.
pub(crate) async fn xml_body(state: &DavState, body: Body) -> Result<Option<RequestBody>, DavError> {
    let limits = state.settings.xml_limits();
    // A body that the read cannot end (over the limit, or a broken connection) is refused as too large: the client of a
    // broken connection gets no answer.
    let bytes = axum::body::to_bytes(body, limits.max_bytes.saturating_add(1)).await.map_err(|_| DavError::Status {
        status: 400,
        precondition: None,
        code: "dav_xml_too_large",
    })?;
    read_body(&bytes, limits)
}
